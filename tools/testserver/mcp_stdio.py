#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Dependency-free local MCP Stdio test server (newline-delimited JSON-RPC over stdin/stdout).

Run directly in GetCat's MCP Stdio mode:
    python3 tools/testserver/mcp_stdio.py
"""

from __future__ import annotations

import json
import os
import sys

SERVER_INFO = {"name": "GetCat Stdio TestServer", "version": "1.0"}

TOOLS = [
    {
        "name": "echo",
        "description": "Echo back arguments.text.",
        "inputSchema": {
            "type": "object",
            "properties": {"text": {"type": "string", "description": "Text to echo"}},
            "required": ["text"],
        },
    },
    {
        "name": "inspect_env",
        "description": "Inspect selected environment variable and working directory.",
        "inputSchema": {
            "type": "object",
            "properties": {"key": {"type": "string", "description": "Environment variable name"}},
        },
    },
    {
        "name": "stderr_demo",
        "description": "Emit a diagnostic line to stderr and a progress notification.",
        "inputSchema": {
            "type": "object",
            "properties": {"note": {"type": "string"}},
        },
    },
]

RESOURCES = [
    {
        "uri": "getcat://stdio/status",
        "name": "Stdio Process Status",
        "description": "PID, working directory, and argv of this stdio server.",
        "mimeType": "application/json",
    }
]

PROMPTS = [
    {
        "name": "hello_stdio",
        "description": "Simple greeting prompt.",
        "arguments": [{"name": "who", "description": "Recipient name", "required": True}],
    }
]


def send(payload: dict) -> None:
    sys.stdout.write(json.dumps(payload, ensure_ascii=False, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def handle_request(msg: dict) -> None:
    msg_id = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") if isinstance(msg.get("params"), dict) else {}

    if msg_id is None:
        return

    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
                "serverInfo": SERVER_INFO,
            },
        })
        return

    if method == "ping":
        send({"jsonrpc": "2.0", "id": msg_id, "result": {}})
        return

    if method == "tools/list":
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"tools": TOOLS}})
        return

    if method == "tools/call":
        name = params.get("name")
        args = params.get("arguments") if isinstance(params.get("arguments"), dict) else {}
        if name == "echo":
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {"content": [{"type": "text", "text": str(args.get("text", ""))}]},
            })
            return
        if name == "inspect_env":
            key = str(args.get("key") or "")
            info = {"cwd": os.getcwd(), "pid": os.getpid(), "key": key, "value": os.environ.get(key)}
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {"content": [{"type": "text", "text": json.dumps(info, indent=2)}]},
            })
            return
        if name == "stderr_demo":
            note = str(args.get("note") or "diagnostic message")
            sys.stderr.write(f"[mcp_stdio] {note}\n")
            sys.stderr.flush()
            send({
                "jsonrpc": "2.0",
                "method": "notifications/message",
                "params": {"level": "info", "data": note},
            })
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {"content": [{"type": "text", "text": f"logged: {note}"}]},
            })
            return
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "error": {"code": -32602, "message": f"unknown tool: {name!r}"},
        })
        return

    if method == "resources/list":
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"resources": RESOURCES}})
        return

    if method == "resources/read":
        uri = params.get("uri")
        if uri == "getcat://stdio/status":
            body = json.dumps({"pid": os.getpid(), "cwd": os.getcwd(), "argv": sys.argv}, indent=2)
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {"contents": [{"uri": uri, "mimeType": "application/json", "text": body}]},
            })
            return
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "error": {"code": -32602, "message": f"unknown resource: {uri!r}"},
        })
        return

    if method == "prompts/list":
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"prompts": PROMPTS}})
        return

    if method == "prompts/get":
        name = params.get("name")
        args = params.get("arguments") if isinstance(params.get("arguments"), dict) else {}
        if name == "hello_stdio":
            who = str(args.get("who") or "world")
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "messages": [{"role": "user", "content": {"type": "text", "text": f"Hello, {who}!"}}]
                },
            })
            return
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "error": {"code": -32602, "message": f"unknown prompt: {name!r}"},
        })
        return

    send({"jsonrpc": "2.0", "id": msg_id, "error": {"code": -32601, "message": f"method not found: {method}"}})


def main() -> None:
    sys.stderr.write("[mcp_stdio] started\n")
    sys.stderr.flush()
    for line in sys.stdin:
        stripped = line.strip()
        if not stripped:
            continue
        try:
            msg = json.loads(stripped)
        except json.JSONDecodeError as exc:
            sys.stderr.write(f"[mcp_stdio] invalid json: {exc}\n")
            sys.stderr.flush()
            continue
        if isinstance(msg, dict):
            handle_request(msg)


if __name__ == "__main__":
    main()
