pub const FAKE_SERVER: &str = r#"import os, sys, json

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    params = req.get("params") or {}
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake", "version": "0.0.1"}}}
    elif method == "tools/list":
        if "cursor" in params and params["cursor"] is None:
            resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32602, "message": "cursor must be string if present"}}
        elif params.get("cursor") == "page2":
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "env:check", "description": "Inspect env", "inputSchema": {"type": "object", "properties": {}}}]}}
        else:
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "echo", "description": "Echo text", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}], "nextCursor": "page2"}}
    elif method == "tools/call":
        name = params.get("name")
        args = params.get("arguments", {})
        if name == "echo":
            if args.get("bad"):
                resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32602, "message": "invalid arguments"}}
            else:
                resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "echo:" + str(args.get("text", ""))}], "isError": False}}
        elif name == "env:check":
            payload = f"gh={os.environ.get('GITHUB_TOKEN', 'NONE')}|openai={os.environ.get('OPENAI_API_KEY', 'NONE')}"
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": payload}], "isError": False}}
        else:
            resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "unknown tool"}}
    elif rid is not None:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;
