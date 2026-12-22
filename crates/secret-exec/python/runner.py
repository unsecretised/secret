"""Runs one command for Secret, on the host or inside a sandbox.

Talks to Secret in frames over stdin and stdout: a type byte, a stream number,
a length, and that many bytes. When stdin closes, for whatever reason, the
command and everything it started is killed. Needs Python 3.9 and nothing else.
"""

import ctypes
import json
import os
import pwd
import queue
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

HEADER = struct.Struct(">cII")
CHUNK = 65536
LINUX = sys.platform == "linux"

out_lock = threading.Lock()
streams = {}  # Number -> Stream, for connections and calls.
streams_lock = threading.Lock()
next_stream = 0


def send(kind, stream=0, data=b""):
    with out_lock:
        view = memoryview(HEADER.pack(kind, stream, len(data)) + data)
        while view:
            view = view[os.write(1, view):]


def read_exactly(count):
    parts = []
    while count:
        part = os.read(0, count)
        if not part:
            raise EOFError
        parts.append(part)
        count -= len(part)
    return b"".join(parts)


class Stream:
    """One conversation with Secret: a network connection or a call."""

    def __init__(self):
        global next_stream
        self.ready = threading.Condition()
        self.data = []
        self.open = None
        self.closed = False
        with streams_lock:
            next_stream += 1
            self.number = next_stream
            streams[self.number] = self

    def deliver(self, kind, data):
        with self.ready:
            if kind == b"O":
                self.open = True
            elif kind == b"D":
                self.data.append(data)
            elif kind == b"C":
                self.closed = True
            self.ready.notify_all()

    def wait_open(self):
        with self.ready:
            self.ready.wait_for(lambda: self.open or self.closed)
            return bool(self.open)

    def read(self):
        """The next piece, or nothing at the end."""
        with self.ready:
            self.ready.wait_for(lambda: self.data or self.closed)
            return self.data.pop(0) if self.data else b""

    def forget(self):
        with streams_lock:
            streams.pop(self.number, None)


def pump(source, stream):
    try:
        while True:
            data = source.recv(CHUNK)
            if not data:
                break
            send(b"D", stream.number, data)
    except OSError:
        pass
    send(b"C", stream.number)


def serve(listener, handle):
    def loop():
        while True:
            try:
                client, _ = listener.accept()
            except OSError:
                return
            threading.Thread(target=guarded, args=(handle, client), daemon=True).start()

    threading.Thread(target=loop, daemon=True).start()


def guarded(handle, client):
    try:
        handle(client)
    except (OSError, ValueError, IndexError):
        pass
    finally:
        client.close()


def proxy(client):
    """An HTTP proxy. Secret makes the connections and decides which to allow."""
    head = b""
    while b"\r\n\r\n" not in head:
        data = client.recv(CHUNK)
        if not data or len(head) > CHUNK:
            return
        head += data
    head, body = head.split(b"\r\n\r\n", 1)
    lines = head.split(b"\r\n")
    method, target, version = lines[0].split(b" ")
    tunnel = method == b"CONNECT"
    if tunnel:
        address, first = target, body
    else:
        rest = target.split(b"://", 1)[1]
        address, _, path = rest.partition(b"/")
        if b":" not in address.rsplit(b"]", 1)[-1]:
            address += b":80"
        # One request for each connection, so that a second one for another
        # host cannot go to this one.
        kept = [l for l in lines[1:] if not l.lower().startswith((b"proxy-", b"connection:"))]
        request = [b" ".join((method, b"/" + path, version))] + kept + [b"Connection: close"]
        first = b"\r\n".join(request) + b"\r\n\r\n" + body
    stream = Stream()
    try:
        send(b"N", stream.number, address)
        if not stream.wait_open():
            reason = stream.read() or b"refused"
            client.sendall(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: "
                           + str(len(reason)).encode() + b"\r\n\r\n" + reason)
            return
        if tunnel:
            client.sendall(b"HTTP/1.1 200 OK\r\n\r\n")
        if first:
            send(b"D", stream.number, first)
        threading.Thread(target=pump, args=(client, stream), daemon=True).start()
        while True:
            data = stream.read()
            if not data:
                break
            client.sendall(data)
        client.shutdown(socket.SHUT_RDWR)
    finally:
        stream.forget()


def call(client):
    """One line of JSON in, one out."""
    reader = client.makefile("rb")
    request = reader.readline(16 << 20)
    if not request:
        return
    stream = Stream()
    try:
        send(b"Q", stream.number, request)
        while True:
            data = stream.read()
            if not data:
                break
            client.sendall(data)
    finally:
        stream.forget()


def descendants(root):
    children = {}
    for name in os.listdir("/proc"):
        if name.isdigit():
            try:
                with open("/proc/%s/stat" % name) as f:
                    parent = int(f.read().rsplit(")", 1)[1].split()[1])
                children.setdefault(parent, []).append(int(name))
            except (OSError, IndexError, ValueError):
                pass
    found, todo = [], [root]
    while todo:
        for child in children.get(todo.pop(), []):
            found.append(child)
            todo.append(child)
    return found


def kill_all(child, how=signal.SIGKILL):
    try:
        os.killpg(child.pid, how)
    except (OSError, PermissionError):
        pass
    if LINUX and how == signal.SIGKILL:
        # Also what left the group. It is still below this process, which
        # adopts orphans. Repeat, because a process may be starting another.
        for _ in range(100):
            left = descendants(os.getpid())
            if not left:
                break
            for pid in left:
                try:
                    os.kill(pid, how)
                except OSError:
                    pass
            try:
                while os.waitpid(-1, os.WNOHANG)[0]:
                    pass
            except ChildProcessError:
                pass
            time.sleep(0.01)


def main():
    kind, _, length = HEADER.unpack(read_exactly(HEADER.size))
    job = json.loads(read_exactly(length))
    if LINUX:
        # Orphans become children of this process, so they can be found.
        ctypes.CDLL(None).prctl(36, 1, 0, 0, 0)

    folder = tempfile.mkdtemp(prefix="secret-")
    for name, text in job["files"].items():
        with open(os.path.join(folder, name), "w", encoding="utf-8") as f:
            f.write(text)
    calls = socket.socket(socket.AF_UNIX)
    calls.bind(os.path.join(folder, "calls"))
    calls.listen(16)
    serve(calls, call)

    env = dict(os.environ)
    env.update(job["env"])
    env.update(SECRET_FILES=folder, SECRET_CALLS=os.path.join(folder, "calls"), PYTHONPATH=folder,
               PYTHONUNBUFFERED="1")
    if job["proxy"]:
        listener = socket.create_server(("127.0.0.1", 0))
        serve(listener, proxy)
        address = "http://127.0.0.1:%d" % listener.getsockname()[1]
        for name in ("http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "all_proxy"):
            env[name] = address
    try:
        shell = pwd.getpwuid(os.getuid()).pw_shell or "/bin/sh"
    except KeyError:
        shell = "/bin/bash"
    env["SHELL"] = shell

    # Its input and output are a conversation with Secret, and only what it
    # writes to stderr is saved.
    talks = job["talks"]
    result = {"code": None, "signal": None, "timed_out": False, "stopped": False, "error": None}
    try:
        if job["directory"]:
            os.makedirs(job["directory"], exist_ok=True)
        child = subprocess.Popen(
            [shell, "-l", "-c", job["command"]], cwd=job["directory"] or None, env=env,
            stdin=subprocess.PIPE if talks else subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE if talks else subprocess.STDOUT,
            start_new_session=True)
    except OSError as error:
        result["error"] = str(error)
        finish(folder, result)

    said = queue.Queue()
    ended = threading.Event()
    lost = threading.Event()

    def listen():
        try:
            while True:
                kind, number, length = HEADER.unpack(read_exactly(HEADER.size))
                data = read_exactly(length)
                if kind == b"K":
                    result["stopped"] = True
                    ended.set()
                    continue
                if kind == b"I":
                    said.put(data)
                    continue
                with streams_lock:
                    stream = streams.get(number)
                if stream:
                    stream.deliver(kind, data)
        except (EOFError, OSError):
            lost.set()
            ended.set()
            kill_all(child)
            shutil.rmtree(folder, ignore_errors=True)
            os._exit(1)

    def copy(source, kind):
        while True:
            data = source.read1(CHUNK)
            if not data:
                return
            send(kind, 0, data)

    def tell():
        # Apart from listen, which must not wait for a command that does not
        # read. Nothing means the end.
        try:
            while True:
                data = said.get()
                if not data:
                    break
                child.stdin.write(data)
                child.stdin.flush()
            child.stdin.close()
        except (OSError, ValueError):
            pass

    def wait():
        child.wait()
        ended.set()

    threading.Thread(target=listen, daemon=True).start()
    saved = child.stderr if talks else child.stdout
    copying = [threading.Thread(target=copy, args=(saved, b"1"), daemon=True)]
    if talks:
        copying.append(threading.Thread(target=copy, args=(child.stdout, b"2"), daemon=True))
        threading.Thread(target=tell, daemon=True).start()
    for thread in copying:
        thread.start()
    threading.Thread(target=wait, daemon=True).start()

    if not ended.wait(job["timeout"]):
        result["timed_out"] = True
    if child.poll() is None and not lost.is_set():
        kill_all(child, signal.SIGTERM)
        try:
            child.wait(3)
        except subprocess.TimeoutExpired:
            pass
    # Whatever the command left running goes too.
    finish_copying(copying, 0.3)
    kill_all(child)
    try:
        code = child.wait(5)
        result["code"], result["signal"] = (code, None) if code >= 0 else (None, -code)
    except subprocess.TimeoutExpired:
        result["error"] = "it could not be stopped"
    finish_copying(copying, 2)
    finish(folder, result)


def finish_copying(threads, seconds):
    """Waits for what was said last, but not for programs that stay."""
    end = time.monotonic() + seconds
    for thread in threads:
        thread.join(max(0, end - time.monotonic()))


def finish(folder, result):
    shutil.rmtree(folder, ignore_errors=True)
    send(b"X", 0, json.dumps(result).encode())
    os._exit(0)


try:
    main()
except EOFError:
    sys.exit(1)
