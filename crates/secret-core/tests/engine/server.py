"""A small MCP server for tests, without any packages."""
import json, os, sys

print("starting", file=sys.stderr, flush=True)
if len(sys.argv) > 1:
    sys.exit("missing settings")
count = 0
for line in sys.stdin:
    call = json.loads(line)
    if "id" not in call:
        continue
    method, params = call["method"], call.get("params", {})
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "serverInfo": {"name": "t", "version": "1"},
                  "capabilities": {"tools": {}, "resources": {}, "prompts": {}}}
    elif method == "tools/list":
        result = {"tools": [
            {"name": "count", "description": "Counts how often it was used", "inputSchema": {"type": "object"}},
            {"name": "where", "description": "Says where it runs", "inputSchema": {"type": "object"}},
            {"name": "draw", "description": "Draws a cat", "inputSchema": {
                "type": "object", "properties": {"size": {"type": "integer"}}, "required": ["size"]}},
            {"name": "quit", "description": "Ends the server", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        name = params["name"]
        count += 1
        if name == "quit":
            sys.exit(3)
        text = {"count": str(count), "where": sys.platform + " " + os.environ.get("KEY", "none")
                + " " + os.environ.get("SECRET_TEST", "clean"), "draw": "meow"}[name]
        content = [{"type": "text", "text": text}]
        if name == "draw":
            content.append({"type": "image", "data": "aGk=", "mimeType": "image/png"})
        result = {"content": content}
    elif method == "resources/list":
        result = {"resources": [{"uri": "note://1", "name": "One"}]}
    elif method == "resources/read":
        result = {"contents": [{"uri": params["uri"], "text": "first note"}]}
    elif method == "prompts/list":
        result = {"prompts": []}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": call["id"], "result": result}), flush=True)
