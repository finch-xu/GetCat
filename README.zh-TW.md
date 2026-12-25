<div align="right">
<a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <b>繁體中文</b> · <a href="README.ja.md">日本語</a> · <a href="README.fr.md">Français</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a>
</div>

<div align="center">

<img src="crates/getcat-app/assets/logo/getcat.png" width="128" alt="GetCat">

# GetCat

**以 Rust + [GPUI](https://gpui.rs) 打造的原生跨平台 HTTP API 除錯工具**

No Postman, Just GetCat!

GPU 繪製 · 低資源占用 · 免帳號 · 資料全在本機 · No Electron, No Tauri, No WebView

[![License](https://img.shields.io/badge/License-Apache%202.0-007EC6?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.100%2B-CE422B?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![GPUI](https://img.shields.io/badge/UI-GPUI-8B5CF6?style=flat-square)](https://gpui.rs)
[![macOS](https://img.shields.io/badge/macOS-000000?style=flat-square&logo=apple&logoColor=white)](https://github.com/finch-xu/GetCat/releases)
[![Linux](https://img.shields.io/badge/Linux-FCC624?style=flat-square&logo=linux&logoColor=black)](https://github.com/finch-xu/GetCat/releases)
[![Windows](https://img.shields.io/badge/Windows-0078D6?style=flat-square&logo=windows&logoColor=white)](https://github.com/finch-xu/GetCat/releases)

[使用文件](https://getcat.io/zh-TW/docs) · [官方網站](https://getcat.io/zh-TW/) · [效能實測](https://getcat.io/zh-TW/benchmark) · [![Ask DeepWiki](https://img.shields.io/badge/DeepWiki-Ask%20AI-0EA5E9?style=flat-square)](https://deepwiki.com/finch-xu/GetCat)

<img src="assets/screenshot.webp" width="900" alt="GetCat 主畫面：左側建構請求，右側檢視回應">

</div>

## 特色

- **原生高效能，極低記憶體與 CPU 占用**：純 Rust + GPUI GPU 原生繪製（無 Electron / Tauri / WebView），冷啟動僅約 `0.76 s`，閒置 `0%` CPU、穩態記憶體約 `73 MB`；串流零拷貝與三段按需渲染讓 50 MB 大 JSON 峰值記憶體比主流 Electron 用戶端低 **17.9×**，上百 MB 回應與長串流輸出依然順暢不卡頓。
- **全棧 13 協定一處搞定**：不只 HTTP REST —— 原生內建 **HTTP/1.1 · HTTP/2 · HTTP/3 (QUIC)**、**gRPC**（`.proto` 與 Server Reflection，Unary 及雙向串流）、**GraphQL**（Schema 內省補全與即時訂閱）、**SSE**、**WebSocket**、**Socket.IO**、**MQTT**（3.1.1 / 5.0）、**MCP**（Streamable HTTP / SSE / 本機 Stdio 三欄主控台）、**S3**（AWS S3 / Cloudflare R2 / 阿里雲 OSS / 騰訊雲 COS / MinIO 檔案瀏覽、SigV4 拆解與預簽章 URL）、**WebDAV**（`PROPFIND` / `207 Multi-Status` 瀏覽與 HTTP Wire Trace）、**STUN / TURN**、無頭 **WebRTC** 與一站式**網路診斷（`DIAG`）**（DNS / 免提權路由追蹤 / TLS 與憑證鏈健檢）。
- **指定 HTTP/3、自訂 TLS/DNS 與現代驗證**：支援按請求顯式鎖定 **HTTP/3 (QUIC)**、`HTTP/2` 或 `HTTP/1.1`，設定單請求逾時、重新導向策略與 Unix 網域通訊端，指定 **TLS 1.2 / 1.3**、切換連線重用與**後量子混合金鑰交換（`X25519MLKEM768`）**，加入自訂**根 CA（PEM）**與 **DNS 解析覆寫**（代理、自訂 CA 與 mTLS 跨 WebSocket、GraphQL、gRPC 與 MQTT 全協定對齊），即時呈現 DNS / TCP / TLS / 等待 / 下載耗時瀑布圖，並內建 **JWT Bearer**、**OAuth 2.0**（PKCE / 用戶端憑證 / 密碼 / 裝置碼）、AWS SigV4、Digest 與 API Key 驗證。
- **專為 AI Agent（內建本機 MCP 服務）、LLM 串流除錯與模型比較打造**：透過隨附的 **`getcat-cli mcp` 本機 MCP 服務**將工作區經由 Stdio 暴露給 **Claude Code、Cursor、Windsurf、VS Code 與 Codex**（預設嚴格唯讀並自動遮蔽機密 + `Prod Guard` 攔截，可選 `--allow-write` 開啟安全編輯）；SSE / NDJSON 回應邊收邊渲染 Markdown，自動解析 **OpenAI、Anthropic、Google Gemini（`generateContent` 與 Interactions API）、DeepSeek / Qwen 與 Ollama** 事件串流並統計 **TTFT、思考/推論 Token、首個回答延遲與生成速率（`tok/s`）**；支援 2–4 個模型並排比較吞吐量與成本，並一鍵互轉 MCP 用戶端設定。
- **純本機 JSON、視覺化 Git 版本管理與零雲端同步**：免帳號、零遙測、絕不強制上雲；所有資料皆為可讀的本機 JSON 檔案，內建**視覺化 Git 版本管理**（頂部列分支 / 同步膠囊、機密遮蔽語意差異比對、貝茲曲線提交樹、分支管理與 Rebase / Merge 衝突解決、自動維護 `CATALOG.md`），支援 **S3 / OSS / WebDAV** 自架同步、四段工作區加密（含後量子團隊加密 `ML-KEM-768`）及隨附命令列工具 `getcat-cli`。
- **腳本編排、並發壓力測試、本機 Mock / 擷取與開放生態**：沙箱化 JS 前後置腳本（內建 Postman `pm.*` 相容層）與視覺化 JSON Schema / XPath / Regex 斷言；`{{變數}}` 即時補全與懸浮預覽、環境多層繼承、`$faker` 管線、宣告式 `$response` 鏈結參照及可選 1Password `{{$op.*}}`；**排程任務（`Cron`）**、基於 Tokio 的並發**壓力測試**與自包含 HTML 報告，以及本機 **Mock 伺服器與 HTTP / HTTPS 擷取代理**；支援匯入 **cURL、Postman、Bruno、Insomnia、OpenAPI 與 HAR**，匯出 **OpenAPI 3.1** 或離線 **HTML5 / Markdown API 文件**，並提供 **11 種目標語言程式碼產生**。
- **三平台一致體驗與 7 種介面語言**：**macOS、Linux、Windows**（含單檔免安裝版）原生跨平台體驗一致，提供富媒體回應檢視器（GPU 圖片預覽、二進位 **Hex**、**XML** 與虛擬化 **JSON 表格**）、10 套配色主題（含 WCAG AAA 高對比度）、自訂快速鍵，並內建 7 種完整介面語言：**English** · **简体中文** · **繁體中文** · **日本語** · **Français** · **Deutsch** · **Español**。

## 效能實測

於相同環境（Apple M5 / 24 GB / macOS、100% 本地壓測服務）下，對比 GetCat（原生 Rust + GPUI）與 **「某產品」**（基於 Electron 技術打造的主流桌面 API 用戶端），彙整完整程序樹實體記憶體（`phys_footprint`）與 CPU：

- **50 MB 大 JSON 峰值記憶體低 17.9×**（`199 MB` vs. `3,549 MB`，CPU 峰值 `34.6%` vs. `495.5%`），關閉頁籤 20s 後恢復記憶體低 **8.9×**（`96 MB` vs. `851 MB`）。
- **應用程式體積小 8.9×**（`53.6 MB` vs. `478.4 MB`），**冷啟動完成快 5.2×**（`0.76 s` vs. `4.01 s`），**20 個請求開啟並全部關閉後穩態記憶體低 5.1×**（`106 MB` / `0.00%` CPU vs. `545 MB`）。

<p align="center">
  <a href="https://getcat.io/zh-TW/benchmark">
    <img src="assets/benchmark-overview-zh.webp" width="900" alt="GetCat 與某產品效能對比概覽">
  </a>
</p>

<p align="center">
  <a href="https://getcat.io/zh-TW/benchmark">
    <img src="assets/benchmark-stress-zh.webp" width="900" alt="GetCat 與某產品 50 MB 與 SSE 串流動態曲線">
  </a>
</p>

👉 **[前往官網檢視完整 macOS / Windows 11 雙平台與 v1.5 → v1.6 互動式效能評測報告 →](https://getcat.io/zh-TW/benchmark)**

## 安裝

從 [GitHub Releases](https://github.com/finch-xu/GetCat/releases) 下載對應平台的安裝檔

<table>
  <thead>
    <tr><th>平台</th><th>檔案</th><th>下載</th><th>說明</th></tr>
  </thead>
  <tbody>
    <tr><td>macOS（Apple Silicon）</td><td><code>GetCat-macos-arm64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-arm64.dmg">全球下載</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-arm64.dmg">中國下載</a></td><td rowspan="2">已簽署並經過公證，拖進「應用程式」即可</td></tr>
    <tr><td>macOS（Intel）</td><td><code>GetCat-macos-x64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-x64.dmg">全球下載</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-x64.dmg">中國下載</a></td></tr>
    <tr><td>Linux（x64）</td><td><code>GetCat-linux-x64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-x64.tar.gz">全球下載</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-x64.tar.gz">中國下載</a></td><td rowspan="2">解壓縮後得到 <code>getcat</code>，系統需求見下方</td></tr>
    <tr><td>Linux（arm64）</td><td><code>GetCat-linux-arm64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-arm64.tar.gz">全球下載</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-arm64.tar.gz">中國下載</a></td></tr>
    <tr><td>Windows（免安裝版，x64） <strong>推薦</strong></td><td><code>GetCat-windows-x64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.exe">全球下載</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.exe">中國下載</a></td><td rowspan="2">單一檔案，放在哪裡都能執行，系統需求見下方</td></tr>
    <tr><td>Windows（免安裝版，arm64） <strong>推薦</strong></td><td><code>GetCat-windows-arm64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.exe">全球下載</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.exe">中國下載</a></td></tr>
    <tr><td>Windows（安裝版，x64）</td><td><code>GetCat-windows-x64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.msi">全球下載</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.msi">中國下載</a></td><td rowspan="2">安裝到目前使用者的目錄，不需要系統管理員權限；可從開始功能表啟動</td></tr>
    <tr><td>Windows（安裝版，arm64）</td><td><code>GetCat-windows-arm64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.msi">全球下載</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.msi">中國下載</a></td></tr>
  </tbody>
</table>

<details>
<summary>相容的 Linux 系統版本</summary>

支援 2022 年以後的主流桌面發行版：**Ubuntu 22.04+**、**Debian 12+**、**Fedora 36+**、**Linux Mint 21+**、**openSUSE Leap 15.6+**，以及 Arch、openSUSE Tumbleweed 等滾動發行版。這些系統的圖形驅動程式開箱即用，不需要額外安裝。

更舊的發行版無法執行：Ubuntu 20.04、Debian 11，以及 RHEL / Rocky / AlmaLinux 9 —— 最低需求是 glibc 2.35，它們都低於這個版本。

解壓縮後直接執行 `./getcat` 即可。想讓它出現在應用程式列表（Ubuntu 的「顯示應用程式」）與 Dock 裡，請開啟 **設定 → 一般 → 加入應用程式選單**：GetCat 會把啟動項目與圖示寫到 `~/.local/share` 下，之後按 Super 鍵搜尋 GetCat 就能啟動，按右鍵還能「加入喜好」釘選在 Dock 上；關閉開關即刪除。在 Wayland 下，視窗與 Dock 的圖示也來自這份啟動項目，所以沒開啟開關時工作列裡顯示的是通用圖示。

啟動項目指向目前的執行檔，建議先把 `getcat` 放到固定位置再開啟開關，例如：

```bash
tar -xzf GetCat-linux-x64.tar.gz
install -Dm755 getcat ~/.local/bin/getcat
~/.local/bin/getcat
```

移動過檔案的話，把開關關閉再開啟一次，路徑就會更新。

</details>

<details>
<summary>Linux 版啟動後黑畫面，或出現 Vulkan / 找不到 GPU 的錯誤</summary>

介面由 GPU 透過 Vulkan 繪製。桌面發行版通常內建驅動程式，請先自我檢查：

```bash
vulkaninfo --summary
```

沒有輸出、或提示找不到裝置時，請依顯示卡安裝驅動程式：

| 環境 | 指令 |
|---|---|
| Ubuntu / Debian + Intel、AMD 顯示卡 | `sudo apt install mesa-vulkan-drivers` |
| Fedora + Intel、AMD 顯示卡 | `sudo dnf install mesa-vulkan-drivers` |
| Arch + Intel、AMD 顯示卡 | `sudo pacman -S vulkan-intel` 或 `vulkan-radeon` |
| NVIDIA 顯示卡 | 安裝原廠專有驅動程式（如 `nvidia-driver-550`）；開源的 nouveau 不提供 Vulkan |
| 虛擬機器 / 無獨立顯示卡 | 安裝 `mesa-vulkan-drivers`，會退回 lavapipe 軟體繪製，能用但較慢 |

</details>

<details>
<summary>相容的 Windows 系統版本</summary>

需要 **Windows 10 1803（2018 年 4 月更新）以上**，或 Windows 11。介面透過 Direct3D 11 繪製，2010 年前後的顯示卡就足夠（feature level 10.1 起），不需要 DirectX 12。

兩個版本都能用，推薦免安裝版（ARM 裝置，如 Snapdragon 筆電，請選 `-arm64` 結尾的檔案）：

- **`GetCat-windows-<arch>.exe`（免安裝版，推薦）**：單一檔案，放在隨身碟或任意目錄直接按兩下執行，不寫入登錄檔。
- **`GetCat-windows-<arch>.msi`（安裝版）**：安裝到 `%LOCALAPPDATA%\Programs\GetCat`，不需要系統管理員權限，開始功能表裡會出現 GetCat，也能從「應用程式與功能」解除安裝。

兩者都支援應用程式內的自動更新：裝了 MSI 的會下載新的 MSI 靜默升級，免安裝版則直接替換 exe。

兩者目前都還沒有程式碼簽章，第一次執行時 SmartScreen 會攔下：免安裝版 exe 請按「其他資訊」→「仍要執行」；MSI 是安裝檔，攔截得更明顯，同樣從「其他資訊」進去放行。

</details>

## 使用方式

1. 選擇方法、輸入 URL，按 **⌘ Enter**（Windows / Linux 為 Ctrl Enter）傳送。
2. 在 Params / Headers / Body 頁籤填寫參數；URL 裡的 `{name}` 會自動出現在 Path 參數表中。
3. 在回應區檢視狀態 / 耗時 / 大小，支援 **Pretty、Raw、Markdown、JSON 表格、XML、圖片與 Hex** 檢視切換，按 **⌘ F** 在回應內搜尋，或儲存到檔案。
4. 按 **⌘ S** 把請求儲存到側欄，之後點開即可使用。儲存時選擇資料夾；在資料夾上按右鍵可開啟資料夾設定、執行或匯出。
5. **⌘ K** 開啟命令面板：快速跳到任何命令、已儲存的請求、資料夾、環境或歷史紀錄。
6. 左側欄可在**已儲存**集合、**活動**（執行中任務、排程與 13 協定歷史）、**37 個範本**、**Git 版本管理**與 **MCP 服務（AI Agent 接入）**間切換；右側工具列整合 **11 種程式碼產生**、**cURL / Postman / Bruno / Insomnia / OpenAPI / HAR 匯入**、變數、Cookies、**集合執行與壓力測試**、**排程任務**、**Mock 與擷取代理**及**模型比較**；URL 左側選單用來選擇請求類型：HTTP 方法、**GraphQL**、**gRPC**、**SSE**、**WebSocket**、**Socket.IO**、**MQTT**、**MCP**、**S3**、**WebDAV**、**STUN / TURN**、**WebRTC** 或**網路診斷（`DIAG`）**。

| 操作 | macOS | Windows / Linux |
|---|---|---|
| 傳送 | ⌘ Enter | Ctrl Enter |
| 新 Tab / 關閉 Tab | ⌘ T / ⌘ W | Ctrl T / Ctrl W |
| 收合側欄 | ⌘ B | Ctrl B |
| 儲存請求 | ⌘ S | Ctrl S |
| 在回應內搜尋 | ⌘ F | Ctrl F |
| 命令面板 | ⌘ K | Ctrl K |
| 設定 | ⌘ , | Ctrl , |

設定裡可以調整介面語言（跟隨系統 / English / 简体中文 / 繁體中文 / 日本語 / Français / Deutsch / Español）、配色方案與高對比度、介面與編輯器字型、自訂快速鍵、請求逾時、重新導向、TLS 驗證、自訂根 CA 與 DNS 覆寫、代理、用戶端憑證、Cookie、歷史保留、桌面通知，以及是否在啟動時檢查更新。

### 命令列

`getcat-cli` 現已隨桌面端安裝包內建（macOS `.app`、Linux `.tar.gz` / `.deb`、Windows `.msi`），亦於 GitHub Releases 提供獨立的 `getcat-cli-<os>-<arch>` 壓縮檔。預設讀取同一個資料目錄（或 `--data-dir`）且嚴格唯讀，可以放心用於 CI 或指向以 Git 管理的工作區：

```bash
getcat-cli run "API/Users" --env Staging --data rows.csv --reporter junit --out report.xml
getcat-cli run "API/Users" --concurrency 32 --duration 30 --reporter html --out load.html
getcat-cli mcp                           # 啟動本機唯讀 Stdio MCP 服務（加 --allow-write 開啟編輯）
getcat-cli mock "API/Users" --port 4010  # 啟動本機唯讀 HTTP Mock 伺服器
```

亦內建 `getcat-cli stun` 與 `getcat-cli webrtc` 探測子命令。`getcat-cli run` 全部通過時結束代碼為 0，有請求或斷言失敗為 1，參數或資料錯誤為 2。亦可以 `cargo build --release -p getcat-cli` 從原始碼建置；`getcat-cli --help` 列出所有子命令與選項。

### 工作區與加密方式

建立工作區時，GetCat 區分**本機工作區**（預設，單機個人使用，預設不加密，可選本機加密）與**共享工作區**（透過 Git 目錄或 OSS / S3 / WebDAV 遠端儲存同步）。支援四種工作區加密方式：

- **後量子團隊加密**：採用 `ML-KEM-768 + X25519` + `ChaCha20-Poly1305` 與 `ML-DSA-65` 管理員防竄改簽章，適合 Git / OSS 團隊依成員與 CI 精準授權及移除權限。
- **團隊共享口令**：採用 `PBKDF2-HMAC-SHA256` + `ChaCha20-Poly1305`，全員憑統一工作區口令即可解鎖團隊金鑰，無需交換公鑰。
- **僅本機金鑰加密**：共享檔案僅存佔位符，真實金鑰值各自加密保存在本機 `secrets.enc`（由系統鑰匙圈或本機金鑰庫保護）。
- **不加密（明文）**：本機工作區預設選項，變數直接以明文 JSON 儲存，開箱即用零設定。

詳細說明：[工作區指南（本機 vs 共享）](https://getcat.io/zh-TW/docs/workspaces) · [加密方式詳解與選型](https://getcat.io/zh-TW/docs/encryption) · [Git 與遠端同步指南](https://getcat.io/zh-TW/docs/sync)

### 資料目錄

在 **設定 → 資料** 中可選擇資料目錄或還原預設目錄，**重新啟動後生效**。空目錄會建立全新的工作區；選擇已有 GetCat 資料的目錄會在重新啟動後讀取。原目錄資料不會自動搬移或刪除。

下表為**系統預設目錄**，也是「從系統預設目錄遷移資料」的固定來源。遷移只複製到沒有 GetCat 資料的目標目錄，不覆寫、不合併，來源保留；請先選擇其他目錄，在重新啟動前操作。

**Windows 免安裝 exe** 首次使用預設在 exe 同層建立 `GetCatData`。既有同層資料優先；若沒有同層資料，但系統目錄有舊資料，則繼續使用舊目錄。還原預設目錄會切回同層 `GetCatData`；安裝版及其他平台還原至下表目錄。

目錄選擇獨立儲存：免安裝 Windows 使用 exe 同層的 `getcat-storage.json`，其他版本使用系統目錄中的 `storage-location.json`。便攜預設位置以相對路徑記錄，整個資料夾移動後仍可使用；自訂位置使用絕對路徑。

遷移複製的是開始時的資料；之後的修改仍寫入目前目錄。遷移中斷留下的目標目錄會被拒絕載入，請保留檔案並選擇其他目錄。

| 平台 | 目錄 |
|---|---|
| macOS | `~/Library/Application Support/GetCat/` |
| Linux | `$XDG_DATA_HOME/getcat/`（預設為 `~/.local/share/getcat/`） |
| Windows | `%APPDATA%\GetCat\data\` |

```
workspace.json          # Tab 順序、側欄、分欄方向、主題偏好
settings.json           # 應用程式設定
collections.json        # 資料夾樹與資料夾設定
variables.json          # 全域 / 資料夾 / 環境變數
history.json            # 請求歷史（開啟「儲存回應」時本文存於 history/<id>.body）
cookies.json            # Cookie 罐，每個環境一個
oauth_tokens.json       # OAuth 2.0 權杖快取
schedules.json          # 排程任務（單次 / 間隔 / 每日 / Cron）
requests/<ulid>.json    # 每個已儲存的請求一個檔案
drafts/<tab-id>.json    # 每個 Tab 一份草稿
```

寫入是不可分割的（暫存檔 → 取代），當機也不會留下寫到一半的檔案；解析失敗的檔案會被改名為 `.corrupt-<時間>` 並略過。Header 裡的 `Authorization` 等以明文儲存（與 Postman / Insomnia 的本機資料庫一致），在 Unix 上檔案權限為 0600。

## 二次開發

### 架構

```
crates/
├─ getcat-core   # 不含 UI 的核心：請求模型、多協定傳送（HTTP/1–3、gRPC、GraphQL、SSE、WS、Socket.IO、MQTT、MCP、S3、WebDAV、STUN/WebRTC、DIAG）、
│                #   大型回應分級與寫入磁碟、變數與 QuickJS 腳本、匯入匯出、集合執行與壓測、本機 Mock 與 MCP 服務、Git 與 JSON 檔案儲存
├─ getcat-app    # GPUI 介面：Workspace / RequestTab 狀態、各抽屜與對話框、多語系、應用程式內更新
├─ getcat-cli    # 命令列集合執行器、壓測、本機 MCP / Mock 服務與網路探測（執行檔 getcat-cli），預設唯讀
└─ gpui-tokio    # tokio ⇄ gpui 橋接（移植自 Zed）
```

- UI 框架是 Zed 的 [gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui) + [GPUI Kit](https://github.com/longbridge/gpui-kit)（gpui-component 元件庫），應用程式只依賴 crates.io 上的 `gpui-kit`（`1.1`）一個套件，由它鎖定配套的 `gpui`（`0.3`）版本。
- 網路在 tokio 執行環境中執行，結果透過 channel 回到 GPUI 主執行緒；背景處理（排版 / 建立索引）以 `catch_unwind` 包住，panic 只會顯示為「背景處理異常」。
- 持久化不使用資料庫：`getcat-core/src/store` 負責讀寫，寫入走獨立執行緒並以 500 ms 合併。

### 建置與除錯

- Rust ≥ 1.100（edition 2024）。macOS 不需要額外的工具鏈；Linux 需要 Vulkan 與 Wayland / X11 / fontconfig 標頭檔（清單見 `.github/workflows/ci.yml`）；Windows 需要 MSVC 工具鏈，Direct3D 11 已包含在 Windows SDK 中。
- 應用程式 logo：`crates/getcat-app/assets/logo/getcat-art.svg`（完整版）與 `getcat-art-mini.svg`（≤ 32 px 用的簡化版）是原圖，`scripts/gen-logo.py` 會把它們合成為淺 / 深兩套配色的產物 —— app 內嵌的 `getcat.png` 與 `getcat-mini.png`（淺色，另有 `-dark` 深色版，app 依主題切換）、macOS 圖示來源 `resources/macos/getcat-1024.png`、Windows exe 圖示 `resources/windows/getcat.ico`；修改 logo 後請手動重新執行指令碼並提交產物（CI 不會產生，需要 `pip install pillow numpy`，SVG 點陣化由 `tools/svg-raster` 完成）。
- Windows 的 exe 圖示與版本資訊由 `crates/getcat-app/build.rs` 嵌入，只在 Windows 上原生編譯時生效（從 macOS 交叉編譯出的 exe 沒有圖示）。安裝檔定義在 `crates/getcat-app/resources/windows/GetCat.wxs`，需要 WiX v6：`dotnet tool install --global wix --version 6.*`。

```bash
cargo run -p getcat-app                         # 執行
cargo test --workspace                          # 單元 + wiremock + gpui TestAppContext 測試
RUST_LOG=debug cargo run -p getcat-app          # 調整日誌層級
cargo run -p getcat-app --features inspector    # 元素檢查器：⌘⌥I / Ctrl+Shift+I 檢視 id / role
GETCAT_UPDATE_CHECK=1 cargo run -p getcat-app   # 開發版本也在啟動時檢查更新（只檢查不安裝）
```

本機測試介面：`tools/testserver/server.py` 是一個零依賴（只用 Python 標準函式庫）的小型 server，專門提供難搞的介面 —— 慢回應、超大回應主體（1 / 5 / 10 / 20 / 50 MB）、chunked 涓流、大型語言模型 SSE 串流（OpenAI / Anthropic 兩種事件格式，含 usage）、最小 MCP 端點、任意狀態碼、中途斷線、大量超長回應標頭，用來手動驗證大型回應分級、串流進度與取消。啟動後開啟首頁就是附參數說明的介面清單，每個範例都能一鍵複製完整 URL 貼到 GetCat。

```bash
python3 tools/testserver/server.py                             # 127.0.0.1:8765，首頁即介面清單
python3 tools/testserver/server.py --port 9000 --host 0.0.0.0  # 換連接埠 / 讓同網段的裝置也能存取
```

提交前：`cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。CI 依需要手動觸發（`gh workflow run ci.yml`），在三個平台上執行建置與測試，並用 cargo-deny 攔截 copyleft 依賴。

## 授權條款

[Apache-2.0](LICENSE)。第三方依賴清單見 [THIRD-PARTY.md](THIRD-PARTY.md)。
