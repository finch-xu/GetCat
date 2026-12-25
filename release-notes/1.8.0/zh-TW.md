## GetCat 1.8.0

### ✨ 亮點與新增功能
- **內建本機 MCP 服務（AI Agent 接入）與桌面端隨附 CLI**：
  - `getcat-cli mcp` 透過 JSON-RPC 2.0 Stdio 將 GetCat 工作區暴露給 Claude Code、Cursor、Windsurf、VS Code、Codex 等 AI 開發助手。預設嚴格唯讀並自動遮蔽機密與敏感請求標頭、攔截受保護環境（Prod Guard）變更操作，支援工作區 / 環境探索、模糊搜尋與脫敏檢視請求、全部 11 種目標語言程式碼產生，以及執行已儲存的 HTTP、gRPC Unary、網路診斷、STUN / TURN、WebRTC、S3 與 WebDAV 請求或資料夾。
  - 新增可選 `--allow-write` 寫入模式（預設關閉，對唯讀工作區始終停用），開放原子化編輯工具（`upsert_request`、`create_folder`、`set_variable`、`import_collection`），內建 Leak Guard 警告、機密變數保護與受保護環境校驗。
  - 左側邊欄底部新增「**MCP 服務（AI Agent 接入）**」滑出抽屜（亦可從「設定 → 資料」與命令面板開啟），提供 CLI 狀態偵測、工作區範圍與 `--allow-write` 開關，以及一鍵複製 **AI 提示詞**、**MCP JSON**（`mcpServers`）與 **CLI 指令**。
  - macOS `.app`、Linux `.tar.gz` / `.deb` 與 Windows `.msi` 安裝包現已內建 `getcat-cli`（開箱即用），並同步發佈獨立的 `getcat-cli-<os>-<arch>` 壓縮檔供 CI 與可攜環境使用。
- **視覺化 Git 版本管理工作流程**：
  - Git 工作區新增頂部列分支 / 同步膠囊（點擊展開快捷彈層，支援同步、分支搜尋 / 切換 / 建立與快速提交）以及左側欄「**Git 版本管理**」抽屜，內建「變更」、虛擬化貝茲曲線「**提交樹**」與「分支」三頁籤，支援 ULID 至可讀端點路徑對映、帶機密遮蔽的語意 / 原始 JSON 差異檢視、提交詳情檢查、單檔放棄確認，以及涵蓋 Rebase、Merge、Cherry-Pick、Revert 與 Stash-Pop 的「保留本機 / 採用遠端」衝突解決（提交嚴格限定於工作區目錄內，首次推送自動設定上游追蹤，並自動維護 `CATALOG.md`）。
  - 新建與遷移工作區精靈將共享工作區拆分為「Git 儲存庫協作」「本機同步資料夾」與「遠端儲存（S3 / WebDAV）」，提供 5 態目錄預檢（為現有程式碼儲存庫提供 `.getcat` 子目錄指引）、嵌入式一鍵 `git init`（預設分支與可選 `origin`），工作區概覽新增本機工作區一鍵遷移至 Git 目錄入口。
- **原生 S3 與 WebDAV 物件儲存瀏覽器與介面偵錯器**：
  - 請求類型 Bento 選單新增一級協定類型 **S3** 與 **WebDAV**（`DAV`），支援「**檔案瀏覽 · 簡易模式**」與「**介面偵錯 · 開發模式**」雙檢視及可摺疊的 **HTTP Wire Trace** 抽屜。
  - **S3**：內建 AWS S3、Cloudflare R2（含 EU 管轄區）、阿里雲 OSS、騰訊雲 COS、MinIO 與自訂端點預設，支援依分隔符瀏覽目錄、有界 `Range` 預覽、單次與自動分片上傳（錯誤自動中止）、`HEAD` / `DELETE`、預簽章與公開 URL 產生、完整 AWS SigV4 規範請求 / 待簽字串拆解與 cURL 匯出。
  - **WebDAV**：內建 Nextcloud、ownCloud、Synology、堅果雲、Box 與自訂伺服器預設，支援 Basic / Bearer / Digest 驗證、按需 `Depth: 1` `PROPFIND`、遞迴 `MKCOL`、上傳 / 下載 / 刪除及 `207 Multi-Status` 表格 / 原始 XML 切換檢視。
- **排程任務、統一「活動」側欄、全協定歷史紀錄與系統整合**：
  - **排程任務**：支援為已儲存的 HTTP 請求或資料夾設定**單次**、**間隔**、**每日**（含星期遮罩）與 5 欄位 **Cron** 觸發器（持久化於 `schedules.json` 並納入資料目錄遷移），可於右側「**排程任務**」抽屜與集合右鍵選單管理，支援一鍵匯出作業系統排程設定（`getcat-cli`、`crontab`、`launchd`、`schtasks`），`getcat-cli run` 新增 `--request` 選項。
  - **「活動」側欄與全協定歷史紀錄**：左側「歷史」面板升級為「**活動**」，圖示欄顯示即時執行計數徽章，整合含 `SCHED` 標籤與暫停 / 復原操作的排程任務卡片及 `scheduled` 來源篩選；統一記錄、顯示、篩選、搜尋與重新開啟全部 **13 種協定**（HTTP、SSE、GraphQL 與訂閱、gRPC、WebSocket、Socket.IO、MQTT、MCP、網路診斷、STUN / TURN、WebRTC、S3、WebDAV）的歷史項目，同時保留未展開的 `{{變數}}` 範本。
  - **macOS 系統輔助使用與可選桌面通知**：即時回應 macOS `NSWorkspace` 的**減少動態效果**、自動**高對比度**主題切換（可關閉）、**不以顏色區分**狀態指示與**降低透明度**表面扁平化；新增可選跨平台作業系統通知，涵蓋排程任務失敗、集合執行完成與長耗時請求（≥ 5 秒）。
- **集合壓力測試、流程編排、本機 Mock 伺服器與擷取代理**：
  - **壓力測試、流程控制與 HTML 報告**：集合執行器與 `getcat-cli run` 新增基於 Tokio 的並發「**壓力測試**」（`--concurrency` 1–256、依執行時間或總請求數停止，即時彙總 RPS、成功率、P50 / P90 / P95 / P99 / 平均延遲與狀態 / 錯誤分佈）；回應後腳本新增 `runner.setNextRequest(target)` 流程跳轉（內建 500 步防無窮迴圈保護）；功能測試支援執行 **gRPC Unary** 請求；兩種模式皆支援匯出自包含深淺色 **HTML 報告**（`--reporter html`）。
  - **Mock 與擷取代理**：右側工具列新增「**Mock 與擷取代理**」抽屜（同步提供唯讀 `getcat-cli mock` 子命令）：**Mock 伺服器**可在本機 `127.0.0.1` 依據已儲存 HTTP 請求與回應範例提供路徑範本比對（結合資料夾 `base_url`）、`$request.path/query/header` 動態替換、`x-mock-example` / `x-mock-status` 指定、逐次命中展開 `{{變數}}` / Faker 與 CORS 預檢；**擷取代理**支援本機 HTTP 代理擷取與 HTTPS `CONNECT` 透明通道，即時檢視往來請求並一鍵於新分頁開啟或儲存至集合。
- **變數智慧補全、環境繼承、多格式匯入 / 匯出與 API 文件**：
  - **變數補全、懸浮預覽、環境繼承、管線與鏈結參照**：請求內文、GraphQL、腳本與 WebSocket 編輯器新增 `{{變數}}` 即時自動補全與懸浮預覽（顯示生效作用域徽章、機密遮蔽與未定義警告）；環境變數支援防環校驗的「**繼承自**」多層繼承（最多 8 層）；新增 14 個零相依 `$faker.*` 動態變數、內聯管線轉換（`| base64`、`base64url`、`urlencode`、`urldecode`、`sha256`、`md5`、`upper`、`lower`、`trim`）、宣告式 `{{$response.<請求>.(body.<jsonpath>|header.<名稱>|status)}}` 自動鏈結參照，以及可選開啟的 1Password `{{$op.<vault/item/field>}}` 機密讀取。
  - **多格式匯入 / 匯出、Postman `pm.*` 相容層、文件 / 範例、後置操作與 11 種程式碼產生**：支援自動偵測匯入 **Bruno**（`.bru` 與 JSON）、**Insomnia v4**（JSON / YAML）與 **HAR 1.2**；內建 `pm.*`（`environment`、`globals`、`variables`、`request`、`response`、`test` 及 Chai 風格 `expect`）腳本相容層，Postman v2.1 匯入 / 匯出完整保留前置與測試腳本；請求與資料夾新增附即時預覽的 Markdown **文件**分頁與**回應範例**儲存 / 對比功能，資料夾右鍵支援匯出 **OpenAPI 3.1**（JSON / YAML）及離線 **Markdown / 單檔 HTML5 API 文件**；視覺化後置操作擴充支援 `DurationMs`、`BodyText`、`Cookie`、`Regex`（擷取群組）與 `XPath` 資料來源及 `NotContains`、`MatchesRegex`、數值比較與純 Rust **JSON Schema** 驗證；HTTP 程式碼產生由 3 種擴充至 **11 種目標**（新增 HTTPie、JavaScript `fetch`、Node.js `axios`、Go `net/http`、Rust `reqwest`、Java `HttpClient`、Swift `URLSession` 與 PowerShell）。
- **富媒體回應檢視器、驗證與網路強化、AI 推論串流解析與範本庫升級**：
  - **富媒體回應檢視器**：新增原生 GPU 圖片預覽（支援 `PNG`、`JPEG`、`WebP`、`GIF`、`BMP`、`SVG`，最大 32 MiB 並顯示尺寸中繼資料）、虛擬化二進位 **Hex** 檢視器、串流零 panic **XML / HTML** 格式化器，以及物件陣列虛擬化 **JSON 表格**檢視（最高 10,000 列 × 64 欄，固定表頭）。
  - **驗證、單請求設定與跨協定網路對齊**：新增動態 **JWT Bearer** 簽章（`HS256` / `HS384` / `HS512` / `RS256` / `ES256` / `EdDSA`）、OAuth 2.0 **密碼模式（ROPC）** 與 **裝置碼模式（RFC 8628）**（支援 `audience`、`client_auth_in_body` 與 OIDC `use_id_token`）及 **Cookie** API Key；新增單請求「設定」分頁（逾時、TLS 驗證、重新導向策略 / 上限 / 保留原方法 / 驗證標頭 / 移除 Referer、停用 Cookie 罐、自動 URL 編碼與 Unix 網域通訊端）與全域預設 HTTP 版本；新增自訂**根 CA 憑證（PEM）** 與主機 **DNS 解析覆寫**，並將代理（`HTTP CONNECT` / `SOCKS5`）、自訂 CA 與 mTLS 能力對齊至 WebSocket、GraphQL 訂閱、gRPC 與 MQTT。
  - **AI / LLM 串流解析與工作區效率提升**：LLM 指標與 SSE / NDJSON 解析擴充支援 **Google Gemini**（`generateContent` 與 `/v1beta/interactions` Interactions API）、OpenAI / DeepSeek / Qwen / Anthropic / Gemini 的思考 / 推論區塊及推論 Token / 首個回答延遲指標，以及 **Ollama NDJSON** 串流；「範本」抽屜重構為涵蓋 6 大分類共 37 筆可搜尋範例的範本庫（含 3 筆 Gemini Interactions 範本）；已儲存清單新增樹狀搜尋、右鍵「複製請求」與 `⌘/Ctrl` 多選批次移動 / 刪除；分頁列新增「**釘選分頁**」（`⌘/Ctrl+W` 略過釘選分頁）。

### 🔄 變更
- **動效系統導入主題 Token 與側欄細節最佳化**：以 `gpui-kit` 1.1.0 的 `MotionTokens` 統一抽屜滑入 / 滑出轉場與 `MotionReveal` 摺疊動畫（預設模式平滑緩動、優先效果模式臨界阻尼彈簧，遵守系統減少動態效果）；側欄與主內容區拖曳分隔條置中對齊並加入懸停抓手，統一已儲存、活動與範本卡片視覺；精簡工作區概覽，將重複的內聯 Git 控制項收斂為直達「Git 版本管理」抽屜的專屬卡片。
- **Windows 啟動 / 記憶體最佳化、相依套件升級與發佈打包強化**：Windows 新增 DirectWrite `IDWriteFont1::IsMonospacedFont` 字型預先過濾、持久化 `last_update_check_at` 限制 24 小時內重複啟動檢查更新、啟用 `HeapCompact` 堆積整理並延後 `getcat-cli` 探測至開啟 MCP 抽屜時執行；升級 `gpui-kit` 至 1.1.0、`tokio` 至 1.55.0；Linux 打包腳本新增可選 `--deb` 支援，Windows 發佈流程新增可選 Authenticode 簽章掛鉤，發佈流水線自動產生 Homebrew Cask / Winget / Scoop / Arch AUR 套件管理員清單。

### 🔧 修復
- 修復從暫時彈出選單開啟工具抽屜並關閉後視窗焦點遺失的問題，並將「管理全域請求標頭」與「儲存」改由 `RequestTab` 焦點控制代碼直接派發，避免按鈕點擊偶發無效（#19）。
- 修復窄視窗下超長 URL 標題撐破頂部標題列或將 Windows / Linux 視窗控制按鈕擠出畫面外的問題（支援中間 / 頭部省略與完整 URL 懸浮提示），並修復範本與執行中清單卡片右側緊貼捲軸遭裁切的問題。
- 修復建立工作區後才初始化 Git 的外部資料夾（`sync = none`）隱藏 Git 控制項的問題，修正 `git rebase` 衝突解決中 Ours / Theirs 語意反轉，在 Git 操作前寫清待寫入資料並抑制檔案監聽誤重新載入，確保提交嚴格限定於 `.getcat` 子目錄內。
- 將 `AuthConfig` 與 `ClientCertKind` 之 `Debug` 輸出中的機密欄位統一遮蔽為 `<redacted>`，並確保指定自訂根 CA 或自訂 TLS 設定時 HTTP 用戶端 TLS 回退採嚴格失敗（fail-closed）而非略過憑證驗證。

### ⚠️ 降級須知
舊版（`1.6.x`）仍可正常讀取 `1.8.0` 寫入的一般請求、資料夾、環境、歷史紀錄、工作區狀態與 `settings.json`（環境 `parent_id`、請求 / 資料夾 Markdown `description`、回應範例 `examples`、釘選分頁、單請求設定 / Unix 網域通訊端、自訂根 CA、DNS 解析覆寫、系統通知、跟隨高對比度與非 HTTP / 排程任務歷史中繼資料等新增可選欄位會被略過，但降級後若於 `1.6.x` 編輯並重新儲存，這些欄位將會遺失；`schedules.json` 於 `1.6.x` 不會被載入）。若已儲存的請求、草稿或歷史紀錄使用了 `1.8.0` 新增列舉值——包括 **`S3`** / **`WebDAV`** 請求類型、**`JWT Bearer`** 驗證、**`OAuth 2.0` 密碼 / 裝置碼模式**、**`Cookie` 位置 API Key**，或含新增擷取來源（`DurationMs`、`BodyText`、`Cookie`、`Regex`、`XPath`）與斷言運算子（`NotContains`、`MatchesRegex`、數值比較、`JsonSchema`）的視覺化後置操作——舊版（`1.6.x`）無法解析，載入時可能會隔離或略過對應項目；降級前請先備份資料目錄。
