# GetCat Local Test Server

A dependency-free (Python 3 standard library only) local server that simulates HTTP edge cases, large responses, chunked and LLM SSE streams, an MCP (Model Context Protocol) server, and an RFC 6455 WebSocket server.

Use it during development to manually debug and verify GetCat's UI and networking behavior without depending on external APIs.

## Quick Start

```bash
python3 tools/testserver/server.py
python3 tools/testserver/server.py --port 9000 --host 0.0.0.0
```

| Flag | Default | Description |
| --- | --- | --- |
| `--host` | `127.0.0.1` | Bind address (`0.0.0.0` exposes the server on your LAN) |
| `--port` | `8765` | Listen port (`0` picks an ephemeral port) |

Once running, open `http://127.0.0.1:8765/` in a browser for an interactive endpoint catalog. Every example has a **Copy** button that copies the full `http://` or `ws://` URL ready to paste into GetCat.

---

## HTTP & Streaming Endpoints

Unless noted otherwise, HTTP endpoints accept `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD`, and `OPTIONS` interchangeably, draining any request body cleanly for HTTP/1.1 keep-alive.

| Endpoint | Purpose | Key Query Parameters | Examples |
| --- | --- | --- | --- |
| `/` | Interactive HTML endpoint catalog | — | `/` |
| `/slow` | Delayed response (wait state, timer, cancellation) | `delay` (`3`, 0–300s), `size` (`0`, up to `512mb`), `type` (`json`/`text`) | `/slow?delay=3`, `/slow?delay=5&size=10mb` |
| `/big` | Exact-size large body (tiering, spill-to-disk, progress) | `size` (`5mb`, up to `512mb`), `type` (`json`/`text`), `chunked` (`0`/`1`) | `/big?size=10mb`, `/big?size=50mb`, `/big?size=10mb&chunked=1` |
| `/stream` | Chunked drip stream (live progress & mid-stream cancel) | `chunks` (`20`, 1–10000), `interval` (`0.2`, 0–60s), `chunk_size` (`64kb`) | `/stream?chunks=20&interval=0.2` |
| `/llm` | LLM SSE stream with trailing `usage` (TTFT & tok/s) | `provider` (`openai`/`anthropic`), `interval` (`0.15`, 0–60s), `tokens` (`16`, 1–10000) | `/llm`, `/llm?provider=anthropic&tokens=40` |
| `/status/<code>` | Arbitrary HTTP status (`200`–`599`; `204`/`304` omit body) | Path param `<code>` | `/status/204`, `/status/404`, `/status/503` |
| `/abort` | Declares large `Content-Length` and closes socket mid-body | `declare` (`10mb`), `after` (`1mb`, `<= declare`) | `/abort`, `/abort?declare=50mb&after=5mb` |
| `/headers` | Flood of large custom response headers | `count` (`50`, 1–500), `size` (`1kb`, 1b–64kb) | `/headers?count=200&size=1kb` |
| `/empty` | `200 OK` with `Content-Length: 0` | — | `/empty` |

Quick verification from the command line:

```bash
curl -s -o /dev/null -w '%{size_download} bytes in %{time_total}s\n' "http://127.0.0.1:8765/big?size=5mb"
```

---

## MCP Server (`/mcp`, `/mcp/sse`, `/mcp/legacy-sse`, and `mcp_stdio.py`)

Supports all three MCP transports out of the box:

- **Streamable HTTP** (`/mcp`, `/mcp/sse`): `POST` JSON-RPC requests (`DELETE` closes sessions with `Mcp-Session-Id`). Supports both **Stateless `2026-07-28`** and **Session `2025-06-18`**.
- **Legacy HTTP+SSE `2024-11-05`** (`/mcp/legacy-sse` + `/mcp/legacy-message`): `GET /mcp/legacy-sse` opens the SSE stream and emits `event: endpoint`; `POST` requests return `202 Accepted` while responses and notifications stream over SSE.
- **Local Stdio** (`python3 tools/testserver/mcp_stdio.py`): newline-delimited JSON-RPC over `stdin`/`stdout` with `stderr` diagnostics (`echo`, `inspect_env`, `stderr_demo`, resources, and prompts).

### Protocol Versions

The server automatically detects which protocol era a request uses:

- **Stateless `2026-07-28`** — selected when `params._meta["io.modelcontextprotocol/protocolVersion"]` is present. Validates that `MCP-Protocol-Version`, `Mcp-Method`, and `Mcp-Name` (for `tools/call`, `resources/read`, and `prompts/get`) mirror the JSON-RPC body, returning HTTP `400` with JSON-RPC `-32020` (`HeaderMismatch`) on mismatch. List responses include `ttlMs`, `cacheScope`, `resultType`, and `_meta`.
- **Session `2025-06-18`** (also negotiates `2025-03-26` and `2025-11-25`) — `initialize` returns capabilities and an `Mcp-Session-Id` response header. Subsequent requests must send `Mcp-Session-Id`, and notifications (such as `notifications/initialized`) return `202` with an empty body.

### Query Parameters

| Parameter | Default | Description |
| --- | --- | --- |
| `sse` | `0` (`1` on `/mcp/sse`) | Wrap all responses in `text/event-stream` (`event: message`), preceded by a `notifications/message` event |
| `page_size` | `0` | Enable cursor pagination (`cursor` / `nextCursor`) on `tools/list`, `resources/list`, and `prompts/list` (`1`–`50`; `0` returns all items) |
| `delay` | `0` | Artificial delay in seconds before answering each JSON-RPC request (`0`–`60`) |
| `auth` | — | Require `Authorization: Bearer <token>` (returns HTTP `401` JSON-RPC `-32001` otherwise). When omitted, any `Authorization` header is accepted |

### Built-in Capabilities

- **`ping`** — returns `{}`.
- **Tools (`tools/list`, `tools/call`)**:
  - `echo` — echoes `arguments.text` (used by GetCat's built-in MCP templates).
  - `inspect_schema` — covers every schema field type supported by GetCat's MCP form builder (`string`, `integer`, `number`, `boolean`, `enum`, `object`, `array`). Set `format` to `json`, `markdown`, or `blocks` to test formatted JSON, Markdown rendering, and multi-block output.
  - `progress_stream` — always responds as `text/event-stream`, streaming `notifications/message` and `notifications/progress` events across `steps` (1–20, default 4) spaced by `interval_ms` (0–5000, default 200) before emitting the final result. Useful for testing GetCat's MCP **Notifications** tab.
  - `simulate_error` — set `kind` to `tool_error` (`isError: true`), `rpc_error` (JSON-RPC `-32001`), or `http_500` (plain-text HTTP 500) to exercise error display and the raw `JSON-RPC` wire inspector.
- **Resources (`resources/list`, `resources/read`)**:
  - `getcat://server/info` (`application/json`) — server metadata, protocol era, and received request headers.
  - `getcat://guides/debugging.md` (`text/markdown`) — Markdown debugging cheat sheet.
  - `getcat://samples/endpoints.txt` (`text/plain`) — plain-text route list.
- **Prompts (`prompts/list`, `prompts/get`)**:
  - `diagnose_http` — single-message prompt (`status` required, `endpoint` optional).
  - `api_review` — multi-message prompt (`method` and `url` required, `focus` optional).

### Examples

In GetCat, create an **MCP** request pointing to any of:

- `http://127.0.0.1:8765/mcp` (default JSON responses, all items in one page)
- `http://127.0.0.1:8765/mcp/sse` (SSE responses with server notifications on every call)
- `http://127.0.0.1:8765/mcp?page_size=2` (exercises cursor pagination across `*/list`)
- `http://127.0.0.1:8765/mcp?auth=secret` (exercises Bearer auth header inheritance)

Or test with `curl` (stateless `2026-07-28`):

```bash
curl -s http://127.0.0.1:8765/mcp \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'MCP-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: tools/list' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'
```

---

## WebSocket Server (`/ws`, `/ws/<mode>`)

Pure-stdlib RFC 6455 WebSocket server supporting text, binary, fragmented frames, automatic `Ping` -> `Pong` replies, and clean or abrupt close handling. Sending a plain HTTP request without `Upgrade: websocket` returns `426 Upgrade Required` with a `ws://` hint.

### Handshake Parameters (All `/ws*` Routes)

| Parameter | Default | Description |
| --- | --- | --- |
| `mode` | `echo` | One of `echo`, `push`, `binary`, `close` (also selectable via `/ws/<mode>`) |
| `delay` | `0` | Seconds to wait before returning `101 Switching Protocols` (`0`–`300`; tests connecting state, timeouts, and cancel-while-connecting) |
| `reject` | — | HTTP status (`400`–`599`) to reject the handshake instead of upgrading (e.g. `ws://127.0.0.1:8765/ws?reject=403`) |
| `auth` | — | Require `Authorization: Bearer <token>` on the upgrade request (returns `401` if missing/invalid) |
| `welcome` | `1` (`0` in `close`) | Send a JSON welcome message immediately after upgrade |

### Modes

- **`echo`** (`ws://127.0.0.1:8765/ws` or `/ws/echo`) — echoes text and binary frames as-is. JSON text frames containing a `"cmd"` key run interactive server commands (listed below).
- **`push`** (`ws://127.0.0.1:8765/ws/push` or `/ws?mode=push`) — pushes server messages on an interval while still accepting inbound messages and JSON commands.
  - `interval` (`1.0`, `0.01`–`60`s), `count` (`0` = unlimited, up to `10000`), `kind` (`json`/`text`/`binary`), `size` (`128`, up to `1mb` for `text`/`binary`).
- **`binary`** (`ws://127.0.0.1:8765/ws/binary` or `/ws?mode=binary`) — sends an initial binary sample frame of `size` bytes (default `128`, set `size=0` to skip) and echoes every inbound text or binary frame back as a **Binary** frame.
- **`close`** (`ws://127.0.0.1:8765/ws/close` or `/ws?mode=close`) — waits `after` seconds (`0.5`, `0`–`60`), then initiates a server Close frame (`code` `1000`–`4999`, default `1000`; `reason` string) or abruptly drops the TCP socket when `drop=1`.

### Interactive JSON Commands (`echo` & `push` Modes)

Save any of these as WebSocket message templates in GetCat to trigger server-side behaviors on demand:

```json
{"cmd": "ping"}
{"cmd": "echo", "data": {"hello": "world"}}
{"cmd": "binary", "size": 256}
{"cmd": "burst", "count": 20, "interval": 0.05, "size": 64}
{"cmd": "close", "code": 1000, "reason": "Normal closure"}
{"cmd": "drop"}
```

- `ping` — replies with `{"type": "pong", "ts": ...}`.
- `echo` — wraps `data` in a JSON envelope with a server timestamp.
- `binary` — sends a deterministic Binary frame of `size` bytes (`1`–`1mb`, default `128`).
- `burst` — streams `count` (`1`–`5000`) numbered JSON frames spaced by `interval` (`0`–`10`s) to test timeline updates, filtering, and batch trimming.
- `close` — triggers a clean server-initiated Close handshake with custom `code` and `reason`.
- `drop` — abruptly tears down the TCP socket without sending a Close frame.
