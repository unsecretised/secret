#!/usr/bin/env python3
"""Puts load on a Secret of its own, with a pretend model server, and says how
it holds up. Needs Postgres on this machine and release builds of `secret` and
the example `mock_server`; see README. Never asks a real model.

    scripts/load-test.py [--chats 100] [--seconds 25]
"""

import argparse
import asyncio
import hashlib
import json
import os
import pathlib
import re
import shutil
import statistics
import subprocess
import tempfile
import time
import uuid

ROOT = pathlib.Path(__file__).resolve().parent.parent
NAME = "secret_load_test"
USERS = 20


def psql(database, sql):
    done = subprocess.run(
        ["psql", "-qAtX", "-v", "ON_ERROR_STOP=1", "-d", database, "-c", sql],
        capture_output=True, text=True,
    )
    if done.returncode:
        raise SystemExit(done.stderr)
    return done.stdout.strip()


async def request(port, method, path, token=None, body=None):
    """Returns the status, the body, and the seconds it took."""
    start = time.perf_counter()
    reader, writer = await asyncio.open_connection("127.0.0.1", port)
    data = b"" if body is None else json.dumps(body).encode()
    head = f"{method} {path} HTTP/1.1\r\nhost: localhost:{port}\r\nconnection: close\r\ncontent-length: {len(data)}\r\n"
    if body is not None:
        head += "content-type: application/json\r\n"
    if token:
        head += f"authorization: Bearer {token}\r\n"
    writer.write(head.encode() + b"\r\n" + data)
    answer = await reader.read()
    writer.close()
    head, _, rest = answer.partition(b"\r\n\r\n")
    status = int(head.split(b" ")[1]) if head else 0
    return status, rest, time.perf_counter() - start


async def follow(port, run, token, gaps, ends):
    """Reads an answer as it is written, and notes the longest silence."""
    reader, writer = await asyncio.open_connection("127.0.0.1", port, limit=1 << 22)
    writer.write(f"GET /v1/runs/{run}/events HTTP/1.1\r\nhost: localhost:{port}\r\nauthorization: Bearer {token}\r\n\r\n".encode())
    first, last, longest = None, None, 0
    try:
        while data := await reader.read(65536):
            now = time.perf_counter()
            if b"tick" in data:
                first = first or now
                if last:
                    longest = max(longest, now - last)
                last = now
            if b"event: done" in data:
                ends.append(run)
                break
    finally:
        if first:
            gaps.append(longest)
        writer.close()


def percentiles(times):
    times = sorted(times)
    at = lambda share: 1000 * times[min(len(times) - 1, int(len(times) * share))]
    return f"half under {at(.5):.0f} ms, 99% under {at(.99):.0f} ms, all under {at(1):.0f} ms ({len(times)} requests)"


async def main(options, folder):
    url = "postgres://{}@localhost/" + NAME
    env = os.environ | {
        "SECRET_CONFIG": f"{folder}/config.json",
        "SECRET_MASTER_KEY_FILE": f"{folder}/key",
        "SECRET_DATABASE_URL": url.format("secret_app"),
        "SECRET_OWNER_DATABASE_URL": url.format("secret_owner"),
    }
    binary = ROOT / "target/release/secret"
    psql("postgres", f"CREATE DATABASE {NAME} OWNER secret_owner")
    psql(NAME, "CREATE EXTENSION vector")
    subprocess.run([binary, "migrate"], env=env, check=True, capture_output=True)
    # One person would never ask this much.
    limit = "api.requests_per_minute"
    subprocess.run([binary, "settings", "set", limit, "100000", "--yes"], env=env, check=True, capture_output=True)
    with open(f"{folder}/mock", "w") as out:
        mock = subprocess.Popen([ROOT / "target/release/examples/mock_server"], stdout=out)
    with open(f"{folder}/log", "w") as log:
        # As few open files as macOS allows a background service by itself.
        server = subprocess.Popen(
            ["/bin/sh", "-c", 'ulimit -Sn 256; exec "$0" serve --port 0', binary],
            env=env, stdout=subprocess.PIPE, stderr=log, text=True,
        )
    try:
        port = int(re.search(r":(\d+)$", server.stdout.readline().strip())[1])
        mock_url = None
        while not mock_url:
            mock_url = re.search(r"http://\S+", pathlib.Path(f"{folder}/mock").read_text())
        tokens = []
        for n in range(USERS):
            user, token = uuid.uuid4(), f"secret_session_load{n}"
            digest = hashlib.sha256(token.encode()).hexdigest()
            role = "admin" if n == 0 else "user"
            psql(NAME, f"""INSERT INTO users (id, handle, display_name, role, status) VALUES ('{user}', 'u{n}', 'u{n}', '{role}', 'active');
                INSERT INTO sessions (id, user_id, token_hash, client) VALUES (gen_random_uuid(), '{user}', decode('{digest}', 'hex'), 'load')""")
            tokens.append(token)
        key = re.search(r"API key: (\S+)", pathlib.Path(f"{folder}/mock").read_text())[1]
        call = lambda *a, **k: request(port, *a, **k)
        status, text, _ = await call("POST", "/v1/endpoints", tokens[0], {
            "name": "mock", "base_url": mock_url[0], "api_key": key, "shared": True,
            "max_concurrent": options.chats, "is_local": False})
        assert status < 300, text
        endpoint = json.loads(text)["id"]
        await call("POST", f"/v1/endpoints/{endpoint}/test", tokens[0])
        models = json.loads((await call("GET", "/v1/models", tokens[0]))[1])["items"]
        slow = next(m["id"] for m in models if m["name"] == "slow")
        for token in tokens:
            await call("PUT", "/v1/model-roles/chat", token, {"models": [slow]})

        def usage():
            out = subprocess.run(["ps", "-o", "rss=,cputime=", "-p", str(server.pid)], capture_output=True, text=True).stdout.split()
            minutes, seconds = out[1].rsplit(":", 1)
            return int(out[0]) / 1024, 60 * int(minutes.split(":")[-1]) + float(seconds)

        idle, cpu_before = usage()
        starts, gaps, ends, times, bad = [], [], [], [], []

        async def begin(n):
            token = tokens[n % USERS]
            status, text, seconds = await call("POST", "/v1/chats", token, {"text": f"chat {n}"})
            starts.append(seconds)
            assert status < 300, text
            return token, json.loads(text)

        began = time.perf_counter()
        chats = await asyncio.gather(*(begin(n) for n in range(options.chats)))
        followers = [asyncio.create_task(follow(port, c["run_id"], t, gaps, ends)) for t, c in chats]
        over = time.perf_counter() + options.seconds

        async def ordinary(n):
            paths = ["/v1/chats", "/v1/me", f"/v1/chats/{chats[n][1]['chat_id']}", "/health/ready", "/v1/settings"]
            while time.perf_counter() < over:
                for path in paths:
                    status, _, seconds = await call("GET", path, chats[n][0])
                    times.append(seconds)
                    if status != 200:
                        bad.append((path, status))
                await asyncio.sleep(0.05)

        most = 0
        async def watch():
            nonlocal most
            while time.perf_counter() < over:
                count = await asyncio.to_thread(psql, "postgres", f"SELECT count(*) FROM pg_stat_activity WHERE datname = '{NAME}'")
                most = max(most, int(count))
                await asyncio.sleep(1)

        await asyncio.gather(watch(), *(ordinary(n) for n in range(8)))
        busy, cpu = usage()
        took = time.perf_counter() - began
        running = int(psql(NAME, "SELECT count(*) FROM runs WHERE state = 'running'"))
        stopping = time.perf_counter()
        await asyncio.gather(*(call("POST", f"/v1/runs/{c['run_id']}/stop", t) for t, c in chats))
        await asyncio.wait(followers, timeout=20)
        stopped = time.perf_counter() - stopping
        for f in followers:
            f.cancel()
        print(f"{options.chats} chats of {USERS} people, for {options.seconds} s")
        print(f"  running at the end:     {running}")
        print(f"  starting a chat:        {percentiles(starts)}")
        print(f"  other requests:         {percentiles(times)}; {len(bad)} failed {bad[:3]}")
        assert gaps, "nobody could follow an answer"
        print(f"  longest gap in a text:  {statistics.median(gaps) * 1000:.0f} ms in most, {max(gaps) * 1000:.0f} ms at worst, {len(gaps)} followed")
        print(f"  stopping all of them:   {stopped:.1f} s, {len(ends)} said so")
        print(f"  memory:                 {idle:.0f} MB before, {busy:.0f} MB with them")
        print(f"  processor:              {100 * (cpu - cpu_before) / took:.0f}% of one core")
        print(f"  database connections:   {most} at most")

        # People who connect and then say nothing, or never finish a sentence.
        silent, refused = [], 0
        for n in range(1500):
            try:
                _, writer = await asyncio.wait_for(asyncio.open_connection("127.0.0.1", port), 2)
                writer.write(b"GET /health HTTP/1.1\r\nhost: x\r\n" if n % 2 else b"")
                silent.append(writer)
            except (OSError, TimeoutError):
                refused += 1
        async def health():
            try:
                return (await asyncio.wait_for(call("GET", "/health/ready"), 5))[::2]
            except (OSError, TimeoutError, IndexError):
                return 0, 5
        first = await health()
        await asyncio.sleep(20)
        later = await health()
        print(f"{len(silent)} silent connections ({refused} refused)")
        print(f"  a request then:         status {first[0]} after {first[1] * 1000:.0f} ms")
        print(f"  20 seconds later:       status {later[0]} after {later[1] * 1000:.0f} ms")
        for writer in silent:
            writer.close()
        log = pathlib.Path(f"{folder}/log").read_text()
        errors = [l for l in log.splitlines() if " ERROR " in l or " WARN " in l]
        print(f"{len(errors)} warnings and errors in the log", *errors[:3], sep="\n  ")
    finally:
        server.terminate()
        mock.terminate()
        try:
            server.wait(15)
        except subprocess.TimeoutExpired:
            server.kill()
            print("The server did not stop in time.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--chats", type=int, default=100)
    parser.add_argument("--seconds", type=int, default=25)
    options = parser.parse_args()
    folder = tempfile.mkdtemp()
    try:
        asyncio.run(main(options, folder))
    finally:
        psql("postgres", f"DROP DATABASE IF EXISTS {NAME} WITH (FORCE)")
        shutil.rmtree(folder)
