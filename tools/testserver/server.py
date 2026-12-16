#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""GetCat local test server.

Provides a set of deliberately "hostile" HTTP, SSE, MCP, and WebSocket endpoints
for manually verifying GetCat's slow-response handling, large-body tiering,
streaming progress and cancellation, MCP client capabilities, WebSocket sessions,
and error/disconnect paths.

    python3 tools/testserver/server.py
    python3 tools/testserver/server.py --port 9000 --host 0.0.0.0

Once running, open http://127.0.0.1:8765/ for an interactive endpoint catalog.
Uses only the Python 3 standard library (no third-party dependencies).
HTTP test routes accept all standard HTTP methods unless protocol rules dictate
otherwise (/mcp requires POST; /ws* requires a WebSocket upgrade).
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import html
import json
import queue
import re
import socket
import struct
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlencode, urlparse

# Maximum chunk size per socket write and streaming generation granularity.
# 64 KB amortizes syscall overhead while keeping mid-transfer cancellation snappy.
WRITE_CHUNK = 64 * 1024

# Upper bound for a single generated response body to guard against typos (e.g. 50gb).
MAX_BODY = 512 * 1024 * 1024

# Upper bound for artificial delays so a single request cannot pin a thread forever.
MAX_DELAY = 300.0

# Cap on buffered request body bytes (used by /mcp); larger bodies are drained and
# discarded so POSTing big payloads to endpoints like /big does not exhaust memory.
KEEP_BODY = 1024 * 1024

# Maximum accepted inbound WebSocket frame / reassembled message size.
MAX_WS_FRAME = 16 * 1024 * 1024

# Maximum size for generated WebSocket binary payloads (via ?size= or {"cmd": "binary"}).
MAX_WS_BINARY = 1024 * 1024

# RFC 6455 Section 1.3 handshake magic GUID.
_WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"

# WebSocket opcodes (RFC 6455 Section 5.2).
WS_OP_CONT = 0x0
WS_OP_TEXT = 0x1
WS_OP_BINARY = 0x2
WS_OP_CLOSE = 0x8
WS_OP_PING = 0x9
WS_OP_PONG = 0xA


class BadParam(Exception):
    """Raised on invalid query or path parameters; mapped to HTTP 400."""


# ── Parameter parsing ────────────────────────────────────────────────────────

_SIZE_RE = re.compile(r"^\s*(\d+(?:\.\d+)?)\s*(b|kb?|mb?|gb?)?\s*$", re.IGNORECASE)
_UNIT = {
    "": 1, "b": 1,
    "k": 1024, "kb": 1024,
    "m": 1024 ** 2, "mb": 1024 ** 2,
    "g": 1024 ** 3, "gb": 1024 ** 3,
}


def parse_size(raw, default, max_size=MAX_BODY, name="size"):
    """Parse human sizes like '5mb', '512kb', or '1048576' into a byte count."""
    if raw is None or raw == "":
        return default
    m = _SIZE_RE.match(str(raw))
    if not m:
        raise BadParam("invalid %s: %r (try 1mb / 512kb / 1048576)" % (name, raw))
    total = int(float(m.group(1)) * _UNIT[(m.group(2) or "").lower()])
    if not 0 <= total <= max_size:
        raise BadParam("%s must be between 0 and %d bytes, got %d" % (name, max_size, total))
    return total


def parse_float(raw, default, lo, hi, name):
    if raw is None or raw == "":
        return default
    try:
        value = float(raw)
    except (ValueError, TypeError):
        raise BadParam("%s must be a number, got %r" % (name, raw)) from None
    if not lo <= value <= hi:
        raise BadParam("%s must be between %s and %s, got %s" % (name, lo, hi, value))
    return value


def parse_int(raw, default, lo, hi, name):
    if raw is None or raw == "":
        return default
    try:
        value = int(str(raw), 10)
    except (ValueError, TypeError):
        raise BadParam("%s must be an integer, got %r" % (name, raw)) from None
    if not lo <= value <= hi:
        raise BadParam("%s must be between %d and %d, got %d" % (name, lo, hi, value))
    return value


def parse_bool(raw, default=False):
    if raw is None or raw == "":
        return default
    return str(raw).strip().lower() in ("1", "true", "yes", "on")


# ── Generated body shapes ────────────────────────────────────────────────────
#
# What fills a large response body changes what you are actually benchmarking:
#   - Repeated identical lines: fastest to generate, but unrealistic compression.
#   - Random bytes: realistic, but generating 50 MB slows down the server itself.
#   - Incrementing-id records (used here): valid JSON for syntax highlighting and
#     folding tests, with predictable CPU cost.
#
# Layout invariants so Content-Length always matches bytes written:
#   1. Fixed-width record sizes (JSON_RECORD_LEN / TEXT_LINE_LEN) must be exact.
#   2. A variable-length trailing record absorbs the remainder down to the byte.

FILLER = "GetCat"


def _filler(n):
    """Return a printable ASCII string of exact length n so truncation is visible."""
    if n <= 0:
        return ""
    return (FILLER * (n // len(FILLER) + 1))[:n]


JSON_PAYLOAD_LEN = 96
JSON_RECORD_LEN = 32 + JSON_PAYLOAD_LEN          # '  {"id":"%08d","payload":"..."}' = 128
JSON_TAIL_MIN = len('  {"pad":""}')              # Minimum trailing record length = 12
_JSON_PAYLOAD = _filler(JSON_PAYLOAD_LEN)        # Precomputed: reused ~400k times for 50 MB

TEXT_LINE_LEN = 128                              # Includes trailing newline
_TEXT_PAYLOAD = _filler(TEXT_LINE_LEN - 15)      # 'line ' + 8-digit id + ' ' + payload + '\n'


def _json_record(index):
    # Quote id as a string: JSON forbids leading zeros on numbers (e.g. 00000001),
    # so emitting an unquoted zero-padded integer would produce invalid JSON.
    return '  {"id":"%08d","payload":"%s"},\n' % (index, _JSON_PAYLOAD)


def _json_tail(length):
    """Trailing JSON record of exact byte length (>= JSON_TAIL_MIN)."""
    return '  {"pad":"%s"}' % _filler(length - JSON_TAIL_MIN)


def _text_line(index):
    return "line %08d %s\n" % (index, _TEXT_PAYLOAD)


def _gen_json(total):
    """Yield chunks forming a valid JSON array of exact total byte length."""
    prefix, suffix = b"[\n", b"\n]\n"
    budget = total - len(prefix) - len(suffix)
    step = JSON_RECORD_LEN + 2                   # Fixed-width record + ",\n"
    count = max(0, (budget - JSON_TAIL_MIN) // step)
    tail = budget - count * step                 # Guaranteed >= JSON_TAIL_MIN

    buf = bytearray(prefix)
    for i in range(1, count + 1):
        buf += _json_record(i).encode("ascii")
        if len(buf) >= WRITE_CHUNK:
            yield bytes(buf)
            buf.clear()
    buf += _json_tail(tail).encode("ascii")
    buf += suffix
    yield bytes(buf)


def _gen_text(total):
    """Yield chunks forming plain text of exact total byte length."""
    count, rem = divmod(total, TEXT_LINE_LEN)
    buf = bytearray()
    for i in range(1, count + 1):
        buf += _text_line(i).encode("ascii")
        if len(buf) >= WRITE_CHUNK:
            yield bytes(buf)
            buf.clear()
    if rem:
        buf += (_filler(rem - 1) + "\n").encode("ascii")
    if buf:
        yield bytes(buf)


def iter_body(total, kind):
    """Validate kind/size eagerly and return a generator yielding exactly total bytes."""
    if kind == "json":
        floor = len(b"[\n") + len(b"\n]\n") + JSON_TAIL_MIN
        if total < floor:
            raise BadParam(
                "type=json requires at least %d bytes, got %d (use type=text for tiny bodies)"
                % (floor, total)
            )
        return _gen_json(total)
    if kind == "text":
        return _gen_text(total)
    raise BadParam("type must be 'json' or 'text', got %r" % kind)


def content_type_for(kind):
    return "application/json; charset=utf-8" if kind == "json" else "text/plain; charset=utf-8"


def _binary_sample(size):
    """Deterministic binary payload of exact byte length for inspecting binary frames."""
    if size <= 0:
        return b""
    pattern = bytes(range(256))
    return (pattern * (size // 256 + 1))[:size]


# ── Endpoint catalog (drives both the HTML index page and startup banner) ────

ROUTES_DOC = [
    {
        "path": "/slow",
        "name": "Slow Response",
        "desc": "Sleeps for delay seconds before responding. Useful for testing loading states, "
                "elapsed timers, and request cancellation. Combine with size for slow + large responses.",
        "params": [
            ("delay", "3", "Delay in seconds (0 - 300)"),
            ("size", "0", "Optional body size to return after delaying, e.g. 5mb"),
            ("type", "json", "Body format when size > 0: json / text"),
        ],
        "examples": ["/slow?delay=3", "/slow?delay=30", "/slow?delay=5&size=10mb"],
    },
    {
        "path": "/big",
        "name": "Large Response Body",
        "desc": "Returns a response of the exact requested size with an accurate Content-Length "
                "for determinate progress bars. Streamed in 64 KB chunks without buffering in RAM.",
        "params": [
            ("size", "5mb", "1mb / 5mb / 10mb / 20mb / 50mb, or any byte count up to 512mb"),
            ("type", "json", "json = valid JSON array (for syntax highlighting/folding); text = plain lines"),
            ("chunked", "0", "Set to 1 to use Transfer-Encoding: chunked without Content-Length"),
        ],
        "examples": [
            "/big?size=1mb", "/big?size=5mb", "/big?size=10mb",
            "/big?size=20mb", "/big?size=50mb",
            "/big?size=5mb&type=text", "/big?size=10mb&chunked=1",
        ],
    },
    {
        "path": "/stream",
        "name": "Chunked Drip Stream",
        "desc": "Uses chunked transfer encoding and emits chunks spaced by interval seconds. "
                "Designed for testing live streaming progress and mid-stream cancellation.",
        "params": [
            ("chunks", "20", "Number of chunks (1 - 10000)"),
            ("interval", "0.2", "Seconds between chunks (0 - 60)"),
            ("chunk_size", "64kb", "Size of each chunk"),
        ],
        "examples": [
            "/stream?chunks=20&interval=0.2",
            "/stream?chunks=100&interval=0.5&chunk_size=256kb",
            "/stream?chunks=10&interval=3",
        ],
    },
    {
        "path": "/status/<code>",
        "name": "Arbitrary HTTP Status",
        "desc": "Returns the requested HTTP status code with a JSON body. "
                "204 and 304 omit the body per RFC 9110.",
        "params": [
            ("<code>", "-", "Path parameter (200 - 599)"),
        ],
        "examples": ["/status/201", "/status/204", "/status/400", "/status/404", "/status/500", "/status/503"],
    },
    {
        "path": "/abort",
        "name": "Mid-Transfer Disconnect",
        "desc": "Declares a large Content-Length, writes only 'after' bytes, then abruptly closes the socket. "
                "Forces clients to hit unexpected EOF while reading the body.",
        "params": [
            ("declare", "10mb", "Declared Content-Length header"),
            ("after", "1mb", "Bytes actually written before closing (must be <= declare)"),
        ],
        "examples": ["/abort", "/abort?declare=50mb&after=5mb", "/abort?declare=1mb&after=0"],
    },
    {
        "path": "/headers",
        "name": "Oversized Response Headers",
        "desc": "Emits many large custom response headers to test header list layout and wrapping. "
                "Note: many HTTP clients cap total header size (e.g. curl ~300 KB); the final example exceeds that.",
        "params": [
            ("count", "50", "Number of custom headers (1 - 500)"),
            ("size", "1kb", "Byte length of each header value (1b - 64kb)"),
        ],
        "examples": ["/headers", "/headers?count=200&size=1kb", "/headers?count=5&size=32kb",
                     "/headers?count=200&size=2kb"],
    },
    {
        "path": "/empty",
        "name": "Empty Response Body",
        "desc": "Returns 200 OK with Content-Length: 0. Verifies the UI does not get stuck loading or error on empty bodies.",
        "params": [],
        "examples": ["/empty"],
    },
    {
        "path": "/llm",
        "name": "LLM SSE Stream",
        "desc": "Simulates OpenAI Chat Completions or Anthropic Messages SSE event streams "
                "(text/event-stream + chunked) with trailing token usage for testing delta assembly and TTFT/tok/s metrics.",
        "params": [
            ("provider", "openai", "Event format: openai / anthropic"),
            ("interval", "0.15", "Seconds between SSE events (0 - 60)"),
            ("tokens", "16", "Number of tokens (words) to emit (1 - 10000)"),
        ],
        "examples": [
            "/llm", "/llm?provider=anthropic",
            "/llm?interval=0.5&tokens=40", "/llm?interval=0&tokens=1000",
        ],
    },
    {
        "path": "/mcp",
        "name": "MCP Server (Streamable HTTP)",
        "desc": "Full-featured Model Context Protocol endpoint supporting both stateless 2026-07-28 "
                "(validates MCP-Protocol-Version / Mcp-Method / Mcp-Name headers, returning -32020 on mismatch) "
                "and session-based 2025-06-18 (initialize issues Mcp-Session-Id). Exposes tools (echo, inspect_schema, "
                "progress_stream over SSE, simulate_error), resources, prompts, ping, optional pagination, and Bearer auth. "
                "POST only (GET returns 405). Alias /mcp/sse defaults sse=1.",
        "params": [
            ("sse", "0", "Set to 1 to return all responses over text/event-stream with a server notification"),
            ("page_size", "0", "Items per page for */list cursor pagination (0 = return all, 1 - 50)"),
            ("delay", "0", "Artificial delay in seconds before answering each RPC call (0 - 60)"),
            ("auth", "-", "Optional Bearer token; when set, requires Authorization: Bearer <token>"),
        ],
        "examples": [
            "/mcp",
            "/mcp/sse",
            "/mcp?sse=1",
            "/mcp?page_size=2",
            "/mcp?delay=1",
            "/mcp?auth=secret",
        ],
    },
    {
        "path": "/mcp/legacy-sse",
        "name": "MCP Server (Legacy HTTP+SSE 2024-11-05)",
        "desc": "Dual-channel Legacy HTTP+SSE MCP server. GET /mcp/legacy-sse opens the SSE stream "
                "and emits event: endpoint pointing to /mcp/legacy-message?session=<id>; POST requests "
                "return 202 Accepted and push JSON-RPC responses & notifications over the GET SSE stream.",
        "params": [
            ("page_size", "0", "Items per page for */list cursor pagination (0 = return all, 1 - 50)"),
            ("delay", "0", "Artificial delay in seconds before answering each RPC call (0 - 60)"),
            ("auth", "-", "Optional Bearer token; when set, requires Authorization: Bearer <token>"),
        ],
        "examples": [
            "/mcp/legacy-sse",
            "/mcp/legacy-sse?page_size=2",
            "/mcp/legacy-sse?auth=secret",
        ],
    },
    {
        "path": "/ws",
        "name": "WebSocket Server (RFC 6455)",
        "desc": "Pure-stdlib RFC 6455 WebSocket server with echo, server-push, binary, and server-close modes. "
                "Copy buttons automatically produce ws:// URLs for pasting straight into GetCat. "
                "In echo/push mode, send JSON commands such as {\"cmd\":\"binary\",\"size\":256}, "
                "{\"cmd\":\"burst\",\"count\":10}, {\"cmd\":\"close\",\"code\":1000}, or {\"cmd\":\"drop\"}.",
        "params": [
            ("mode", "echo", "Behavior: echo / push / binary / close (also available as /ws/<mode>)"),
            ("delay", "0", "Handshake delay in seconds before 101 Switching Protocols (0 - 300)"),
            ("reject", "-", "Optional HTTP status (400 - 599) to reject the upgrade handshake"),
            ("auth", "-", "Optional Bearer token required on the upgrade request"),
            ("welcome", "1", "Send initial welcome frame on connect (default 1 in echo/push, 0 in close)"),
            ("interval", "1.0", "Push mode: seconds between pushed messages (0.01 - 60)"),
            ("count", "0", "Push mode: number of messages to push (0 = unlimited, max 10000)"),
            ("kind", "json", "Push mode: payload format (json / text / binary)"),
            ("size", "128", "Binary / push payload size in bytes (0 - 1mb)"),
            ("after", "0.5", "Close mode: seconds before server closes or drops the connection (0 - 60)"),
            ("code", "1000", "Close mode: WebSocket close code (1000 - 4999)"),
            ("reason", "-", "Close mode: UTF-8 close reason string"),
            ("drop", "0", "Close mode: set to 1 to abruptly close TCP without a Close frame"),
        ],
        "examples": [
            "/ws",
            "/ws/echo",
            "/ws/push?interval=0.5&count=10",
            "/ws/binary?size=256",
            "/ws/close?after=1&code=1008&reason=policy",
            "/ws?delay=3",
            "/ws?reject=403",
            "/ws?auth=secret",
        ],
    },
]


# ── Index page ───────────────────────────────────────────────────────────────

_INDEX_HEAD = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>GetCat Test Server</title>
<style>
:root {
  color-scheme: light dark;
  --bg: #fbfbfd; --fg: #1d1d1f; --muted: #6e6e73;
  --card: #ffffff; --line: #e5e5ea; --accent: #0071e3; --code-bg: #f2f2f7;
}
@media (prefers-color-scheme: dark) {
  :root {
    --bg: #161618; --fg: #f5f5f7; --muted: #98989d;
    --card: #1f1f22; --line: #333338; --accent: #4a9eff; --code-bg: #2a2a2e;
  }
}
* { box-sizing: border-box; }
body {
  margin: 0; padding: 48px 24px 80px; background: var(--bg); color: var(--fg);
  font: 15px/1.6 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
}
.wrap { max-width: 940px; margin: 0 auto; }
h1 { font-size: 30px; letter-spacing: -.02em; margin: 0 0 8px; }
.lede { color: var(--muted); margin: 0 0 8px; }
.base { color: var(--muted); margin: 0 0 40px; font-size: 14px; }
.card {
  background: var(--card); border: 1px solid var(--line); border-radius: 14px;
  padding: 22px 24px; margin-bottom: 18px;
}
.card h2 { font-size: 18px; margin: 0 0 2px; letter-spacing: -.01em; }
.card h2 .route {
  font: 500 14px/1 ui-monospace, SFMono-Regular, Menlo, monospace;
  color: var(--accent); margin-left: 10px;
}
.card p { color: var(--muted); margin: 6px 0 16px; }
table { width: 100%; border-collapse: collapse; margin-bottom: 16px; }
th, td { text-align: left; padding: 7px 10px 7px 0; border-bottom: 1px solid var(--line); vertical-align: top; }
th { font-size: 12px; font-weight: 600; color: var(--muted); text-transform: uppercase; letter-spacing: .04em; }
td:first-child, th:first-child { width: 120px; }
td:nth-child(2), th:nth-child(2) { width: 90px; }
code {
  font: 13px/1.5 ui-monospace, SFMono-Regular, Menlo, monospace;
  background: var(--code-bg); padding: 1px 6px; border-radius: 5px;
}
.ex { display: flex; flex-wrap: wrap; gap: 8px; }
.ex .item { display: flex; align-items: stretch; border: 1px solid var(--line); border-radius: 8px; overflow: hidden; }
.ex a {
  font: 13px/1 ui-monospace, SFMono-Regular, Menlo, monospace;
  color: var(--fg); text-decoration: none; padding: 8px 10px; background: var(--code-bg);
}
.ex a:hover { color: var(--accent); }
.ex button {
  border: 0; border-left: 1px solid var(--line); background: transparent; cursor: pointer;
  color: var(--muted); font-size: 12px; padding: 0 10px; font-family: inherit; white-space: nowrap;
}
.ex button:hover { color: var(--accent); }
.note { color: var(--muted); font-size: 13px; margin-top: 40px; }
.note code { font-size: 12px; }
</style>
</head>
<body>
<div class="wrap">
<h1>GetCat Test Server</h1>
<p class="lede">Local hostile endpoints for debugging GetCat: slow responses, huge bodies, SSE streams, MCP, WebSockets, and disconnects.</p>
<p class="base">Base URL <code id="base">-</code> ·
Click a path to inspect it in your browser, or click "Copy" to copy a full URL (<code>http://</code> or <code>ws://</code>) for GetCat.</p>
"""

_INDEX_TAIL = """<p class="note">
Tip: Opening links like <code>/big?size=50mb</code> in a browser will download 50 MB; test those inside GetCat instead.<br>
HTTP endpoints accept GET / POST / PUT / PATCH / DELETE / HEAD / OPTIONS interchangeably (except <code>/mcp</code> which requires POST and <code>/ws*</code> which requires a WebSocket upgrade).<br>
Quick CLI check: <code>curl -s -o /dev/null -w '%{size_download} bytes in %{time_total}s\\n' "URL"</code>.
</p>
</div>
<script>
document.getElementById('base').textContent = location.origin;
document.addEventListener('click', function (e) {
  const btn = e.target.closest('button[data-copy]');
  if (!btn) return;
  const path = btn.dataset.copy;
  let origin = location.origin;
  if (path === '/ws' || path.startsWith('/ws/') || path.startsWith('/ws?')) {
    origin = origin.replace(/^http:/, 'ws:').replace(/^https:/, 'wss:');
  }
  navigator.clipboard.writeText(origin + path).then(function () {
    const old = btn.textContent;
    btn.textContent = 'Copied';
    setTimeout(function () { btn.textContent = old; }, 1200);
  });
});
</script>
</body>
</html>
"""


def render_index():
    out = [_INDEX_HEAD]
    for route in ROUTES_DOC:
        out.append('<div class="card">\n')
        out.append('<h2>%s<span class="route">%s</span></h2>\n'
                   % (html.escape(route["name"]), html.escape(route["path"])))
        out.append("<p>%s</p>\n" % html.escape(route["desc"]))
        if route["params"]:
            out.append("<table><tr><th>Param</th><th>Default</th><th>Description</th></tr>\n")
            for name, default, desc in route["params"]:
                out.append("<tr><td><code>%s</code></td><td><code>%s</code></td><td>%s</td></tr>\n"
                           % (html.escape(name), html.escape(default), html.escape(desc)))
            out.append("</table>\n")
        out.append('<div class="ex">\n')
        for example in route["examples"]:
            safe = html.escape(example, quote=True)
            out.append('<span class="item"><a href="%s">%s</a>'
                       '<button data-copy="%s">Copy</button></span>\n' % (safe, safe, safe))
        out.append("</div>\n</div>\n")
    out.append(_INDEX_TAIL)
    return "".join(out)


# ── MCP fixtures ─────────────────────────────────────────────────────────────

_MCP_SERVER_INFO = {"name": "GetCat TestServer", "version": "1.0"}
_LEGACY_SSE_SESSIONS = {}
_LEGACY_SSE_LOCK = threading.Lock()

_MCP_TOOLS = [
    {
        "name": "echo",
        "description": "Echo back arguments.text as a single text block.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "Text to echo back"},
            },
            "required": ["text"],
        },
    },
    {
        "name": "inspect_schema",
        "description": "Exercises every schema field type (string, integer, number, boolean, enum, object, array) "
                       "and returns json, markdown, or multi-block content.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": {"type": "string", "description": "Report title"},
                "count": {"type": "integer", "description": "Whole-number item count"},
                "ratio": {"type": "number", "description": "Floating-point ratio (e.g. 0.75)"},
                "verbose": {"type": "boolean", "description": "Include extra details"},
                "format": {
                    "type": "string",
                    "enum": ["json", "markdown", "blocks"],
                    "description": "Output shape for testing GetCat's result viewer",
                },
                "metadata": {"type": "object", "description": "Arbitrary JSON object"},
                "tags": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "JSON array of tag strings",
                },
            },
            "required": ["title", "count"],
        },
    },
    {
        "name": "progress_stream",
        "description": "Streams notifications/progress and notifications/message over text/event-stream "
                       "before returning the final JSON-RPC result.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "steps": {"type": "integer", "description": "Number of progress steps (1 - 20, default 4)"},
                "interval_ms": {"type": "integer", "description": "Delay per step in ms (0 - 5000, default 200)"},
                "label": {"type": "string", "description": "Optional task label"},
            },
        },
    },
    {
        "name": "simulate_error",
        "description": "Triggers a tool-level error (isError: true), a JSON-RPC error (-32001), or an HTTP 500.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "kind": {
                    "type": "string",
                    "enum": ["tool_error", "rpc_error", "http_500"],
                    "description": "Failure mode to simulate",
                },
                "message": {"type": "string", "description": "Custom error message"},
            },
            "required": ["kind"],
        },
    },
]

_MCP_RESOURCES = [
    {
        "uri": "getcat://server/info",
        "name": "Server Info",
        "description": "Runtime metadata, active MCP protocol era, and received request headers (JSON).",
        "mimeType": "application/json",
    },
    {
        "uri": "getcat://guides/debugging.md",
        "name": "Debugging Guide",
        "description": "Short Markdown cheat sheet for testing GetCat against the local test server.",
        "mimeType": "text/markdown",
    },
    {
        "uri": "getcat://samples/endpoints.txt",
        "name": "Endpoints Summary",
        "description": "Plain-text summary of routes exposed by tools/testserver/server.py.",
        "mimeType": "text/plain",
    },
]

_MCP_PROMPTS = [
    {
        "name": "diagnose_http",
        "description": "Build a single-message prompt to diagnose an HTTP status failure.",
        "arguments": [
            {"name": "status", "description": "HTTP status code (e.g. 502)", "required": True},
            {"name": "endpoint", "description": "Optional failing URL or path", "required": False},
        ],
    },
    {
        "name": "api_review",
        "description": "Build a multi-message prompt to review an HTTP endpoint design.",
        "arguments": [
            {"name": "method", "description": "HTTP method (e.g. POST)", "required": True},
            {"name": "url", "description": "Target endpoint URL", "required": True},
            {"name": "focus", "description": "Optional review focus (auth, pagination, errors)", "required": False},
        ],
    },
]

_DEBUGGING_GUIDE_MD = """# GetCat Local Debugging Guide

Use `tools/testserver/server.py` to test GetCat without external network calls:

- **HTTP edge cases**: `/slow`, `/big`, `/stream`, `/abort`, `/headers`, `/empty`, `/status/<code>`
- **LLM SSE streaming**: `/llm?provider=openai` and `/llm?provider=anthropic`
- **MCP**: `http://127.0.0.1:8765/mcp` (supports both `2026-07-28` stateless and `2025-06-18` session modes)
- **WebSocket**: `ws://127.0.0.1:8765/ws` (`echo`, `push`, `binary`, `close` modes)
"""


def _paginate(items, params, page_size):
    """Slice items according to optional page_size and stringified integer cursor."""
    if page_size <= 0:
        return items, None
    cursor_raw = params.get("cursor")
    start = 0
    if cursor_raw is not None and cursor_raw != "":
        try:
            start = int(str(cursor_raw), 10)
        except ValueError:
            raise BadParam("invalid cursor: %r" % cursor_raw) from None
        if start < 0:
            raise BadParam("cursor must be non-negative, got %d" % start)
    end = start + page_size
    page = items[start:end]
    next_cursor = str(end) if end < len(items) else None
    return page, next_cursor


# ── WebSocket RFC 6455 helpers ───────────────────────────────────────────────

def _ws_read_exact(rfile, n):
    """Read exactly n bytes from a buffered stream, raising EOFError on early EOF."""
    if n == 0:
        return b""
    buf = bytearray()
    while len(buf) < n:
        chunk = rfile.read(n - len(buf))
        if not chunk:
            raise EOFError("WebSocket stream closed mid-frame")
        buf.extend(chunk)
    return bytes(buf)


def _ws_unmask(payload, mask):
    """XOR-unmask a client WebSocket payload using fast big-int arithmetic in C."""
    if not payload:
        return b""
    length = len(payload)
    mask_rep = (mask * (length // 4 + 1))[:length]
    unmasked = int.from_bytes(payload, "big") ^ int.from_bytes(mask_rep, "big")
    return unmasked.to_bytes(length, "big")


def _ws_encode_frame(opcode, payload):
    """Encode an unmasked server-to-client RFC 6455 frame with FIN=1."""
    b0 = 0x80 | (opcode & 0x0F)
    n = len(payload)
    if n < 126:
        header = struct.pack("!BB", b0, n)
    elif n < 65536:
        header = struct.pack("!BBH", b0, 126, n)
    else:
        header = struct.pack("!BBQ", b0, 127, n)
    return header + payload


def _ws_close_payload(code=1000, reason=""):
    """Build a Close frame payload (RFC 6455 caps control frames at 125 bytes)."""
    if code is None:
        return b""
    reason_bytes = (reason or "").encode("utf-8")[:123]
    return struct.pack("!H", code) + reason_bytes


class _WsTooBig(Exception):
    """Raised when an incoming WebSocket frame or message exceeds MAX_WS_FRAME."""


def _ws_recv_frame(rfile):
    """Read one raw RFC 6455 frame and return (fin, opcode, payload_bytes)."""
    b0, b1 = _ws_read_exact(rfile, 2)
    fin = bool(b0 & 0x80)
    opcode = b0 & 0x0F
    masked = bool(b1 & 0x80)
    length = b1 & 0x7F
    if length == 126:
        length = struct.unpack("!H", _ws_read_exact(rfile, 2))[0]
    elif length == 127:
        length = struct.unpack("!Q", _ws_read_exact(rfile, 8))[0]
    if length > MAX_WS_FRAME:
        raise _WsTooBig("frame length %d exceeds limit %d" % (length, MAX_WS_FRAME))
    mask = _ws_read_exact(rfile, 4) if masked else None
    payload = _ws_read_exact(rfile, length)
    if mask is not None:
        payload = _ws_unmask(payload, mask)
    return fin, opcode, payload


# ── Request handler ──────────────────────────────────────────────────────────

class TestHandler(BaseHTTPRequestHandler):
    # HTTP/1.1 is required for chunked transfer encoding, keep-alive, and WebSocket upgrades.
    # Every response must declare either an exact Content-Length or Transfer-Encoding: chunked.
    protocol_version = "HTTP/1.1"
    server_version = "GetCatTestServer/1.1"
    sys_version = ""

    # ---- Framework-level error tolerance ----

    def handle_one_request(self):
        # After a client cancels or /abort shuts down the socket, the stdlib handler
        # still attempts a final flush on wfile. Swallow socket errors cleanly instead
        # of printing noisy tracebacks.
        try:
            super().handle_one_request()
        except (BrokenPipeError, ConnectionResetError, OSError, ValueError):
            self.close_connection = True

    def finish(self):
        try:
            super().finish()
        except (OSError, ValueError):
            pass

    # ---- Routing ----

    def _dispatch(self):
        parsed = urlparse(self.path)
        path = parsed.path.rstrip("/") or "/"
        self.route_path = path
        self.query = {k: v[0] for k, v in parse_qs(parsed.query, keep_blank_values=True).items()}
        is_ws_upgrade = (
            (path == "/ws" or path.startswith("/ws/"))
            and "websocket" in (self.headers.get("Upgrade") or "").lower()
        )
        if not is_ws_upgrade:
            self._drain_request_body()
        else:
            self.request_body = b""
        try:
            endpoint = self._route(path)
            if endpoint is None:
                self.send_json(404, {
                    "error": "no such endpoint",
                    "path": path,
                    "hint": "open / to see the endpoint catalog",
                })
                return
            endpoint()
        except BadParam as exc:
            self.send_json(400, {"error": "bad parameter", "detail": str(exc)})
        except (BrokenPipeError, ConnectionResetError):
            self.log_message("client disconnected early: %s", self.path)
            self.close_connection = True

    # Handle every HTTP method uniformly so changing methods in GetCat needs no URL edits.
    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = do_OPTIONS = _dispatch

    def _route(self, path):
        if path == "/":
            return self.ep_index
        if path.startswith("/status/"):
            return self.ep_status
        if path in ("/mcp", "/mcp/sse"):
            return self.ep_mcp
        if path == "/mcp/legacy-sse":
            return self.ep_mcp_legacy_sse
        if path == "/mcp/legacy-message":
            return self.ep_mcp_legacy_message
        if path in ("/ws", "/ws/echo", "/ws/push", "/ws/binary", "/ws/close"):
            return self.ep_ws
        return {
            "/slow": self.ep_slow,
            "/big": self.ep_big,
            "/stream": self.ep_stream,
            "/abort": self.ep_abort,
            "/headers": self.ep_headers,
            "/empty": self.ep_empty,
            "/llm": self.ep_llm,
        }.get(path)

    def _drain_request_body(self):
        """Drain the request body (keeping up to KEEP_BODY bytes for /mcp).

        Under HTTP/1.1 keep-alive, leaving unread body bytes on the socket would
        corrupt the framing of the next request on the same connection.
        """
        kept = bytearray()
        try:
            length = self.headers.get("Content-Length")
            if length:
                remaining = int(length)
                while remaining > 0:
                    data = self.rfile.read(min(remaining, WRITE_CHUNK))
                    if not data:
                        break
                    remaining -= len(data)
                    if len(kept) < KEEP_BODY:
                        kept += data[:KEEP_BODY - len(kept)]
            elif "chunked" in (self.headers.get("Transfer-Encoding") or "").lower():
                while True:
                    line = self.rfile.readline()
                    if not line:
                        break
                    size = int(line.strip().split(b";")[0] or b"0", 16)
                    if size == 0:
                        self.rfile.readline()
                        break
                    data = self.rfile.read(size)
                    self.rfile.readline()
                    if len(kept) < KEEP_BODY:
                        kept += data[:KEEP_BODY - len(kept)]
        except (ValueError, OSError):
            self.close_connection = True
        self.request_body = bytes(kept)

    # ---- Response helpers ----

    def _is_head(self):
        return self.command == "HEAD"

    def start(self, code, content_type, length=None, extra=None, chunked=False):
        if self._is_head():
            # HEAD must not carry a body; chunked responses have no known total so report 0.
            chunked = False
            length = 0 if length is None else length
        self.send_response(code)
        self.send_header("Content-Type", content_type)
        if chunked:
            self.send_header("Transfer-Encoding", "chunked")
        elif length is not None:
            self.send_header("Content-Length", str(length))
        for key, value in extra or ():
            self.send_header(key, value)
        self.end_headers()

    def send_json(self, code, payload, extra=None):
        body = json.dumps(payload, ensure_ascii=False, indent=2).encode("utf-8")
        self.start(code, "application/json; charset=utf-8", len(body), extra)
        if not self._is_head():
            self.wfile.write(body)

    def send_text(self, code, text, content_type="text/plain; charset=utf-8", extra=None):
        body = text.encode("utf-8")
        self.start(code, content_type, len(body), extra)
        if not self._is_head():
            self.wfile.write(body)

    def write_plain(self, chunks):
        """Write fixed-length body chunks; total length must match Content-Length."""
        if self._is_head():
            return 0
        written = 0
        for chunk in chunks:
            self.wfile.write(chunk)
            written += len(chunk)
        return written

    def write_chunked(self, chunks):
        """Emit HTTP/1.1 chunked frames: hex length + CRLF + data + CRLF, ending with 0."""
        if self._is_head():
            return 0
        written = 0
        for chunk in chunks:
            if not chunk:
                continue
            self.wfile.write(b"%X\r\n" % len(chunk))
            self.wfile.write(chunk)
            self.wfile.write(b"\r\n")
            self.wfile.flush()
            written += len(chunk)
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()
        return written

    def _check_bearer_auth(self):
        """Return None if ?auth=<token> is absent or satisfied, else an error message."""
        expected = self.query.get("auth")
        if not expected:
            return None
        actual = (self.headers.get("Authorization") or "").strip()
        if actual != "Bearer %s" % expected:
            return "missing or invalid Authorization header (expected 'Bearer <token>')"
        return None

    # ---- HTTP & Streaming endpoints ----

    def ep_index(self):
        body = render_index().encode("utf-8")
        self.start(200, "text/html; charset=utf-8", len(body))
        if not self._is_head():
            self.wfile.write(body)

    def ep_slow(self):
        delay = parse_float(self.query.get("delay"), 3.0, 0.0, MAX_DELAY, "delay")
        size = parse_size(self.query.get("size"), 0)
        kind = (self.query.get("type") or "json").lower()
        chunks = iter_body(size, kind) if size else None   # Validate before sleeping

        began = time.monotonic()
        time.sleep(delay)
        elapsed = round(time.monotonic() - began, 3)

        if chunks is not None:
            self.start(200, content_type_for(kind), size,
                       extra=[("X-GetCat-Delay-Seconds", str(delay))])
            self.write_plain(chunks)
        else:
            self.send_json(200, {
                "endpoint": "/slow",
                "delay_seconds": delay,
                "slept_seconds": elapsed,
                "method": self.command,
            })

    def ep_big(self):
        size = parse_size(self.query.get("size"), 5 * 1024 * 1024)
        kind = (self.query.get("type") or "json").lower()
        chunked = parse_bool(self.query.get("chunked"))
        chunks = iter_body(size, kind)
        extra = [("X-GetCat-Body-Bytes", str(size))]
        if chunked:
            self.start(200, content_type_for(kind), extra=extra, chunked=True)
            self.write_chunked(chunks)
        else:
            self.start(200, content_type_for(kind), size, extra=extra)
            self.write_plain(chunks)

    def ep_stream(self):
        count = parse_int(self.query.get("chunks"), 20, 1, 10000, "chunks")
        interval = parse_float(self.query.get("interval"), 0.2, 0.0, 60.0, "interval")
        chunk_size = parse_size(self.query.get("chunk_size"), 64 * 1024, name="chunk_size")
        if chunk_size < 1:
            raise BadParam("chunk_size must be at least 1 byte")
        if count * chunk_size > MAX_BODY:
            raise BadParam("chunks * chunk_size = %d bytes, exceeds max %d" % (count * chunk_size, MAX_BODY))
        self.start(200, "text/plain; charset=utf-8", chunked=True, extra=[
            ("X-GetCat-Total-Chunks", str(count)),
            ("X-GetCat-Chunk-Size", str(chunk_size)),
            ("X-GetCat-Total-Bytes", str(count * chunk_size)),
        ])
        self.write_chunked(self._drip(count, interval, chunk_size))

    def _drip(self, count, interval, chunk_size):
        for i in range(1, count + 1):
            if i > 1 and interval:
                time.sleep(interval)
            label = "chunk %04d/%04d " % (i, count)
            if chunk_size > len(label):
                label += _filler(chunk_size - len(label) - 1) + "\n"
            yield label.encode("ascii")[:chunk_size]

    def ep_llm(self):
        """Simulate an LLM SSE stream in OpenAI Chat Completions or Anthropic Messages format."""
        provider = (self.query.get("provider") or "openai").lower()
        if provider not in ("openai", "anthropic"):
            raise BadParam("provider must be 'openai' or 'anthropic', got %r" % provider)
        interval = parse_float(self.query.get("interval"), 0.15, 0.0, 60.0, "interval")
        words = ("HTTP 429 means the client sent too many requests "
                 "and should slow down before retrying .").split(" ")
        tokens = parse_int(self.query.get("tokens"), len(words), 1, 10000, "tokens")
        # Cycle through the vocabulary so arbitrarily long generations can be tested.
        pieces = [words[i % len(words)] + " " for i in range(tokens)]

        def sse(event, payload):
            data = json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
            if event:
                return ("event: %s\ndata: %s\n\n" % (event, data)).encode("utf-8")
            return ("data: %s\n\n" % data).encode("utf-8")

        def openai_events():
            for piece in pieces:
                yield sse(None, {"choices": [{"delta": {"content": piece}}]})
            yield sse(None, {"choices": [],
                             "usage": {"prompt_tokens": 12, "completion_tokens": tokens}})
            yield b"data: [DONE]\n\n"

        def anthropic_events():
            yield sse("message_start",
                      {"type": "message_start",
                       "message": {"usage": {"input_tokens": 12, "output_tokens": 1}}})
            yield sse("content_block_start",
                      {"type": "content_block_start", "index": 0,
                       "content_block": {"type": "text", "text": ""}})
            for piece in pieces:
                yield sse("content_block_delta",
                          {"type": "content_block_delta", "index": 0,
                           "delta": {"type": "text_delta", "text": piece}})
            yield sse("content_block_stop", {"type": "content_block_stop", "index": 0})
            yield sse("message_delta",
                      {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                       "usage": {"output_tokens": tokens}})
            yield sse("message_stop", {"type": "message_stop"})

        def drip(events):
            for i, event in enumerate(events):
                if i and interval:
                    time.sleep(interval)
                yield event

        events = openai_events() if provider == "openai" else anthropic_events()
        self.start(200, "text/event-stream; charset=utf-8", chunked=True,
                   extra=[("Cache-Control", "no-store"),
                          ("X-GetCat-Provider", provider)])
        self.write_chunked(drip(events))

    def ep_status(self):
        raw = self.route_path.rsplit("/", 1)[-1]
        try:
            code = int(raw, 10)
        except ValueError:
            raise BadParam("status code must be an integer, got %r" % raw) from None
        if not 200 <= code <= 599:
            raise BadParam(
                "status code must be between 200 and 599, got %d (1xx interim responses are not supported)"
                % code
            )
        if code in (204, 304):
            # RFC 9110 forbids a message body and Content-Length on 204/304.
            self.send_response(code)
            self.end_headers()
            return
        self.send_json(code, {
            "endpoint": "/status/%d" % code,
            "status": code,
            "reason": self.responses.get(code, ("Unknown",))[0] if code in self.responses else "Unknown",
            "method": self.command,
        })

    def ep_abort(self):
        declare = parse_size(self.query.get("declare"), 10 * 1024 * 1024, name="declare")
        after = parse_size(self.query.get("after"), 1 * 1024 * 1024, name="after")
        if after > declare:
            raise BadParam("after (%d) cannot exceed declare (%d)" % (after, declare))
        chunks = iter_body(declare, "json")

        self.start(200, "application/json; charset=utf-8", declare,
                   extra=[("X-GetCat-Will-Abort-After", str(after))])
        if not self._is_head():
            sent = 0
            for chunk in chunks:
                if sent + len(chunk) >= after:
                    self.wfile.write(chunk[: after - sent])
                    sent = after
                    break
                self.wfile.write(chunk)
                sent += len(chunk)
            try:
                self.wfile.flush()
            except (OSError, ValueError):
                pass
        self.log_message("declared %d bytes, closing socket after %d bytes", declare, after)
        self.close_connection = True
        try:
            self.connection.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.connection.close()

    def ep_headers(self):
        count = parse_int(self.query.get("count"), 50, 1, 500, "count")
        size = parse_size(self.query.get("size"), 1024, max_size=64 * 1024)
        if size < 1:
            raise BadParam("size must be between 1 byte and 64kb, got %d" % size)
        extra = [("X-GetCat-Test-%03d" % i, _filler(size)) for i in range(1, count + 1)]
        self.send_json(200, {
            "endpoint": "/headers",
            "header_count": count,
            "value_bytes": size,
            "total_header_bytes": count * (size + len("X-GetCat-Test-000: \r\n")),
        }, extra=extra)

    def ep_empty(self):
        self.start(200, "application/json; charset=utf-8", 0)

    # ---- MCP (Streamable HTTP) ----

    @staticmethod
    def _mcp_sse_frame(payload):
        data = json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
        return ("event: message\ndata: %s\n\n" % data).encode("utf-8")

    def _mcp_error(self, http_code, rpc_code, message, msg_id=None, data=None, extra=None):
        error = {"code": rpc_code, "message": message}
        if data is not None:
            error["data"] = data
        envelope = {"jsonrpc": "2.0", "id": msg_id, "error": error}
        lq = getattr(self, "_legacy_queue", None)
        if lq is not None:
            lq.put(self._mcp_sse_frame(envelope))
            return
        self.send_json(http_code, envelope, extra=extra)

    def _mcp_result(self, msg_id, result, extra=None, use_sse=False, method=""):
        envelope = {"jsonrpc": "2.0", "id": msg_id, "result": result}
        lq = getattr(self, "_legacy_queue", None)
        if lq is not None:
            lq.put(self._mcp_sse_frame(envelope))
            return
        if not use_sse:
            self.send_json(200, envelope, extra=extra)
            return
        headers = list(extra or ()) + [("Cache-Control", "no-store")]
        self.start(200, "text/event-stream; charset=utf-8", chunked=True, extra=headers)
        note = {
            "jsonrpc": "2.0",
            "method": "notifications/message",
            "params": {
                "level": "info",
                "logger": "testserver.mcp",
                "data": "Handled %s over SSE" % (method or "request"),
            },
        }
        self.write_chunked([self._mcp_sse_frame(note), self._mcp_sse_frame(envelope)])

    def ep_mcp(self):
        """Streamable HTTP MCP server supporting both 2026-07-28 (stateless) and 2025-06-18 (session).

        Protocol era is inferred from params._meta["io.modelcontextprotocol/protocolVersion"]:
        - Stateless 2026-07-28: validates mirrored MCP-Protocol-Version, Mcp-Method, and
          Mcp-Name headers against the JSON-RPC body (-32020 HeaderMismatch on mismatch).
        - Session 2025-06-18 (and 2025-03-26 / 2025-11-25): initialize issues Mcp-Session-Id;
          subsequent requests must include that header.
        """
        if self.command == "DELETE":
            if self.headers.get("Mcp-Session-Id") is None:
                self._mcp_error(400, -32600, "missing Mcp-Session-Id header")
                return
            self.start(204, "application/json; charset=utf-8", 0)
            return

        if self.command != "POST":
            # Streamable HTTP endpoints only accept POST (and DELETE for session teardown).
            self._mcp_error(
                405, -32600, "MCP endpoint only accepts POST", extra=[("Allow", "POST, DELETE")],
            )
            return

        delay = parse_float(self.query.get("delay"), 0.0, 0.0, 60.0, "delay")
        page_size = parse_int(self.query.get("page_size"), 0, 0, 50, "page_size")
        use_sse = parse_bool(self.query.get("sse"), default=(self.route_path == "/mcp/sse"))

        auth_err = self._check_bearer_auth()
        if auth_err is not None:
            self._mcp_error(401, -32001, auth_err, extra=[("WWW-Authenticate", 'Bearer realm="GetCatTestServer"')])
            return

        try:
            msg = json.loads(self.request_body.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._mcp_error(400, -32700, "request body is not valid JSON: %s" % exc)
            return
        if not isinstance(msg, dict):
            self._mcp_error(400, -32600, "request body must be a single JSON-RPC object")
            return

        msg_id = msg.get("id")
        method = msg.get("method")
        params = msg.get("params") if isinstance(msg.get("params"), dict) else {}
        meta = params.get("_meta") if isinstance(params.get("_meta"), dict) else {}
        meta_version = meta.get("io.modelcontextprotocol/protocolVersion")
        if not isinstance(method, str):
            self._mcp_error(400, -32600, "missing 'method' field", msg_id)
            return

        if delay:
            time.sleep(delay)

        if meta_version is not None:
            self._mcp_stateless(msg_id, method, params, meta_version, page_size, use_sse)
        else:
            self._mcp_session(msg_id, method, params, page_size, use_sse)

    def _mcp_stateless(self, msg_id, method, params, meta_version, page_size, use_sse):
        """Handle stateless 2026-07-28 requests after verifying header/body mirroring."""
        if meta_version != "2026-07-28":
            self._mcp_error(
                400, -32022, "unsupported protocol version: %s" % meta_version,
                msg_id, data={"supported": ["2026-07-28"]},
            )
            return

        header_version = self.headers.get("MCP-Protocol-Version")
        if header_version != meta_version:
            self._mcp_error(
                400, -32020,
                "HeaderMismatch: MCP-Protocol-Version is %r, body _meta has %r"
                % (header_version, meta_version),
                msg_id,
            )
            return

        header_method = self.headers.get("Mcp-Method")
        if header_method != method:
            self._mcp_error(
                400, -32020,
                "HeaderMismatch: Mcp-Method is %r, body method is %r"
                % (header_method, method),
                msg_id,
            )
            return

        # Named operations mirror their target identifier in Mcp-Name (matching getcat-core).
        expected_name = None
        if method in ("tools/call", "prompts/get"):
            expected_name = params.get("name")
        elif method == "resources/read":
            expected_name = params.get("uri")
        if expected_name is not None:
            header_name = self.headers.get("Mcp-Name")
            if header_name != expected_name:
                self._mcp_error(
                    400, -32020,
                    "HeaderMismatch: Mcp-Name is %r, body target is %r"
                    % (header_name, expected_name),
                    msg_id,
                )
                return

        if msg_id is None:
            # Notifications return 202 Accepted with an empty body.
            self.start(202, "application/json; charset=utf-8", 0)
            return

        self._mcp_dispatch(
            msg_id, method, params, stateless=True, page_size=page_size, use_sse=use_sse,
        )

    def _mcp_session(self, msg_id, method, params, page_size, use_sse):
        """Handle session-based 2025-06-18 requests."""
        if method == "initialize":
            requested = params.get("protocolVersion")
            known = ("2025-03-26", "2025-06-18", "2025-11-25")
            negotiated = requested if requested in known else "2025-06-18"
            self._mcp_result(
                msg_id,
                {
                    "protocolVersion": negotiated,
                    "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
                    "serverInfo": _MCP_SERVER_INFO,
                },
                extra=[("Mcp-Session-Id", uuid.uuid4().hex)],
                use_sse=use_sse,
                method=method,
            )
            return

        if self.headers.get("Mcp-Session-Id") is None:
            self._mcp_error(
                400, -32600,
                "missing Mcp-Session-Id header: call initialize first and copy the response header",
                msg_id,
            )
            return

        if msg_id is None:
            # notifications/initialized and other notifications return 202 with no body.
            self.start(202, "application/json; charset=utf-8", 0)
            return

        self._mcp_dispatch(
            msg_id, method, params, stateless=False, page_size=page_size, use_sse=use_sse,
        )

    def _mcp_dispatch(self, msg_id, method, params, stateless, page_size, use_sse):
        server_meta = {"io.modelcontextprotocol/serverInfo": _MCP_SERVER_INFO}

        def decorate_list(payload):
            if stateless:
                payload.update({
                    "ttlMs": 60000,
                    "cacheScope": "public",
                    "resultType": "complete",
                    "_meta": server_meta,
                })
            return payload

        def decorate_call(payload):
            if stateless:
                payload.update({"resultType": "complete", "_meta": server_meta})
            return payload

        if method == "ping":
            self._mcp_result(msg_id, decorate_call({}), use_sse=use_sse, method=method)
            return

        if method == "tools/list":
            items, next_cursor = _paginate(_MCP_TOOLS, params, page_size)
            payload = {"tools": items}
            if next_cursor is not None:
                payload["nextCursor"] = next_cursor
            self._mcp_result(msg_id, decorate_list(payload), use_sse=use_sse, method=method)
            return

        if method == "tools/call":
            self._mcp_call_tool(msg_id, params, stateless, decorate_call, use_sse)
            return

        if method == "resources/list":
            items, next_cursor = _paginate(_MCP_RESOURCES, params, page_size)
            payload = {"resources": items}
            if next_cursor is not None:
                payload["nextCursor"] = next_cursor
            self._mcp_result(msg_id, decorate_list(payload), use_sse=use_sse, method=method)
            return

        if method == "resources/read":
            self._mcp_read_resource(msg_id, params, stateless, decorate_call, use_sse)
            return

        if method == "prompts/list":
            items, next_cursor = _paginate(_MCP_PROMPTS, params, page_size)
            payload = {"prompts": items}
            if next_cursor is not None:
                payload["nextCursor"] = next_cursor
            self._mcp_result(msg_id, decorate_list(payload), use_sse=use_sse, method=method)
            return

        if method == "prompts/get":
            self._mcp_get_prompt(msg_id, params, decorate_call, use_sse)
            return

        # Stateless 2026-07-28 uses HTTP 404 for unknown RPC methods; session mode uses HTTP 200.
        http_code = 404 if stateless else 200
        self._mcp_error(http_code, -32601, "method not implemented: %s" % method, msg_id)

    def _mcp_call_tool(self, msg_id, params, stateless, decorate_call, use_sse):
        name = params.get("name")
        args = params.get("arguments") if isinstance(params.get("arguments"), dict) else {}

        if name == "echo":
            payload = {"content": [{"type": "text", "text": str(args.get("text", ""))}]}
            if not stateless:
                payload["isError"] = False
            self._mcp_result(msg_id, decorate_call(payload), use_sse=use_sse, method="tools/call")
            return

        if name == "inspect_schema":
            title = str(args.get("title", ""))
            count = args.get("count", 0)
            ratio = args.get("ratio")
            verbose = args.get("verbose")
            fmt = str(args.get("format") or "json")
            metadata = args.get("metadata")
            tags = args.get("tags")
            summary = {
                "title": title,
                "count": count,
                "ratio": ratio,
                "verbose": verbose,
                "format": fmt,
                "metadata": metadata,
                "tags": tags,
            }
            if fmt == "markdown":
                md = (
                    "# %s\n\n"
                    "- **count**: `%s`\n"
                    "- **ratio**: `%s`\n"
                    "- **verbose**: `%s`\n"
                    "- **tags**: `%s`\n\n"
                    "```json\n%s\n```\n"
                ) % (
                    title or "(untitled)",
                    count,
                    ratio,
                    verbose,
                    tags,
                    json.dumps(metadata, ensure_ascii=False, indent=2),
                )
                content = [{"type": "text", "text": md}]
            elif fmt == "blocks":
                content = [
                    {"type": "text", "text": "Title: %s (count=%s)" % (title or "(untitled)", count)},
                    {"type": "text", "text": json.dumps(summary, ensure_ascii=False, indent=2)},
                    {"type": "text", "text": "Extra block for verifying multi-block rendering."},
                ]
            else:
                content = [{"type": "text", "text": json.dumps(summary, ensure_ascii=False, indent=2)}]
            payload = {"content": content}
            if not stateless:
                payload["isError"] = False
            self._mcp_result(msg_id, decorate_call(payload), use_sse=use_sse, method="tools/call")
            return

        if name == "progress_stream":
            steps = parse_int(args.get("steps"), 4, 1, 20, "steps")
            interval_ms = parse_int(args.get("interval_ms"), 200, 0, 5000, "interval_ms")
            label = str(args.get("label") or "demo-job")

            def stream_events():
                yield self._mcp_sse_frame({
                    "jsonrpc": "2.0",
                    "method": "notifications/message",
                    "params": {
                        "level": "info",
                        "logger": "testserver.progress",
                        "data": "Starting %s (%d steps)" % (label, steps),
                    },
                })
                for step in range(1, steps + 1):
                    if interval_ms:
                        time.sleep(interval_ms / 1000.0)
                    yield self._mcp_sse_frame({
                        "jsonrpc": "2.0",
                        "method": "notifications/progress",
                        "params": {
                            "progressToken": "progress-%s" % msg_id,
                            "progress": step,
                            "total": steps,
                            "message": "%s: step %d/%d" % (label, step, steps),
                        },
                    })
                result = {
                    "content": [{
                        "type": "text",
                        "text": "Completed %s in %d steps." % (label, steps),
                    }],
                }
                if not stateless:
                    result["isError"] = False
                yield self._mcp_sse_frame({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": decorate_call(result),
                })

            lq = getattr(self, "_legacy_queue", None)
            if lq is not None:
                def pump():
                    for frame in stream_events():
                        lq.put(frame)

                threading.Thread(target=pump, daemon=True).start()
                return

            self.start(200, "text/event-stream; charset=utf-8", chunked=True,
                       extra=[("Cache-Control", "no-store")])
            self.write_chunked(stream_events())
            return

        if name == "simulate_error":
            kind = str(args.get("kind") or "")
            message = str(args.get("message") or ("Simulated %s failure" % (kind or "unknown")))
            if kind == "tool_error":
                payload = {
                    "content": [{"type": "text", "text": message}],
                    "isError": True,
                }
                self._mcp_result(msg_id, decorate_call(payload), use_sse=use_sse, method="tools/call")
                return
            if kind == "rpc_error":
                self._mcp_error(
                    400 if stateless else 200,
                    -32001,
                    message,
                    msg_id,
                    data={"simulated": True, "kind": "rpc_error"},
                )
                return
            if kind == "http_500":
                self.send_text(500, "Simulated HTTP 500 error: %s\n" % message)
                return
            self._mcp_error(
                400, -32602,
                "kind must be one of 'tool_error', 'rpc_error', 'http_500'; got %r" % kind,
                msg_id,
            )
            return

        self._mcp_error(400, -32602, "unknown tool: %r" % name, msg_id)

    def ep_mcp_legacy_sse(self):
        """Legacy HTTP+SSE (2024-11-05) SSE stream endpoint (GET only)."""
        if self.command != "GET":
            self._mcp_error(
                405, -32600, "Legacy SSE endpoint only accepts GET", extra=[("Allow", "GET")],
            )
            return

        auth_err = self._check_bearer_auth()
        if auth_err is not None:
            self._mcp_error(
                401, -32001, auth_err, extra=[("WWW-Authenticate", 'Bearer realm="GetCatTestServer"')],
            )
            return

        sid = uuid.uuid4().hex
        q = queue.Queue()
        with _LEGACY_SSE_LOCK:
            _LEGACY_SSE_SESSIONS[sid] = q

        fwd = {"session": sid}
        for key in ("auth", "page_size", "delay"):
            if key in self.query:
                fwd[key] = self.query[key]
        endpoint_uri = "/mcp/legacy-message?" + urlencode(fwd)

        self.start(200, "text/event-stream; charset=utf-8", chunked=True,
                   extra=[("Cache-Control", "no-store")])

        def stream():
            try:
                yield ("event: endpoint\ndata: %s\n\n" % endpoint_uri).encode("utf-8")
                while True:
                    try:
                        frame = q.get(timeout=15.0)
                    except queue.Empty:
                        yield b": keepalive\n\n"
                        continue
                    if frame is None:
                        break
                    yield frame
            finally:
                with _LEGACY_SSE_LOCK:
                    _LEGACY_SSE_SESSIONS.pop(sid, None)

        self.write_chunked(stream())

    def ep_mcp_legacy_message(self):
        """Legacy HTTP+SSE (2024-11-05) message POST endpoint."""
        if self.command != "POST":
            self._mcp_error(
                405, -32600, "Legacy message endpoint only accepts POST", extra=[("Allow", "POST")],
            )
            return

        auth_err = self._check_bearer_auth()
        if auth_err is not None:
            self._mcp_error(
                401, -32001, auth_err, extra=[("WWW-Authenticate", 'Bearer realm="GetCatTestServer"')],
            )
            return

        sid = self.query.get("session") or ""
        with _LEGACY_SSE_LOCK:
            q = _LEGACY_SSE_SESSIONS.get(sid)
        if q is None:
            self._mcp_error(404, -32001, "unknown or closed SSE session: %r" % sid)
            return

        delay = parse_float(self.query.get("delay"), 0.0, 0.0, 60.0, "delay")
        page_size = parse_int(self.query.get("page_size"), 0, 0, 50, "page_size")

        try:
            msg = json.loads(self.request_body.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._mcp_error(400, -32700, "request body is not valid JSON: %s" % exc)
            return
        if not isinstance(msg, dict):
            self._mcp_error(400, -32600, "request body must be a single JSON-RPC object")
            return

        msg_id = msg.get("id")
        method = msg.get("method")
        params = msg.get("params") if isinstance(msg.get("params"), dict) else {}
        if not isinstance(method, str):
            self._mcp_error(400, -32600, "missing 'method' field", msg_id)
            return

        if msg_id is None:
            self.start(202, "application/json; charset=utf-8", 0)
            return

        if delay:
            time.sleep(delay)

        self._legacy_queue = q
        try:
            if method == "initialize":
                self._mcp_result(
                    msg_id,
                    {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
                        "serverInfo": _MCP_SERVER_INFO,
                    },
                )
            else:
                self._mcp_dispatch(
                    msg_id, method, params, stateless=False, page_size=page_size, use_sse=False,
                )
        finally:
            self._legacy_queue = None

        self.start(202, "application/json; charset=utf-8", 0)

    def _mcp_read_resource(self, msg_id, params, stateless, decorate_call, use_sse):
        uri = params.get("uri")
        if uri == "getcat://server/info":
            info = {
                "server": _MCP_SERVER_INFO,
                "protocol_era": "2026-07-28 (stateless)" if stateless else "2025-06-18 (session)",
                "timestamp": round(time.time(), 3),
                "received_headers": {k: v for k, v in self.headers.items()},
            }
            contents = [{
                "uri": uri,
                "mimeType": "application/json",
                "text": json.dumps(info, ensure_ascii=False, indent=2),
            }]
        elif uri == "getcat://guides/debugging.md":
            contents = [{
                "uri": uri,
                "mimeType": "text/markdown",
                "text": _DEBUGGING_GUIDE_MD,
            }]
        elif uri == "getcat://samples/endpoints.txt":
            lines = ["%-16s %s" % (r["path"], r["name"]) for r in ROUTES_DOC]
            contents = [{
                "uri": uri,
                "mimeType": "text/plain",
                "text": "\n".join(lines) + "\n",
            }]
        else:
            self._mcp_error(400, -32602, "unknown resource URI: %r" % uri, msg_id)
            return

        self._mcp_result(msg_id, decorate_call({"contents": contents}), use_sse=use_sse, method="resources/read")

    def _mcp_get_prompt(self, msg_id, params, decorate_call, use_sse):
        name = params.get("name")
        args = params.get("arguments") if isinstance(params.get("arguments"), dict) else {}

        if name == "diagnose_http":
            status = str(args.get("status") or "").strip()
            if not status:
                self._mcp_error(400, -32602, "missing required prompt argument 'status'", msg_id)
                return
            endpoint = str(args.get("endpoint") or "/api/example").strip()
            messages = [{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": "Explain why %s might return HTTP %s and list the top 3 checks to run."
                            % (endpoint, status),
                },
            }]
            self._mcp_result(
                msg_id,
                decorate_call({"description": "HTTP failure diagnosis prompt", "messages": messages}),
                use_sse=use_sse,
                method="prompts/get",
            )
            return

        if name == "api_review":
            method_name = str(args.get("method") or "").strip()
            url = str(args.get("url") or "").strip()
            if not method_name or not url:
                self._mcp_error(400, -32602, "missing required prompt arguments 'method' and 'url'", msg_id)
                return
            focus = str(args.get("focus") or "status codes, idempotency, and error format").strip()
            messages = [
                {
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": "Review the endpoint `%s %s` with a focus on %s."
                                % (method_name.upper(), url, focus),
                    },
                },
                {
                    "role": "assistant",
                    "content": {
                        "type": "text",
                        "text": "Provide concrete request/response examples and highlight edge cases.",
                    },
                },
            ]
            self._mcp_result(
                msg_id,
                decorate_call({"description": "Multi-message API review prompt", "messages": messages}),
                use_sse=use_sse,
                method="prompts/get",
            )
            return

        self._mcp_error(400, -32602, "unknown prompt: %r" % name, msg_id)

    # ---- WebSocket (RFC 6455) ----

    def ep_ws(self):
        """Pure-stdlib RFC 6455 WebSocket server with echo, push, binary, and close modes."""
        path_suffix = self.route_path[len("/ws/"):] if self.route_path.startswith("/ws/") else ""
        mode = (path_suffix or self.query.get("mode") or "echo").lower()
        if mode not in ("echo", "push", "binary", "close"):
            raise BadParam("mode must be one of 'echo', 'push', 'binary', 'close'; got %r" % mode)

        # Validate all query parameters up front so mistakes surface as clean HTTP 400 JSON.
        delay = parse_float(self.query.get("delay"), 0.0, 0.0, MAX_DELAY, "delay")
        reject_raw = self.query.get("reject")
        reject_code = parse_int(reject_raw, 0, 400, 599, "reject") if reject_raw else None
        welcome_default = mode in ("echo", "push")
        welcome = parse_bool(self.query.get("welcome"), default=welcome_default)
        push_interval = parse_float(self.query.get("interval"), 1.0, 0.01, 60.0, "interval")
        push_count = parse_int(self.query.get("count"), 0, 0, 10000, "count")
        push_kind = (self.query.get("kind") or "json").lower()
        if push_kind not in ("json", "text", "binary"):
            raise BadParam("kind must be 'json', 'text', or 'binary'; got %r" % push_kind)
        payload_size = parse_size(self.query.get("size"), 128, max_size=MAX_WS_BINARY, name="size")
        close_after = parse_float(self.query.get("after"), 0.5, 0.0, 60.0, "after")
        close_code = parse_int(self.query.get("code"), 1000, 1000, 4999, "code")
        close_reason = self.query.get("reason")
        if close_reason is None:
            close_reason = "Server closed connection"
        close_drop = parse_bool(self.query.get("drop"), default=False)

        if delay:
            time.sleep(delay)

        auth_err = self._check_bearer_auth()
        if auth_err is not None:
            self.send_json(
                401,
                {"error": "unauthorized", "detail": auth_err},
                extra=[("WWW-Authenticate", 'Bearer realm="GetCatTestServer"')],
            )
            return

        if reject_code is not None:
            self.send_json(reject_code, {
                "error": "handshake rejected",
                "status": reject_code,
                "mode": mode,
            })
            return

        upgrade = (self.headers.get("Upgrade") or "").lower()
        ws_key = (self.headers.get("Sec-WebSocket-Key") or "").strip()
        if upgrade != "websocket" or not ws_key:
            host = self.headers.get("Host") or "127.0.0.1:8765"
            self.send_json(
                426,
                {
                    "error": "WebSocket upgrade required",
                    "hint": "Connect using GetCat WebSocket mode: ws://%s%s" % (host, self.path),
                    "mode": mode,
                },
                extra=[("Upgrade", "websocket"), ("Connection", "Upgrade")],
            )
            return

        # Complete RFC 6455 handshake and switch the TCP connection to WebSocket framing.
        accept = base64.b64encode(
            hashlib.sha1((ws_key + _WS_GUID).encode("ascii")).digest()
        ).decode("ascii")
        self.send_response(101, "Switching Protocols")
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", accept)
        self.send_header("X-GetCat-WS-Mode", mode)
        self.end_headers()
        self.wfile.flush()
        # Prevent BaseHTTPRequestHandler from parsing further HTTP requests after WS exits.
        self.close_connection = True

        write_lock = threading.Lock()
        stop_event = threading.Event()
        close_sent = threading.Event()

        def send_frame(opcode, data):
            if stop_event.is_set() and opcode != WS_OP_CLOSE:
                return False
            frame = _ws_encode_frame(opcode, data)
            with write_lock:
                try:
                    self.wfile.write(frame)
                    self.wfile.flush()
                    return True
                except (BrokenPipeError, ConnectionResetError, OSError, ValueError):
                    stop_event.set()
                    return False

        def send_text(text):
            return send_frame(WS_OP_TEXT, text.encode("utf-8"))

        def send_json_frame(obj):
            return send_text(json.dumps(obj, ensure_ascii=False))

        def send_close(code=1000, reason=""):
            if close_sent.is_set():
                return
            close_sent.set()
            send_frame(WS_OP_CLOSE, _ws_close_payload(code, reason))

        def drop_tcp():
            stop_event.set()
            close_sent.set()
            try:
                self.connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                self.connection.close()
            except OSError:
                pass

        def handle_json_command(cmd_obj):
            """Handle interactive JSON commands; returns False if the session should terminate."""
            cmd = str(cmd_obj.get("cmd") or "").lower()
            if cmd == "ping":
                send_json_frame({"type": "pong", "ts": round(time.time(), 3)})
                return True
            if cmd == "echo":
                send_json_frame({
                    "type": "echo",
                    "data": cmd_obj.get("data"),
                    "ts": round(time.time(), 3),
                })
                return True
            if cmd == "binary":
                try:
                    n = parse_size(cmd_obj.get("size"), 128, max_size=MAX_WS_BINARY, name="size")
                except BadParam as exc:
                    send_json_frame({"type": "error", "detail": str(exc)})
                    return True
                send_frame(WS_OP_BINARY, _binary_sample(max(1, n)))
                return True
            if cmd == "burst":
                try:
                    burst_count = parse_int(cmd_obj.get("count"), 20, 1, 5000, "count")
                    burst_interval = parse_float(cmd_obj.get("interval"), 0.05, 0.0, 10.0, "interval")
                    burst_size = parse_size(cmd_obj.get("size"), 64, max_size=64 * 1024, name="size")
                except BadParam as exc:
                    send_json_frame({"type": "error", "detail": str(exc)})
                    return True

                def run_burst():
                    for seq in range(1, burst_count + 1):
                        if stop_event.is_set():
                            return
                        if seq > 1 and burst_interval and stop_event.wait(burst_interval):
                            return
                        ok = send_json_frame({
                            "type": "burst",
                            "seq": seq,
                            "total": burst_count,
                            "payload": _filler(burst_size),
                            "ts": round(time.time(), 3),
                        })
                        if not ok:
                            return

                threading.Thread(target=run_burst, daemon=True).start()
                return True
            if cmd == "close":
                try:
                    c_code = parse_int(cmd_obj.get("code"), 1000, 1000, 4999, "code")
                except BadParam as exc:
                    send_json_frame({"type": "error", "detail": str(exc)})
                    return True
                c_reason = str(cmd_obj.get("reason") or "Closed by command")
                send_close(c_code, c_reason)
                stop_event.set()
                return False
            if cmd == "drop":
                drop_tcp()
                return False
            send_json_frame({
                "type": "error",
                "detail": "unknown command %r (supported: ping, echo, binary, burst, close, drop)" % cmd,
            })
            return True

        worker_thread = None
        try:
            if mode in ("echo", "push") and welcome:
                send_json_frame({
                    "type": "welcome",
                    "endpoint": self.route_path,
                    "mode": mode,
                    "query": self.query,
                    "commands": ["ping", "echo", "binary", "burst", "close", "drop"],
                })
            elif mode == "binary" and payload_size > 0:
                send_frame(WS_OP_BINARY, _binary_sample(payload_size))

            if mode == "push":
                def push_loop():
                    seq = 0
                    while not stop_event.is_set():
                        if push_count and seq >= push_count:
                            return
                        if seq > 0 and stop_event.wait(push_interval):
                            return
                        seq += 1
                        if push_kind == "binary":
                            ok = send_frame(WS_OP_BINARY, _binary_sample(max(1, payload_size)))
                        elif push_kind == "text":
                            label = "push #%04d " % seq
                            body = (label + _filler(max(0, payload_size - len(label))))[:max(len(label), payload_size)]
                            ok = send_text(body)
                        else:
                            ok = send_json_frame({
                                "type": "push",
                                "seq": seq,
                                "total": push_count or None,
                                "ts": round(time.time(), 3),
                            })
                        if not ok:
                            return

                worker_thread = threading.Thread(target=push_loop, daemon=True)
                worker_thread.start()

            elif mode == "close":
                def close_timer():
                    if close_after and stop_event.wait(close_after):
                        return
                    if close_drop:
                        drop_tcp()
                    else:
                        send_close(close_code, close_reason)
                        stop_event.set()
                        # Give the client a short window to echo Close, then unblock rfile.read.
                        time.sleep(0.25)
                        try:
                            self.connection.shutdown(socket.SHUT_RD)
                        except OSError:
                            pass

                worker_thread = threading.Thread(target=close_timer, daemon=True)
                worker_thread.start()

            # Main WebSocket frame loop with RFC 6455 fragmentation reassembly.
            frag_opcode = None
            frag_buf = bytearray()
            while True:
                try:
                    fin, opcode, payload = _ws_recv_frame(self.rfile)
                except _WsTooBig as exc:
                    send_close(1009, str(exc))
                    break
                except (EOFError, BrokenPipeError, ConnectionResetError, OSError, ValueError):
                    break

                # Control frames (may arrive interleaved between data fragments).
                if opcode == WS_OP_PING:
                    send_frame(WS_OP_PONG, payload)
                    continue
                if opcode == WS_OP_PONG:
                    continue
                if opcode == WS_OP_CLOSE:
                    code = struct.unpack("!H", payload[:2])[0] if len(payload) >= 2 else 1000
                    reason = payload[2:].decode("utf-8", errors="replace") if len(payload) > 2 else ""
                    send_close(code, reason)
                    break

                # Data frames (Text, Binary, Continuation).
                if opcode in (WS_OP_TEXT, WS_OP_BINARY):
                    if fin:
                        msg_opcode, msg_bytes = opcode, payload
                    else:
                        frag_opcode = opcode
                        frag_buf = bytearray(payload)
                        continue
                elif opcode == WS_OP_CONT and frag_opcode is not None:
                    if len(frag_buf) + len(payload) > MAX_WS_FRAME:
                        send_close(1009, "reassembled message exceeds limit")
                        break
                    frag_buf.extend(payload)
                    if not fin:
                        continue
                    msg_opcode, msg_bytes = frag_opcode, bytes(frag_buf)
                    frag_opcode = None
                    frag_buf.clear()
                else:
                    send_close(1002, "unexpected opcode %d" % opcode)
                    break

                if stop_event.is_set():
                    break

                if mode == "binary":
                    send_frame(WS_OP_BINARY, msg_bytes)
                    continue

                if msg_opcode == WS_OP_BINARY:
                    send_frame(WS_OP_BINARY, msg_bytes)
                    continue

                # Text frame in echo/push/close mode: check for interactive JSON command first.
                text = msg_bytes.decode("utf-8", errors="replace")
                parsed_cmd = None
                stripped = text.lstrip()
                if stripped.startswith("{"):
                    try:
                        candidate = json.loads(text)
                        if isinstance(candidate, dict) and "cmd" in candidate:
                            parsed_cmd = candidate
                    except json.JSONDecodeError:
                        pass

                if parsed_cmd is not None:
                    if not handle_json_command(parsed_cmd):
                        break
                else:
                    send_text(text)
        finally:
            stop_event.set()
            if worker_thread is not None and worker_thread.is_alive():
                worker_thread.join(timeout=1.0)

    # ---- Logging ----

    def log_message(self, fmt, *args):
        print("[%s] %s - %s" % (time.strftime("%H:%M:%S"), self.address_string(), fmt % args), flush=True)


# ── Entry point ──────────────────────────────────────────────────────────────

def main(argv=None):
    parser = argparse.ArgumentParser(
        description="GetCat local test server: slow responses, huge bodies, SSE, MCP, WebSockets, and disconnects."
    )
    parser.add_argument(
        "--host",
        default="127.0.0.1",
        help="Bind address (default: 127.0.0.1; use 0.0.0.0 to allow LAN access)",
    )
    parser.add_argument(
        "--port",
        type=int,
        default=8765,
        help="Listen port (default: 8765; use 0 for an ephemeral port)",
    )
    args = parser.parse_args(argv)

    server = ThreadingHTTPServer((args.host, args.port), TestHandler)
    server.daemon_threads = True   # Exit promptly on Ctrl-C without waiting for slow handlers

    shown = "127.0.0.1" if args.host in ("", "0.0.0.0", "::") else args.host
    port = server.server_address[1]
    base = "http://%s:%d" % (shown, port)
    print("GetCat test server started")
    print("  Index page     %s/" % base)
    for route in ROUTES_DOC:
        print("  %-14s %s" % (route["path"], route["name"]))
    print("Press Ctrl-C to stop.\n", flush=True)

    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\nStopped.")
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
