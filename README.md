<div align="right">
<b>English</b> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.fr.md">Français</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a>
</div>

<div align="center">

<img src="crates/getcat-app/assets/logo/getcat.png" width="128" alt="GetCat">

# GetCat

**A native, cross-platform HTTP API client built with Rust + [GPUI](https://gpui.rs)**

No Postman, Just GetCat!

GPU-rendered · Light on resources · No account · Your data stays local · No Electron, No Tauri, No WebView

[![License](https://img.shields.io/badge/License-Apache%202.0-007EC6?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.100%2B-CE422B?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![GPUI](https://img.shields.io/badge/UI-GPUI-8B5CF6?style=flat-square)](https://gpui.rs)
[![macOS](https://img.shields.io/badge/macOS-000000?style=flat-square&logo=apple&logoColor=white)](https://github.com/finch-xu/GetCat/releases)
[![Linux](https://img.shields.io/badge/Linux-FCC624?style=flat-square&logo=linux&logoColor=black)](https://github.com/finch-xu/GetCat/releases)
[![Windows](https://img.shields.io/badge/Windows-0078D6?style=flat-square&logo=windows&logoColor=white)](https://github.com/finch-xu/GetCat/releases)

[Docs](https://getcat.io/docs) · [Official Site](https://getcat.io/) · [Benchmark](https://getcat.io/benchmark) · [![Ask DeepWiki](https://img.shields.io/badge/DeepWiki-Ask%20AI-0EA5E9?style=flat-square)](https://deepwiki.com/finch-xu/GetCat)

<img src="assets/screenshot.webp" width="900" alt="GetCat main window: request builder on the left, response viewer on the right">

</div>

## Highlights

- **Native performance, ultra-low memory & CPU**: GPU-rendered native Rust + GPUI window — no Electron, Tauri, or WebView. Cold-starts in `0.76 s`, idles at `0%` CPU and `~73 MB` RAM, and uses **17.9× less peak memory** on a 50 MB JSON response than mainstream Electron clients thanks to zero-copy streaming and three-tier rendering (syntax-highlighted, line-virtualized, and spill-to-disk).
- **All-in-one 13-protocol debugging**: far beyond REST — built-in **HTTP/1.1 · HTTP/2 · HTTP/3 (QUIC)**, **gRPC** (`.proto` & Server Reflection, unary and full streaming), **GraphQL** (schema introspection, completion & WebSocket subscriptions), **SSE**, **WebSocket**, **Socket.IO**, **MQTT** (3.1.1 / 5.0), **MCP** (Streamable HTTP, SSE & local Stdio 3-pane console), **S3** (AWS S3 / Cloudflare R2 / Aliyun OSS / Tencent COS / MinIO explorer, SigV4 breakdown & presigned URLs), **WebDAV** (`PROPFIND` / `207 Multi-Status` explorer & HTTP Wire Trace), **STUN / TURN**, headless **WebRTC**, and one-stop **Network Diagnostics (`DIAG`)** (DNS, unprivileged traceroute, TLS & X.509 chain audit).
- **Pin HTTP/3, custom TLS/DNS & modern auth**: explicitly pin **HTTP/3 (QUIC)**, `HTTP/2`, or `HTTP/1.1` per request, configure per-request timeouts, redirects, and Unix domain sockets, lock **TLS 1.2 / 1.3**, toggle connection reuse and **post-quantum hybrid key exchange (`X25519MLKEM768`)**, add custom **Root CA PEMs** and **DNS resolve overrides** (with proxy, custom CA & mTLS parity across WebSocket, GraphQL, gRPC, and MQTT), inspect live DNS / TCP / TLS / TTFB / download timing waterfalls, and sign requests with **JWT Bearer**, **OAuth 2.0** (PKCE, Client Credentials, Password, Device Code), AWS SigV4, Digest, or API Keys.
- **Built for AI agents (local MCP Server), LLM streaming & model comparison**: expose workspaces over Stdio via the bundled **`getcat-cli mcp` local MCP Server** to **Claude Code, Cursor, Windsurf, VS Code, and Codex** (read-only by default with automatic secret redaction & `Prod Guard`, plus opt-in `--allow-write` authoring); render SSE and NDJSON streams as live Markdown while parsing **OpenAI, Anthropic, Google Gemini (`generateContent` & Interactions API), DeepSeek / Qwen, and Ollama** with **TTFT, reasoning/thinking tokens, first-answer latency, and generation rate (`tok/s`)**; run 2–4 models side by side to compare throughput and cost, and import/export MCP client configs.
- **Local-first JSON, visual Git Source Control & zero-cloud sync**: no account, no telemetry, no forced cloud. Everything lives as human-readable local JSON files with built-in **Visual Git Source Control** (titlebar branch/sync capsule, secret-masked semantic API diffs, Bezier commit graph, branch management & rebase/merge conflict resolution, deterministic `CATALOG.md`), optional **S3 / OSS / WebDAV** self-hosted sync, four workspace encryption modes (including post-quantum team encryption `ML-KEM-768`), and the bundled CLI `getcat-cli`.
- **Scripting, load testing, local mock/capture & open ecosystem**: sandboxed JS pre/post scripts (with Postman `pm.*` compatibility) and visual JSON Schema / XPath / Regex assertions; live `{{variable}}` autocomplete, environment inheritance, `$faker` pipes, declarative `$response` chaining & opt-in 1Password `{{$op.*}}`; **Scheduled Tasks (`Cron`)**, concurrent **Load Testing** with self-contained HTML reports, and a local **Mock Server & HTTP/HTTPS Capture Proxy**; import **cURL, Postman, Bruno, Insomnia, OpenAPI & HAR**, export **OpenAPI 3.1** or offline **HTML5 / Markdown API docs**, and generate code for **11 targets**.
- **Unified cross-platform UI in 7 languages**: consistent native experience across **macOS, Linux, and Windows** (including a single-file portable `.exe`), featuring rich response viewers (GPU image preview, binary **Hex**, **XML**, and virtualized **JSON Table**), 10 color schemes (including WCAG AAA High Contrast), customizable shortcuts, and 7 built-in languages: **English** · **简体中文** · **繁體中文** · **日本語** · **Français** · **Deutsch** · **Español**.

## Performance

Measured side-by-side on Apple M5 (24 GB RAM, macOS) against **Product X** (a mainstream desktop API client built with Electron) over a 100% local test server, aggregating full process-tree memory (`phys_footprint`) and CPU:

- **17.9× less peak memory on a 50 MB JSON response** (`199 MB` vs. `3,549 MB`, CPU peak `34.6%` vs. `495.5%`) and **8.9× less memory after closing the tab** (`96 MB` vs. `851 MB`).
- **8.9× smaller app bundle** (`53.6 MB` vs. `478.4 MB`), **5.2× faster cold start to ready** (`0.76 s` vs. `4.01 s`), and **5.1× less steady-state memory after opening & closing 20 requests** (`106 MB` / `0.00%` CPU vs. `545 MB`).

<p align="center">
  <a href="https://getcat.io/benchmark">
    <img src="assets/benchmark-overview.webp" width="900" alt="GetCat vs. Product X performance overview">
  </a>
</p>

<p align="center">
  <a href="https://getcat.io/benchmark">
    <img src="assets/benchmark-stress.webp" width="900" alt="GetCat vs. Product X 50 MB JSON and SSE streaming curve">
  </a>
</p>

👉 **[View the full interactive macOS, Windows 11 & v1.5 → v1.6 benchmark report →](https://getcat.io/benchmark)**

## Install

Download the package for your platform [GitHub Releases](https://github.com/finch-xu/GetCat/releases)

<table>
  <thead>
    <tr><th>Platform</th><th>File</th><th>Download</th><th>Notes</th></tr>
  </thead>
  <tbody>
    <tr><td>macOS (Apple Silicon)</td><td><code>GetCat-macos-arm64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-arm64.dmg">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-arm64.dmg">China mirror</a></td><td rowspan="2">Signed and notarized — drag it into Applications</td></tr>
    <tr><td>macOS (Intel)</td><td><code>GetCat-macos-x64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-x64.dmg">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-x64.dmg">China mirror</a></td></tr>
    <tr><td>Linux (x64)</td><td><code>GetCat-linux-x64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-x64.tar.gz">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-x64.tar.gz">China mirror</a></td><td rowspan="2">Unpacks to <code>getcat</code> — see the system requirements below</td></tr>
    <tr><td>Linux (arm64)</td><td><code>GetCat-linux-arm64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-arm64.tar.gz">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-arm64.tar.gz">China mirror</a></td></tr>
    <tr><td>Windows (portable, x64) <strong>Recommended</strong></td><td><code>GetCat-windows-x64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.exe">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.exe">China mirror</a></td><td rowspan="2">Single file, runs from anywhere — see the system requirements below</td></tr>
    <tr><td>Windows (portable, arm64) <strong>Recommended</strong></td><td><code>GetCat-windows-arm64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.exe">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.exe">China mirror</a></td></tr>
    <tr><td>Windows (installer, x64)</td><td><code>GetCat-windows-x64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.msi">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.msi">China mirror</a></td><td rowspan="2">Installs per-user, no administrator needed; launches from the Start menu</td></tr>
    <tr><td>Windows (installer, arm64)</td><td><code>GetCat-windows-arm64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.msi">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.msi">China mirror</a></td></tr>
  </tbody>
</table>

<details>
<summary>Supported Linux distributions</summary>

Runs on mainstream desktop distributions from 2022 onward: **Ubuntu 22.04+**, **Debian 12+**, **Fedora 36+**, **Linux Mint 21+**, **openSUSE Leap 15.6+**, and rolling releases such as Arch and openSUSE Tumbleweed. Graphics drivers on these work out of the box — there is nothing extra to install.

Older releases won't run it: Ubuntu 20.04, Debian 11, and RHEL / Rocky / AlmaLinux 9 all sit below the glibc 2.35 floor.

Unpack it and run `./getcat`. To have it show up in the app grid (Ubuntu's "Show Applications") and the dock, turn on **Settings → General → Add to application menu**: GetCat writes a launcher and icon under `~/.local/share`, after which the Super key finds it and a right-click can "Add to Favorites" to pin it. Turn the switch off to remove them. On Wayland the window and dock icon also come from this launcher, so without it the taskbar shows a generic icon.

The launcher points at the current executable, so put `getcat` somewhere permanent before enabling it, for example:

```bash
tar -xzf GetCat-linux-x64.tar.gz
install -Dm755 getcat ~/.local/bin/getcat
~/.local/bin/getcat
```

If you move the file later, toggle the switch off and on again to refresh the path.

</details>

<details>
<summary>Blank window on Linux, or a Vulkan / no GPU found error</summary>

The interface is GPU-rendered through Vulkan. Desktop distributions normally ship the driver already, so check first:

```bash
vulkaninfo --summary
```

If that prints nothing or reports no devices, install the driver for your GPU:

| Environment | Command |
|---|---|
| Ubuntu / Debian with Intel or AMD graphics | `sudo apt install mesa-vulkan-drivers` |
| Fedora with Intel or AMD graphics | `sudo dnf install mesa-vulkan-drivers` |
| Arch with Intel or AMD graphics | `sudo pacman -S vulkan-intel` or `vulkan-radeon` |
| NVIDIA graphics | Install the proprietary driver (e.g. `nvidia-driver-550`); the open-source nouveau driver has no Vulkan |
| Virtual machine / no discrete GPU | Install `mesa-vulkan-drivers` to fall back to lavapipe software rendering — usable but slow |

</details>

<details>
<summary>Supported Windows versions</summary>

Requires **Windows 10 1803 (April 2018 Update) or later**, or Windows 11. The interface renders through Direct3D 11, so graphics hardware from around 2010 is enough (feature level 10.1 and up) — DirectX 12 is not required.

Either build works; the portable build is recommended (on ARM devices such as Snapdragon laptops, grab the `-arm64` package):

- **`GetCat-windows-<arch>.exe` (portable, recommended)**: a single file — keep it on a USB stick or anywhere else and double-click it; nothing is written to the registry.
- **`GetCat-windows-<arch>.msi` (installer)**: installs into `%LOCALAPPDATA%\Programs\GetCat`, needs no administrator rights, adds a Start menu entry, and uninstalls from Apps & features.

In-app updates work for both: an MSI install pulls the new MSI and upgrades silently, while the portable build replaces its own exe.

Neither is code-signed yet, so SmartScreen will stop it the first time. For the portable exe, click **More info** → **Run anyway**; the MSI is an installer so the warning is more prominent, but it clears the same way.

</details>

## Usage

1. Pick a method, type a URL, and press **⌘ Enter** (Ctrl Enter on Windows / Linux) to send.
2. Fill in parameters under the Params / Headers / Body tabs; any `{name}` in the URL shows up automatically in the path parameter table.
3. The response pane shows status / time / size, switches between **Pretty, Raw, Markdown, JSON Table, XML, Image, and Hex** views, searches with **⌘ F**, and saves to a file.
4. **⌘ S** saves the request to the sidebar — click it later to load it back. Pick a folder when saving; right-click a folder for its settings, to run it, or to export it.
5. **⌘ K** opens the command palette: jump to any command, saved request, folder, environment, or history entry.
6. The left rail switches between **Saved** collections, **Activity** (running tasks, schedules & 13-protocol history), **37 Templates**, **Git Source Control**, and **MCP Server (AI Agents)**. The right-hand rail holds **11-target code generation**, **cURL / Postman / Bruno / Insomnia / OpenAPI / HAR import**, variables, cookies, **Collection Runner & Load Testing**, **Scheduled Tasks**, **Mock & Capture**, and **Model Comparison**. The menu left of the URL picks the request kind: an HTTP method, **GraphQL**, **gRPC**, **SSE**, **WebSocket**, **Socket.IO**, **MQTT**, **MCP**, **S3**, **WebDAV**, **STUN / TURN**, **WebRTC**, or **Network Diagnostics (`DIAG`)**.

| Action | macOS | Windows / Linux |
|---|---|---|
| Send | ⌘ Enter | Ctrl Enter |
| New tab / close tab | ⌘ T / ⌘ W | Ctrl T / Ctrl W |
| Collapse sidebar | ⌘ B | Ctrl B |
| Save request | ⌘ S | Ctrl S |
| Search in response | ⌘ F | Ctrl F |
| Command palette | ⌘ K | Ctrl K |
| Settings | ⌘ , | Ctrl , |

Settings cover the interface language (system / English / Simplified Chinese / Traditional Chinese / Japanese / French / German / Spanish), color schemes & High Contrast, UI and editor fonts, customizable keyboard shortcuts, request timeout, redirects, TLS verification, custom Root CAs & DNS overrides, proxy, client certificates, cookies, history retention, desktop notifications, and whether to check for updates at startup.

### Command line

`getcat-cli` is bundled inside desktop packages (macOS `.app`, Linux `.tar.gz` / `.deb`, Windows `.msi`) and also published as standalone `getcat-cli-<os>-<arch>` archives on GitHub Releases. It reads the same data directory (or `--data-dir`) strictly read-only by default, so it is safe to run in CI or point at a Git-tracked workspace:

```bash
getcat-cli run "API/Users" --env Staging --data rows.csv --reporter junit --out report.xml
getcat-cli run "API/Users" --concurrency 32 --duration 30 --reporter html --out load.html
getcat-cli mcp                           # local read-only MCP server over stdio (--allow-write for authoring)
getcat-cli mock "API/Users" --port 4010  # local read-only HTTP mock server
```

It also includes `getcat-cli stun` and `getcat-cli webrtc` probes. `getcat-cli run` exits with 0 when everything passes, 1 when a request or assertion fails, and 2 for usage or data errors. Build from source with `cargo build --release -p getcat-cli`; `getcat-cli --help` lists every subcommand and option.

### Workspaces & Encryption

When creating a workspace, GetCat separates **Local Workspaces** (default, single-device, unencrypted by default with optional local-only encryption) from **Shared Workspaces** (collaborating via Git folders or OSS / S3 / WebDAV remote sync). Four per-workspace encryption modes are available:

- **Post-Quantum Team Encryption**: `ML-KEM-768 + X25519` + `ChaCha20-Poly1305` with `ML-DSA-65` admin-signed policy — per-member and CI key authorization/revocation for Git & OSS teams.
- **Shared Team Passphrase**: `PBKDF2-HMAC-SHA256` + `ChaCha20-Poly1305` — unlock shared secrets across teammates or devices with one passphrase, no public-key exchange needed.
- **Local-Only Secret Encryption**: shared files store placeholders only; real secret values stay encrypted locally in `secrets.enc` (protected by OS keychain or local keystore).
- **No Encryption (Plaintext)**: default for personal Local Workspaces; writes variable values as plain JSON with zero key setup.

Detailed guides: [Workspaces (Local vs Shared)](https://getcat.io/docs/workspaces) · [Encryption Modes Explained](https://getcat.io/docs/encryption) · [Git & Remote Sync](https://getcat.io/docs/sync)

### Data directory

Use **Settings → Data** to choose a data directory or restore the default. Changes take effect **after restarting GetCat**. An empty directory starts a fresh workspace; existing GetCat data in a selected directory is loaded on restart. The previous directory is neither moved nor deleted automatically.

The table lists the **system default directories**, which are always the source of “Migrate from system default directory”. Migration copies into a target without GetCat data, keeps the source, and never overwrites or merges existing data. Use it after selecting a different directory, before restarting.

A new **Windows portable exe** uses `GetCatData` beside the executable. Existing sibling data takes priority; if there is none but the system directory contains older data, GetCat continues using that directory. Restoring the default selects the sibling `GetCatData` for portable Windows, or the system directory below for installed Windows and other platforms.

The directory choice is stored separately: `getcat-storage.json` beside a portable Windows exe, or `storage-location.json` in the system default directory for other versions. The portable default uses a relative location so the whole folder can be moved; custom locations use absolute paths.

Migration copies a snapshot taken at its start; later edits stay in the current directory. An interrupted migration target is rejected on startup: keep its files and choose another directory.

| Platform | Directory |
|---|---|
| macOS | `~/Library/Application Support/GetCat/` |
| Linux | `$XDG_DATA_HOME/getcat/` (defaults to `~/.local/share/getcat/`) |
| Windows | `%APPDATA%\GetCat\data\` |

```
workspace.json          # tab order, sidebar, split direction, theme preference
settings.json           # application settings
collections.json        # folder tree and folder settings
variables.json          # global / folder / environment variables
history.json            # request history (history/<id>.body holds saved responses, if enabled)
cookies.json            # cookie jar, one per environment
oauth_tokens.json       # cached OAuth 2.0 tokens
schedules.json          # scheduled tasks (Once / Interval / Daily / Cron)
requests/<ulid>.json    # one file per saved request
drafts/<tab-id>.json    # one draft per tab
```

Writes are atomic (temp file → rename), so a crash never leaves a half-written file; a file that fails to parse is renamed to `.corrupt-<timestamp>` and skipped. Headers such as `Authorization` are stored in plain text (same as Postman's and Insomnia's local stores), with 0600 file permissions on Unix.

## Development

### Architecture

```
crates/
├─ getcat-core   # UI-free core: request model, multi-protocol sending (HTTP/1–3, gRPC, GraphQL, SSE, WS, Socket.IO, MQTT, MCP, S3, WebDAV, STUN/WebRTC, DIAG),
│                #   large-response tiering & spill-to-disk, variables, QuickJS scripts, import/export, collection runner & load testing, local mock & MCP server, Git & JSON file storage
├─ getcat-app    # GPUI interface: Workspace / RequestTab state, drawers and dialogs, i18n, in-app updates
├─ getcat-cli    # CLI runner, load tester, local MCP server, mock server & network probes (binary getcat-cli), read-only by default
└─ gpui-tokio    # tokio ⇄ gpui bridge (ported from Zed)
```

- The UI is built on Zed's [gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui) plus [GPUI Kit](https://github.com/longbridge/gpui-kit) (the gpui-component library). The app depends on the single crates.io `gpui-kit` (`1.1`) crate, which pins the matching `gpui` (`0.3`) release.
- Networking runs on the tokio runtime and results come back to the GPUI main thread over a channel; background work (pretty-printing, indexing) is wrapped in `catch_unwind`, so a panic only surfaces as a "background processing error".
- There is no database: `getcat-core/src/store` handles reads and writes, with writes on a dedicated thread coalesced over 500 ms.

### Building and debugging

- Rust ≥ 1.100 (edition 2024). macOS needs no extra toolchain; Linux needs Vulkan plus the Wayland / X11 / fontconfig headers (the full list is in `.github/workflows/ci.yml`); Windows needs the MSVC toolchain, and Direct3D 11 ships with the Windows SDK.
- App logo: `crates/getcat-app/assets/logo/getcat-art.svg` (full) and `getcat-art-mini.svg` (simplified, for ≤ 32 px) are the originals, and `scripts/gen-logo.py` composes them into outputs in a light and a dark color scheme — the embedded `getcat.png` and `getcat-mini.png` (light, each with a `-dark` counterpart; the app switches with its theme), the macOS icon source `resources/macos/getcat-1024.png`, and the Windows exe icon `resources/windows/getcat.ico`. After changing the logo, rerun the script by hand and commit the output (CI does not generate it; requires `pip install pillow numpy`, and `tools/svg-raster` rasterizes the SVGs).
- The Windows exe icon and version info are embedded by `crates/getcat-app/build.rs`, and only when compiling natively on Windows (an exe cross-compiled from macOS has no icon). The installer is defined in `crates/getcat-app/resources/windows/GetCat.wxs` and needs WiX v6: `dotnet tool install --global wix --version 6.*`.

```bash
cargo run -p getcat-app                         # run
cargo test --workspace                          # unit + wiremock + gpui TestAppContext tests
RUST_LOG=debug cargo run -p getcat-app          # change the log level
cargo run -p getcat-app --features inspector    # element inspector: ⌘⌥I / Ctrl+Shift+I to see ids and roles
GETCAT_UPDATE_CHECK=1 cargo run -p getcat-app   # make dev builds check for updates at startup too (check only, no install)
```

Local test endpoints: `tools/testserver/server.py` is a dependency-free (Python standard library only) server that deliberately misbehaves — slow responses, huge bodies (1 / 5 / 10 / 20 / 50 MB), chunked dripping, LLM SSE streams (both OpenAI and Anthropic event formats, usage included), a minimal MCP endpoint, arbitrary status codes, mid-transfer disconnects, and floods of oversized response headers. Use it to exercise large-response tiering, streaming progress, and cancellation by hand. Its home page lists every endpoint with its parameters, and each example copies a full URL straight into GetCat.

```bash
python3 tools/testserver/server.py                             # 127.0.0.1:8765, home page = endpoint list
python3 tools/testserver/server.py --port 9000 --host 0.0.0.0  # different port / reachable from other devices
```

Before committing: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`. CI runs on demand (`gh workflow run ci.yml`), builds and tests on all three platforms, and uses cargo-deny to block copyleft dependencies.

## License

[Apache-2.0](LICENSE). The third-party dependency list is in [THIRD-PARTY.md](THIRD-PARTY.md).
