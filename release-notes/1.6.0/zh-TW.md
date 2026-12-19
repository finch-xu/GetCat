## GetCat 1.6.0

### ✨ 亮點與新增功能
- **多協定原生除錯擴充（gRPC、GraphQL 訂閱、Socket.IO、MQTT）**：
  - **gRPC**：純 Rust 用戶端（基於 `protox`、`prost-reflect`、`h2` 與 `tokio-rustls` / `aws-lc-rs`），支援載入本機 `.proto` 檔案或透過 v1 / v1alpha Server Reflection 自動探索服務與方法，涵蓋 Unary 與伺服器端 / 用戶端 / 雙向串流呼叫、中繼資料標頭、TLS、gzip 壓縮及 `grpcurl` 程式碼產生。
  - **GraphQL 強化**：請求類型選單新增專屬 GraphQL 預設，支援 `operationName` 擷取與序列化，以及基於 `graphql-transport-ws` / `graphql-ws` 的 WebSocket 即時訂閱（Subscriptions）。
  - **Socket.IO**：內建 Engine.IO v3 / v4 與 Socket.IO 用戶端，支援「輪詢升級 WebSocket」與「僅 WebSocket」傳輸模式、自訂路徑 / 命名空間 / 驗證 JSON、事件監聽、含確認回呼（Ack）的事件發送及可重複使用的訊息範本。
  - **MQTT**：支援 MQTT 3.1.1 與 5.0 協定（基於 `rumqttc` 共用 `rustls` / `aws-lc-rs`），支援多主題訂閱（QoS 0 / 1 / 2）、訊息發佈（含 Retain）、訊息範本與 TLS 連線。
- **STUN / TURN 診斷與無頭 WebRTC 工作階段測試（含 CLI 子命令）**：
  - **STUN / TURN**：純 Rust 實作的 STUN / TURN 與 ICE 診斷引擎，支援 UDP / TCP / TLS 傳輸、靜態憑證與 REST HMAC-SHA1 動態憑證、RFC 5780 NAT 對應行為偵測、Allocate / CreatePermission / ChannelBind / 中繼迴圈 / Refresh 驗證、TLS 葉憑證檢查、ICE 候選位址收集及 Markdown / CLI 報告匯出。
  - **WebRTC**：基於 `str0m` 與 `aws-lc-rs` 的無頭 Sans-IO WebRTC 測試引擎，支援 WHIP / WHEP HTTP SDP 信令、手動 SDP Offerer / Answerer 交換、Trickle ICE、SCTP DataChannel 訊息收發、可選合成 Opus / VP8 RTP 媒體串流與即時 RTP / RTCP 統計。
  - 命令列工具 `getcat-cli` 新增 `stun` 與 `webrtc` 子命令，方便於 CI 與腳本中自動化探測 STUN / TURN 並驗證 WebRTC 連線能力。
- **MCP 全傳輸方式支援與設定匯入 / 匯出**：
  - 將 MCP 傳輸方式與協定版本解耦，完整支援 **Streamable HTTP**（預設**自動**協商：優先嘗試 2025-06-18 工作階段交握，遇到協定或方法遭拒時自動退回至 2026-07-28 無狀態模式，支援增量 SSE 解析與 `DELETE` 工作階段清理）、**SSE (舊版)**（2024-11-05 雙通道 GET 事件串流與端點探索）以及本機 **Stdio** 子程序傳輸（支援 `{{變數}}` 展開、自訂工作目錄與環境變數、獨立 `Stderr` 記錄分頁與優雅關閉）。
  - 程式碼產生面板支援依 MCP 設定匯出 **MCP JSON**（適用 Claude Desktop / Cursor / VS Code 的 `mcpServers` 格式）、**Claude Code CLI**（`claude mcp add`）與對應傳輸方式的 cURL 指令；MCP 設定頁支援直接貼上匯入 `mcp.json` 片段。
- **工作區全域請求標頭（#16）**：
  - 支援在工作區層級設定自訂全域請求標頭（持久化於 `workspace.meta.json`），依「全域請求標頭 < 資料夾標頭 < 有效驗證 < 請求自身標頭」優先順序自動合併，完整支援 `{{變數}}` 展開與 Leak Guard 機密外洩掃描，並同步套用於 HTTP、GraphQL 內省、WebSocket、MCP、程式碼產生、模型對比、集合執行器與 `getcat-cli`。
  - 新增「工作區全域請求標頭」抽屜（連動系統預設標頭開關，可從請求 Headers 頁、工作區概覽與命令面板開啟），單一請求可在 Headers 頁逐條勾選啟用 / 停用並清楚呈現覆蓋狀態。
- **自訂快捷鍵、多套主題配色與內建跨平台字型**：
  - **快捷鍵設定頁**：在「設定 → 快捷鍵」中支援即時按鍵錄製、修飾鍵與系統保留鍵校驗、衝突偵測與一鍵取代、單筆 / 全部重設與明確取消繫結；儲存後即時重建執行期按鍵對映，並同步更新按鈕提示與 macOS 原生選單列。
  - **多套傳統色主題配色與高對比度模式**：預設配色調整為克制素雅的**松煙墨韻**，在「設定 → 一般 → 外觀」新增 9 套傳統色方案（松煙墨韻、湖水藍、蒼藍玉青、遠山藍灰、靛青、焙茶檀韻、赭陶磚紅、煙紅梅韻、秋香古銅）與獨立的 WCAG AAA **高對比度**無障礙主題（自動切換高對比度 HTTP 方法、協定徽章與狀態色）；回應時間軸各階段配色亦隨目前主題配色動態適配。
  - **內建字型與介面字級設定**：內建 SIL OFL-1.1 靜態字重字型 **Inter v4.1**（預設介面字型）與 **JetBrains Mono NL v2.304**（預設等寬編輯器字型），確保 macOS / Linux / Windows 三端排版與字重一致；「設定 → 一般」新增可搜尋的**介面字型**選擇器（支援內建預設 / 系統預設 / 本機字型）與**介面字級**調整（13–20 px，預設 16 px），文字、虛擬清單與分頁列高度按比例自適應。
- **macOS 原生多語種選單列**：新增支援全部 7 種介面語言的 macOS 原生選單列（GetCat、檔案、編輯、檢視、視窗、說明），切換語言時即時重建；`⌘W` 維持關閉目前請求分頁，`⌘⇧W` 關閉視窗，`⌘Q` 支援於關閉最後一個視窗後正常結束應用程式（感謝 PR #17）。

### 🔄 變更
- **請求類型選單重構為橫向 Bento 網格**：將原先雙欄縱向彈出選單改版為響應式 5 列橫向 Bento 網格（頂部 1×7 HTTP 方法列，下方分組呈現 API / RPC 與 AI、即時連線、網路診斷與 Get a Cat），統一卡片樣式與二維方向鍵導覽，在深淺色主題與各種視窗寬度下更緊湊清晰。
- **升級至 `gpui-kit` 1.0.0 與安全性相依套件更新**：升級 `gpui-kit` 至 1.0.0（切換至官方 `gpui` 0.3.0 後端），將已停止維護的 `chrono`（`RUSTSEC-2026-0543`）替換為 `jiff`，更新 `serde_json`（修復 `RUSTSEC-2026-0649/0650/0659`）、`h3` / `h3-quinn`、`rustls`、`aws-lc-rs` 等核心相依套件，並移除 Socket.IO 輪詢用戶端中多餘的 `danger_accept_invalid_certs` 呼叫。

### 🔧 修復
- 修復 macOS 選單列項目（如「關於」「檢查更新」）於主視窗活躍時觸發可能引發視窗重入更新錯誤的問題，並支援設定對話方塊已開啟時直接切換目標頁面。
- 強化跨平台協定邊界處理：修復 MCP 自動模式在伺服器以 HTTP 200 回傳 JSON-RPC 錯誤（如 `-32601`）時未退回至無狀態模式的問題；修復 Windows / UNC 路徑於 MCP Stdio 指令解析時反斜線遭誤轉義的問題；修復 Windows 上 WebRTC 共用無連線 UDP Socket 收到 `WSAECONNRESET`（os error 10054）等暫時性錯誤導致活躍工作階段中斷的問題，並限制非空本機 SDP 顯示區高度以確保遠端 SDP 編輯區保持可見。

### ⚠️ 降級須知
舊版（`1.5.x`）仍可正常讀取 `1.6.0` 寫入的一般 HTTP / WebSocket / 網路診斷請求以及 `settings.json`（工作區全域請求標頭、`disabled_global_headers`、GraphQL `operation_name`、主題配色、介面字型 / 字級與自訂快捷鍵等新增欄位會被略過；但降級後若於 `1.5.x` 編輯並重新儲存，這些欄位將會遺失）。若工作區內儲存了 `1.6.0` 新增的請求類型（`gRPC`、`Socket.IO`、`MQTT`、`STUN / TURN`、`WebRTC`）或使用非預設傳輸（如舊版 SSE / Stdio）且顯式序列化 `auto` 協定版本的 MCP 請求，舊版（`1.5.x`）無法辨識這些新增列舉值，載入時可能會將對應請求、歷史紀錄或分頁狀態隔離略過；降級前請先備份資料目錄。
