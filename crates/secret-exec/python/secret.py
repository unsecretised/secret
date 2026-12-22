"""Use Secret's tools from Python.

    import secret
    print(secret.search_memory(query="dentist"))
    secret.add_memory(text="The dentist is Dr. Berg")

Every tool of the chat works, by its name and with its arguments, except those
that run code. The same rules apply as when the assistant calls it. Tools that
need approval are refused here; call those directly.
"""

import json as _json
import os as _os
import socket as _socket


class ToolError(Exception):
    pass


def call(tool, **arguments):
    """Call a tool by name. Returns what it answers, as text."""
    with _socket.socket(_socket.AF_UNIX) as s:
        s.connect(_os.environ["SECRET_CALLS"])
        s.sendall(_json.dumps({"tool": tool, "arguments": arguments}).encode() + b"\n")
        answer = _json.loads(s.makefile("rb").read())
    if not answer["ok"]:
        raise ToolError(answer["text"])
    return answer["text"]


def __getattr__(name):
    if name.startswith("_"):
        raise AttributeError(name)
    return lambda **arguments: call(name, **arguments)
