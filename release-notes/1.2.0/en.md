## GetCat 1.2.0

### ✨ Highlights
- **Request options**: Replaced the URL-bar HTTP version selector with a per-request **Request options** popover to configure Protocol (Auto / HTTP/1.1 / HTTP/2 / HTTP/3), TLS version (Auto / TLS 1.2 only / TLS 1.3 only), **Check connection security**, **Don't reuse connections**, and **Disable post-quantum key exchange**. Settings are saved per request, honored by the collection runner and `getcat-cli`, and mapped in curl import and code generation.
- **HTTP/3 (QUIC)**: Send requests over HTTP/3 from **Request options** (HTTPS only, direct without proxy, TLS 1.3 only). When a server advertises HTTP/3 via `Alt-Svc`, the **Advanced** tab suggests trying HTTP/3.
- **Request timeline**: Displays per-phase timing (Prepare, DNS, TCP, TLS, Waiting, Download) across every redirect hop at the top of the response pane—updating live in flight, pinpointing the failed phase on errors, and expanding into a waterfall view.
- **Connection security diagnostics & Advanced tab**: Inspect connection reuse, remote address, protocol, final URL, redirect chain, TLS version, cipher suite, key exchange with **Post-quantum** tag, and certificate checks. Enable **Check connection security** to probe server support for TLS 1.2, TLS 1.3, post-quantum key exchange, and HTTP/2 after responses.
- **Common headers picker**: Added a **Common headers** drawer on the request Headers tab with 42 curated presets across 7 categories, searchable by name, example value, description, and keywords, opening alongside the table without obscuring it.
- **In-app release notes & daily update checks**: **Settings → Check for updates** renders localized Markdown release notes (supporting both GitHub Releases and the OSS mirror, updating immediately on language switch) with direct links to the version page. GetCat now also checks for updates every 24 hours while running and links the official website and manual download page.
- **Editor font**: Search and apply installed monospace fonts in Settings with persistence and aligned virtual-scroll line metrics.
- **Redesigned Settings & open-source notices**: Rebuilt Settings with a two-column layout (searchable top-level navigation on the left, grouped cards on the right), and added in-app viewers for the Apache License 2.0 text and searchable **Third-party components** list (bundled with `THIRD-PARTY.md` across macOS, Linux, and Windows packages).

### 🔄 Changes
- Hybrid **Post-quantum** key exchange (`X25519MLKEM768`) is now preferred by default, matching modern browsers; it can be disabled per request in **Request options**.
- Refined light and dark themes with a Chinese traditional color palette, significantly improving text selection and editor search match contrast.
- Reorganized response tabs into **Body / Headers / Advanced** (plus **Ops** when pre/post operations exist), using compact selectable text rows sized to the editor font for easy drag-and-copy.
- Tool drawers now slide out to the left of the right icon bar, keeping the bar visible and highlighting the active tool; switching or closing Model Compare cancels in-flight requests.
- Upgraded to GPUI Kit 0.12.0 and updated core dependencies such as `cookie` to latest stable releases.

### 🔧 Fixes
- Fixed live SSE streaming display: automatically sends `Accept-Encoding: identity` for SSE requests (`Accept` containing `text/event-stream` or JSON body with top-level `"stream": true` when `Accept-Encoding` is unset) to avoid proxy/server compression buffering, refreshes the UI and byte count on incoming chunks, and adds auto-scrolling with a scrollbar during streaming.

### ⚠️ Downgrade Notes
Older `1.1.x` versions can still read data written by `1.2.0`, but editing and re-saving requests or settings in an older version will drop per-request **Request options** and the custom **Editor font** preference.
