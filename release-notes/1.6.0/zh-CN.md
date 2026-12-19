## GetCat 1.6.0

### ✨ 新增与亮点
- **多协议原生调试扩展（gRPC、GraphQL 订阅、Socket.IO、MQTT）**：
  - **gRPC**：纯 Rust 客户端（基于 `protox`、`prost-reflect`、`h2` 与 `tokio-rustls` / `aws-lc-rs`），支持加载本地 `.proto` 文件或通过 v1 / v1alpha Server Reflection 自动发现服务与方法，覆盖 Unary 与服务端 / 客户端 / 双向流式调用、元数据请求头、TLS、gzip 压缩及 `grpcurl` 代码生成。
  - **GraphQL 增强**：请求类型菜单新增专属 GraphQL 预设，支持 `operationName` 提取与序列化，以及基于 `graphql-transport-ws` / `graphql-ws` 的 WebSocket 实时订阅（Subscriptions）。
  - **Socket.IO**：内置 Engine.IO v3 / v4 与 Socket.IO 客户端，支持「轮询升级 WebSocket」与「仅 WebSocket」传输模式、自定义路径 / 命名空间 / 鉴权 JSON、事件监听、带确认回调（Ack）的事件发送以及可复用消息模板。
  - **MQTT**：支持 MQTT 3.1.1 与 5.0 协议（基于 `rumqttc` 复用 `rustls` / `aws-lc-rs`），支持多主题订阅（QoS 0 / 1 / 2）、消息发布（含 Retain）、消息模板与 TLS 连接。
- **STUN / TURN 诊断与无头 WebRTC 会话测试（含 CLI 子命令）**：
  - **STUN / TURN**：纯 Rust 实现的 STUN / TURN 与 ICE 诊断引擎，支持 UDP / TCP / TLS 传输、静态凭据与 REST HMAC-SHA1 动态凭据、RFC 5780 NAT 映射行为检测、Allocate / CreatePermission / ChannelBind / 中继回环 / Refresh 验证、TLS 叶证书检查、ICE 候选地址收集及 Markdown / CLI 报告导出。
  - **WebRTC**：基于 `str0m` 与 `aws-lc-rs` 的无头 Sans-IO WebRTC 测试引擎，支持 WHIP / WHEP HTTP SDP 信令、手动 SDP Offerer / Answerer 交换、Trickle ICE、SCTP DataChannel 消息收发、可选合成 Opus / VP8 RTP 媒体流与实时 RTP / RTCP 统计。
  - 命令行工具 `getcat-cli` 新增 `stun` 与 `webrtc` 子命令，便于在 CI 与脚本中自动化探测 STUN / TURN 与验证 WebRTC 连通性。
- **MCP 全传输方式支持与配置导入 / 导出**：
  - 将 MCP 传输方式与协议版本解耦，全面支持 **Streamable HTTP**（默认**自动**协商：优先 2025-06-18 会话握手，遇协议或方法拒绝时自动回退至 2026-07-28 无状态模式，支持增量 SSE 解析与 `DELETE` 会话清理）、**SSE (旧版)**（2024-11-05 双通道 GET 事件流与端点发现）以及本地 **Stdio** 子进程传输（支持 `{{变量}}` 展开、自定义工作目录与环境变量、独立 `Stderr` 日志页签与优雅关闭）。
  - 代码生成面板支持按 MCP 配置导出 **MCP JSON**（适配 Claude Desktop / Cursor / VS Code 的 `mcpServers` 格式）、**Claude Code CLI**（`claude mcp add`）及对应传输方式的 cURL 命令；MCP 设置页支持直接粘贴导入 `mcp.json` 片段。
- **工作区全局请求头（#16）**：
  - 支持在工作区层面配置自定义全局请求头（持久化于 `workspace.meta.json`），按「全局请求头 < 文件夹请求头 < 有效鉴权 < 请求自身请求头」优先级自动合并，完整支持 `{{变量}}` 展开与 Leak Guard 密钥泄漏扫描，并同步生效于 HTTP、GraphQL 内省、WebSocket、MCP、代码生成、模型对比、集合运行器与 `getcat-cli`。
  - 新增「工作区全局请求头」抽屉（联动系统默认请求头开关，可从请求 Headers 页、工作区概览及命令面板打开），单个请求可在 Headers 页按条勾选启用 / 禁用并清晰展示覆盖状态。
- **自定义快捷键、多套主题配色与内置跨平台字体**：
  - **快捷键设置页**：在「设置 → 快捷键」中支持实时按键录制、修饰键与系统保留键校验、冲突检测与一键替换、单条 / 全部重置及显式解绑；保存后即时重建运行期快捷键映射，并同步刷新按钮提示与 macOS 原生菜单。
  - **多套传统色主题配色与高对比度模式**：默认配色调整为克制素雅的**松烟墨韵**，在「设置 → 通用 → 外观」新增 9 套中式传统色方案（松烟墨韵、湖水蓝、苍蓝玉青、远山蓝灰、靛青、焙茶檀韵、赭陶砖红、烟红梅韵、秋香古铜）与独立的 WCAG AAA **高对比度**无障碍主题（自动切换高对比度 HTTP 方法、协议徽章与状态色）；响应时间轴各阶段配色同步随当前主题配色动态适配。
  - **内置字体与界面字号设置**：内置 SIL OFL-1.1 静态字重字体 **Inter v4.1**（默认界面字体）与 **JetBrains Mono NL v2.304**（默认等宽编辑器字体），确保 macOS / Linux / Windows 三端字重与排版一致；「设置 → 通用」新增可搜索的**界面字体**选择器（支持内置默认 / 系统默认 / 本机字体）与**界面字号**调节（13–20 px，默认 16 px），文本与虚拟列表 / 标签页行高按比例自适应。
- **macOS 原生多语种菜单栏**：新增适配全部 7 种界面语言的 macOS 原生菜单栏（GetCat、文件、编辑、视图、窗口、帮助），支持语言切换时实时重建；`⌘W` 保持关闭当前请求标签页，`⌘⇧W` 关闭窗口，`⌘Q` 支持在关闭最后一个窗口后正常退出应用（感谢 PR #17）。

### 🔄 变更
- **请求类型菜单重构为横向 Bento 网格**：将原双栏纵向弹出菜单改版为响应式 5 行横向 Bento 网格（顶部 1×7 HTTP 方法条，下方分组展示 API / RPC 与 AI、实时连接、网络诊断与 Get a Cat），统一卡片式条目与二维方向键导航，在深浅色主题与不同窗口宽度下更紧凑清晰。
- **升级至 `gpui-kit` 1.0.0 与安全依赖更新**：升级 `gpui-kit` 至 1.0.0（切换至官方 `gpui` 0.3.0 后端），将已停止维护的 `chrono`（`RUSTSEC-2026-0543`）替换为 `jiff`，更新 `serde_json`（修复 `RUSTSEC-2026-0649/0650/0659`）、`h3` / `h3-quinn`、`rustls`、`aws-lc-rs` 等核心依赖，并移除 Socket.IO 轮询客户端中多余的 `danger_accept_invalid_certs` 调用。

### 🔧 修复
- 修复 macOS 菜单栏项（如「关于」「检查更新」）在主窗口活跃时触发可能引发窗口重入更新错误的问题，并支持设置弹窗已打开时直接切换目标设置页。
- 增强跨平台协议边界处理：修复 MCP 自动模式在服务端以 HTTP 200 返回 JSON-RPC 错误（如 `-32601`）时未回退至无状态模式的问题；修复 Windows / UNC 路径在 MCP Stdio 命令解析中反斜杠被错误转义的问题；修复 Windows 上 WebRTC 共享无连接 UDP 套接字收到 `WSAECONNRESET`（os error 10054）等瞬态错误导致活跃会话中断的问题，并限制非空本地 SDP 展示区高度以确保远端 SDP 编辑区可见。

### ⚠️ 降级须知
旧版（`1.5.x`）仍可正常读取 `1.6.0` 写入的普通 HTTP / WebSocket / 网络诊断请求以及 `settings.json`（工作区全局请求头、`disabled_global_headers`、GraphQL `operation_name`、主题配色、界面字体 / 字号与自定义快捷键等新增字段会被忽略；但降级后若在 `1.5.x` 中编辑并重新保存，这些字段将被丢弃）。若工作区中保存了 `1.6.0` 新增的请求类型（`gRPC`、`Socket.IO`、`MQTT`、`STUN / TURN`、`WebRTC`）或使用非默认传输（如旧版 SSE / Stdio）且显式序列化了 `auto` 协议版本的 MCP 请求，旧版（`1.5.x`）无法识别这些新增枚举值，加载时可能将对应请求、历史或标签页状态隔离跳过；如需降级，请先备份数据目录。
