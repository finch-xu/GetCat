## GetCat 1.3.0

### ✨ Highlights
- **Network diagnostics (`DIAG`)**: Added a dedicated **Network diagnostics** request type in the URL-bar kind menu to inspect end-to-end connectivity for any IP, domain, or API URL right inside GetCat:
  - Detects local egress, proxy settings, and Fake-IP / CGNAT environments.
  - Runs pure-Rust RFC 1035 DNS record queries comparing system DNS against a configurable public DNS server.
  - Probes dual-stack (IPv4 / IPv6) TCP and ICMP reachability and latency.
  - Performs cross-platform unprivileged traceroute (macOS, Linux, Windows) with asynchronous PTR reverse lookups.
  - Probes TLS 1.2 / 1.3, post-quantum key exchange, HTTP/2, and HTTP/3 support alongside full X.509 certificate chain inspection.
  - Supports configurable options (IP family, max hops, probes per hop, PTR resolution, public DNS), Markdown / CLI report export, both left/right and top/bottom split layouts via the workspace split toggle, and an **Open network diagnostics** shortcut on failed HTTP responses that opens a pre-filled `DIAG` tab next to the failed tab.
- **Unified request type menu & semantic badges**: Replaced the URL-bar method selector with a popover menu featuring a 4×2 HTTP method grid and grouped sections for **Realtime** (WebSocket, SSE event stream GET preset), **AI protocols** (MCP), and **Network diagnostics** (`DIAG`), with full keyboard navigation (arrow keys, Enter/Space, Esc). Tabs, sidebar, history, command palette, and runner rows now display consistent `WS`, `MCP`, and `DIAG` badges, and mismatched URL schemes show a dismissible switch hint instead of silently altering the tab.
- **MCP request tabs (three-pane console)**: Promoted MCP debugging from the side drawer into full request tabs that can be saved in collections and inherit folder/request headers, query params, auth, and variables. Includes a URL-bar protocol version picker, Connect / Reconnect control, and three resizable panes for searchable capabilities (tools / resources / prompts with counts), auto-generated schema forms (`⌘/Ctrl+Enter` connects and calls), and results (**Result**, **JSON-RPC** with **Response** / **Request** wire views, and server notifications).
- **Dedicated WebSocket session view**: WebSocket requests now open in a resizable session layout showing connection status and per-direction message/byte counts at the top, handshake headers / params / auth and saved message templates on the left, and a filterable message timeline on the right with smart sticky-bottom auto-follow scrolling, a scroll-to-bottom toolbar action, horizontal/vertical scrollbars, a closable message detail panel, and a composer with JSON formatting, non-blocking invalid-JSON hints, and automatic clear after sending.
- **Unified result viewer & Markdown rendering**: HTTP/SSE, MCP, and WebSocket responses now share a selectable read-only result viewer supporting JSON Pretty/Raw, **Markdown / Raw** rendering (defaulting to Markdown for SSE streaming/completed text and `text/markdown` HTTP responses), soft wrap, in-view search, WYSIWYC copy, and consistent keyboard shortcuts (`⌘/Ctrl+Shift+C` copy, `Alt+Z` soft wrap, `Alt+Shift+F` format/Markdown toggle, `⌘/Ctrl+F` search).
- **Response diagnostics & HSTS in Advanced tab**: Summarizes HSTS policy status (max-age, `includeSubDomains`, `preload`, plain HTTP / IP address / invalid or clear notices), warns when TLS verification is disabled, and surfaces key diagnostic headers (`Cache-Status`, `Age`, `Cache-Control`, `Via`, `Server-Timing`, `X-Request-ID`, `Retry-After`).
- **Common headers picker for WebSocket & MCP**: Expanded the **Common headers** panel with WebSocket and MCP categories prioritized by the active protocol, filtering out protocol-managed headers and opening alongside WebSocket handshake headers or below MCP settings without obscuring the table.

### 🔄 Changes
- Retired the right-rail MCP tool drawer in favor of MCP request tabs from the URL-bar request type menu.
- Styled the tab strip new-tab (`+`) button with the primary accent variant for better visibility across light and dark themes.

### 🔧 Fixes
- The collection runner and `getcat-cli` now skip non-HTTP requests (WebSocket, MCP, and Network diagnostics) and clearly report the skipped count in the UI and stderr so skipped sessions are never mistaken for passes.
- Pre-filtered platform monospace font metadata (CoreText on macOS, fontdb on Linux) and made startup font validation lazy to eliminate spurious GPUI font warnings and speed up startup.

### ⚠️ Downgrade Notes
Older `1.2.x` versions can still read data written by `1.3.0` (plain HTTP files remain unchanged), but saved **MCP** and **Network diagnostics** requests appear as ordinary HTTP requests in `1.2.x`; editing and re-saving those requests or WebSocket requests in an older version will drop their explicit request kind and MCP / diagnostics settings.
