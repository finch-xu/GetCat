<div align="right">
<a href="README.md">English</a> · <b>简体中文</b> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.fr.md">Français</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a>
</div>

<div align="center">

<img src="crates/getcat-app/assets/logo/getcat.png" width="128" alt="GetCat">

# GetCat

**用 Rust + [GPUI](https://gpui.rs) 打造的原生跨平台 HTTP 接口调试工具**

No Postman, Just GetCat!

GPU 渲染 · 低资源占用 · 无需账号 · 数据全在本地 · No Electron, No Tauri, No WebView

[![License](https://img.shields.io/badge/License-Apache%202.0-007EC6?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.100%2B-CE422B?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![GPUI](https://img.shields.io/badge/UI-GPUI-8B5CF6?style=flat-square)](https://gpui.rs)
[![macOS](https://img.shields.io/badge/macOS-000000?style=flat-square&logo=apple&logoColor=white)](https://github.com/finch-xu/GetCat/releases)
[![Linux](https://img.shields.io/badge/Linux-FCC624?style=flat-square&logo=linux&logoColor=black)](https://github.com/finch-xu/GetCat/releases)
[![Windows](https://img.shields.io/badge/Windows-0078D6?style=flat-square&logo=windows&logoColor=white)](https://github.com/finch-xu/GetCat/releases)

[使用文档](https://getcat.io/zh/docs) · [官方网站](https://getcat.io/zh/) · [性能实测](https://getcat.io/zh/benchmark) · [![Ask DeepWiki](https://img.shields.io/badge/DeepWiki-Ask%20AI-0EA5E9?style=flat-square)](https://deepwiki.com/finch-xu/GetCat)

<img src="assets/screenshot-zh-CN.webp" width="900" alt="GetCat 主界面：左侧请求构造，右侧响应查看">

</div>

## 亮点

- **原生高性能，极低内存与 CPU 占用**：纯 Rust + GPUI GPU 原生渲染（无 Electron / Tauri / WebView），冷启动仅约 `0.76 s`，空闲 `0%` CPU、稳态内存约 `73 MB`；流式零拷贝与三档按需渲染让 50 MB 大 JSON 峰值内存比主流 Electron 客户端低 **17.9×**，百 MB 响应与长流输出丝滑不卡顿。
- **全栈 13 协议一处搞定**：不止 HTTP REST —— 原生内置 **HTTP/1.1 · HTTP/2 · HTTP/3 (QUIC)**、**gRPC**（`.proto` 与 Server Reflection，Unary 及双向流）、**GraphQL**（Schema 内省补全与实时订阅）、**SSE**、**WebSocket**、**Socket.IO**、**MQTT**（3.1.1 / 5.0）、**MCP**（Streamable HTTP / SSE / 本地 Stdio 三栏控制台）、**S3**（AWS S3 / Cloudflare R2 / 阿里云 OSS / 腾讯云 COS / MinIO 文件浏览、SigV4 拆解与预签名 URL）、**WebDAV**（`PROPFIND` / `207 Multi-Status` 浏览与 HTTP Wire Trace）、**STUN / TURN**、无头 **WebRTC** 与一站式**网络诊断（`DIAG`）**（DNS / 免提权路由追踪 / TLS 与证书链体检）。
- **指定 HTTP/3、自定义 TLS/DNS 与现代鉴权**：支持按请求显式锁定 **HTTP/3 (QUIC)**、`HTTP/2` 或 `HTTP/1.1`，配置单请求超时、重定向策略与 Unix 域套接字，指定 **TLS 1.2 / 1.3**、开关连接复用与**后量子混合密钥交换（`X25519MLKEM768`）**，添加自定义**根 CA（PEM）**与 **DNS 解析覆盖**（代理、自定义 CA 与 mTLS 跨 WebSocket、GraphQL、gRPC 与 MQTT 全协议对齐），实时呈现 DNS / TCP / TLS / 等待 / 下载耗时瀑布图，并内置 **JWT Bearer**、**OAuth 2.0**（PKCE / 客户端凭证 / 密码 / 设备码）、AWS SigV4、Digest 与 API Key 鉴权。
- **面向 AI Agent（内置本地 MCP 服务）、LLM 流式调试与模型对比**：通过随附的 **`getcat-cli mcp` 本地 MCP 服务**将工作区通过 Stdio 暴露给 **Claude Code、Cursor、Windsurf、VS Code 与 Codex**（默认严格只读并自动脱敏密钥 + `Prod Guard` 拦截，可选 `--allow-write` 启用安全编辑）；SSE / NDJSON 响应边收边渲染 Markdown，自动解析 **OpenAI、Anthropic、Google Gemini（`generateContent` 与 Interactions API）、DeepSeek / Qwen 与 Ollama** 事件流并统计 **TTFT、思考/推理 Token、首个回答延迟与生成速率（`tok/s`）**；支持 2–4 个模型并排对比吞吐与成本，并一键互导 MCP 客户端配置。
- **纯本地 JSON、可视化 Git 版本管理与零云端同步**：免账号、零遥测、绝不强制上云；所有数据均为可读的本地 JSON 文件，内置**可视化 Git 版本管理**（顶部栏分支 / 同步胶囊、密钥脱敏语义差异对比、贝塞尔曲线提交树、分支管理与 Rebase / Merge 冲突解决、自动维护 `CATALOG.md`），支持 **S3 / OSS / WebDAV** 自托管同步、四档工作区加密（含后量子团队加密 `ML-KEM-768`）及随附命令行工具 `getcat-cli`。
- **脚本编排、并发压测、本地 Mock / 抓包与开放生态**：沙箱化 JS 前后置脚本（内置 Postman `pm.*` 兼容层）与可视化 JSON Schema / XPath / Regex 断言；`{{变量}}` 实时补全与悬浮预览、环境多级继承、`$faker` 管道、声明式 `$response` 链式引用及可选 1Password `{{$op.*}}`；**定时任务（`Cron`）**、基于 Tokio 的并发**压测模式**与自包含 HTML 报告，以及本地 **Mock 服务与 HTTP / HTTPS 抓包代理**；支持导入 **cURL、Postman、Bruno、Insomnia、OpenAPI 与 HAR**，导出 **OpenAPI 3.1** 或离线 **HTML5 / Markdown API 文档**，并提供 **11 种目标语言代码生成**。
- **三端一致体验与 7 种界面语言**：**macOS、Linux、Windows**（含单文件免安装版）原生跨平台体验一致，提供富媒体响应查看器（GPU 图片预览、二进制 **Hex**、**XML** 与虚拟化 **JSON 表格**）、10 套配色方案（含 WCAG AAA 高对比度）、自定义快捷键，并内置 7 种完整界面语言：**English** · **简体中文** · **繁體中文** · **日本語** · **Français** · **Deutsch** · **Español**。

## 性能实测

同机（Apple M5 / 24 GB / macOS）100% 本地压测环境下，对比 GetCat（原生 Rust + GPUI）与 **「某产品」**（基于 Electron 技术构建的主流桌面 API 客户端），统计完整进程树内存（`phys_footprint`）与 CPU：

- **50 MB 大 JSON 响应峰值内存低 17.9×**（`199 MB` vs. `3,549 MB`，CPU 峰值 `34.6%` vs. `495.5%`），关闭标签 20s 后恢复内存低 **8.9×**（`96 MB` vs. `851 MB`）。
- **应用体积小 8.9×**（`53.6 MB` vs. `478.4 MB`），**冷启动加载完成快 5.2×**（`0.76 s` vs. `4.01 s`），**20 个请求打开并全部关闭后稳态内存低 5.1×**（`106 MB` / `0.00%` CPU vs. `545 MB`）。

<p align="center">
  <a href="https://getcat.io/zh/benchmark">
    <img src="assets/benchmark-overview-zh.webp" width="900" alt="GetCat 与某产品性能对比概览">
  </a>
</p>

<p align="center">
  <a href="https://getcat.io/zh/benchmark">
    <img src="assets/benchmark-stress-zh.webp" width="900" alt="GetCat 与某产品 50 MB 大响应与 SSE 推流动态曲线">
  </a>
</p>

👉 **[前往官网查看完整 macOS / Windows 11 双平台与 v1.5 → v1.6 交互式性能测评报告 →](https://getcat.io/zh/benchmark)**

## 安装

下载对应平台的包 [GitHub Releases](https://github.com/finch-xu/GetCat/releases)

<table>
  <thead>
    <tr><th>平台</th><th>文件</th><th>下载</th><th>说明</th></tr>
  </thead>
  <tbody>
    <tr><td>macOS（Apple Silicon）</td><td><code>GetCat-macos-arm64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-arm64.dmg">全球下载</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-arm64.dmg">中国下载</a></td><td rowspan="2">已签名公证，拖进「应用程序」即可</td></tr>
    <tr><td>macOS（Intel）</td><td><code>GetCat-macos-x64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-x64.dmg">全球下载</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-x64.dmg">中国下载</a></td></tr>
    <tr><td>Linux（x64）</td><td><code>GetCat-linux-x64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-x64.tar.gz">全球下载</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-x64.tar.gz">中国下载</a></td><td rowspan="2">解压得到 <code>getcat</code>，系统要求见下</td></tr>
    <tr><td>Linux（arm64）</td><td><code>GetCat-linux-arm64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-arm64.tar.gz">全球下载</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-arm64.tar.gz">中国下载</a></td></tr>
    <tr><td>Windows（免安装，x64） <strong>推荐</strong></td><td><code>GetCat-windows-x64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.exe">全球下载</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.exe">中国下载</a></td><td rowspan="2">单文件，放哪都能跑，系统要求见下</td></tr>
    <tr><td>Windows（免安装，arm64） <strong>推荐</strong></td><td><code>GetCat-windows-arm64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.exe">全球下载</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.exe">中国下载</a></td></tr>
    <tr><td>Windows（安装版，x64）</td><td><code>GetCat-windows-x64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.msi">全球下载</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.msi">中国下载</a></td><td rowspan="2">装到当前用户目录，不需要管理员；开始菜单可启动</td></tr>
    <tr><td>Windows（安装版，arm64）</td><td><code>GetCat-windows-arm64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.msi">全球下载</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.msi">中国下载</a></td></tr>
  </tbody>
</table>

<details>
<summary>兼容的 Linux 系统版本</summary>

支持 2022 年以后的主流桌面发行版：**Ubuntu 22.04+**、**Debian 12+**、**Fedora 36+**、**Linux Mint 21+**、**openSUSE Leap 15.6+**，以及 Arch、openSUSE Tumbleweed 等滚动发行版。这些系统的图形驱动开箱可用，不需要额外装什么。

更老的发行版跑不了：Ubuntu 20.04、Debian 11，以及 RHEL / Rocky / AlmaLinux 9 —— 下限是 glibc 2.35，它们都在这之下。

解压后直接运行 `./getcat` 即可。想让它出现在应用列表（Ubuntu 的「显示应用程序」）与 Dock 里，打开 **设置 → 通用 → 加入应用菜单**：GetCat 会把启动项与图标写到 `~/.local/share` 下，之后按 Super 键搜索 GetCat 就能启动，右键还能「添加到收藏夹」钉在 Dock 上；关掉开关即删除。Wayland 下窗口与 Dock 的图标也来自这份启动项，所以没打开开关时任务栏里显示的是通用图标。

启动项指向当前可执行文件，建议先把 `getcat` 放到固定位置再打开开关，例如：

```bash
tar -xzf GetCat-linux-x64.tar.gz
install -Dm755 getcat ~/.local/bin/getcat
~/.local/bin/getcat
```

挪动过文件的话，把开关关掉再打开一次，路径就会更新。

</details>

<details>
<summary>Linux 版本启动后黑屏，或报 Vulkan / 找不到 GPU</summary>

界面由 GPU 通过 Vulkan 渲染。桌面发行版通常自带驱动，先自检：

```bash
vulkaninfo --summary
```

没有输出、或提示找不到设备时，按显卡装驱动：

| 环境 | 命令 |
|---|---|
| Ubuntu / Debian + Intel、AMD 显卡 | `sudo apt install mesa-vulkan-drivers` |
| Fedora + Intel、AMD 显卡 | `sudo dnf install mesa-vulkan-drivers` |
| Arch + Intel、AMD 显卡 | `sudo pacman -S vulkan-intel` 或 `vulkan-radeon` |
| NVIDIA 显卡 | 装厂商专有驱动（如 `nvidia-driver-550`）；开源的 nouveau 不提供 Vulkan |
| 虚拟机 / 无独显 | 装 `mesa-vulkan-drivers`，会退到 lavapipe 软件渲染，能用但慢 |

</details>

<details>
<summary>兼容的 Windows 系统版本</summary>

需要 **Windows 10 1803（2018 年 4 月更新）及以上**，或 Windows 11。界面走 Direct3D 11 渲染，2010 年前后的显卡就够（feature level 10.1 起），不要求 DirectX 12。

两个版本都能用，推荐免安装版（ARM 设备，如骁龙笔记本，选 `-arm64` 后缀的包）：

- **`GetCat-windows-<arch>.exe`（免安装，推荐）**：单文件，放 U 盘或任意目录直接双击，不写注册表。
- **`GetCat-windows-<arch>.msi`（安装版）**：装到 `%LOCALAPPDATA%\Programs\GetCat`，不需要管理员权限，开始菜单里会出现 GetCat，也能从「应用和功能」里卸载。

应用内的自动更新两者都支持：装了 MSI 的会拉新的 MSI 静默升级，免安装版直接替换 exe。

两个都还没做代码签名，首次运行 SmartScreen 会拦一下：免安装 exe 点「更多信息」→「仍要运行」；MSI 是安装包，拦得更明显一些，同样从「更多信息」进去放行。

</details>

## 使用

1. 选方法、输入 URL，按 **⌘ Enter**（Windows / Linux 为 Ctrl Enter）发送。
2. 在 Params / Headers / Body 标签页填参数；URL 里的 `{name}` 会自动出现在 Path 参数表里。
3. 响应区看状态 / 耗时 / 大小，支持 **Pretty、Raw、Markdown、JSON 表格、XML、图片与 Hex** 视图切换，**⌘ F** 在响应内搜索，或保存到文件。
4. **⌘ S** 保存请求到侧栏，之后点开即用。保存时选择文件夹；右键文件夹可打开文件夹设置、运行或导出。
5. **⌘ K** 打开命令面板：快速跳到任意命令、已保存请求、文件夹、环境或历史记录。
6. 左侧栏可在**已保存**集合、**活动**（运行中任务、定时计划与 13 协议历史）、**37 个模板**、**Git 版本管理**与 **MCP 服务（AI Agent 接入）**间切换；右侧工具栏放着 **11 种代码生成**、**cURL / Postman / Bruno / Insomnia / OpenAPI / HAR 导入**、变量、Cookies、**集合运行与压测**、**定时任务**、**Mock 与抓包代理**及**模型对比**；URL 左侧菜单选择请求类型：HTTP 方法、**GraphQL**、**gRPC**、**SSE**、**WebSocket**、**Socket.IO**、**MQTT**、**MCP**、**S3**、**WebDAV**、**STUN / TURN**、**WebRTC** 或**网络诊断（`DIAG`）**。

| 操作 | macOS | Windows / Linux |
|---|---|---|
| 发送 | ⌘ Enter | Ctrl Enter |
| 新 Tab / 关闭 Tab | ⌘ T / ⌘ W | Ctrl T / Ctrl W |
| 折叠侧栏 | ⌘ B | Ctrl B |
| 保存请求 | ⌘ S | Ctrl S |
| 响应内搜索 | ⌘ F | Ctrl F |
| 命令面板 | ⌘ K | Ctrl K |
| 设置 | ⌘ , | Ctrl , |

设置里可以调界面语言（跟随系统 / English / 简体中文 / 繁體中文 / 日本語 / Français / Deutsch / Español）、配色方案与高对比度、界面与编辑器字体、自定义快捷键、请求超时、跳转、TLS 校验、自定义根 CA 与 DNS 覆盖、代理、客户端证书、Cookie、历史保留、桌面通知，以及是否在启动时检查更新。

### 命令行

`getcat-cli` 现已随桌面端安装包内置（macOS `.app`、Linux `.tar.gz` / `.deb`、Windows `.msi`），也在 GitHub Releases 提供独立的 `getcat-cli-<os>-<arch>` 压缩包。默认读取同一个数据目录（或 `--data-dir`）且严格只读，可以放心用于 CI 或指向用 Git 管理的工作区：

```bash
getcat-cli run "API/Users" --env Staging --data rows.csv --reporter junit --out report.xml
getcat-cli run "API/Users" --concurrency 32 --duration 30 --reporter html --out load.html
getcat-cli mcp                           # 启动本地只读 Stdio MCP 服务（加 --allow-write 开放编辑）
getcat-cli mock "API/Users" --port 4010  # 启动本地只读 HTTP Mock 服务
```

另内置 `getcat-cli stun` 与 `getcat-cli webrtc` 探测子命令。`getcat-cli run` 全部通过时退出码为 0，有请求或断言失败为 1，参数或数据错误为 2。也可通过 `cargo build --release -p getcat-cli` 从源码构建；`getcat-cli --help` 列出全部子命令与选项。

### 工作区与加密方式

创建工作区时，GetCat 区分**本地工作区**（默认，单机个人使用，默认不加密，可选本机加密）与**共享工作区**（通过 Git 目录或 OSS / S3 / WebDAV 远程存储同步）。支持四种工作区加密方式：

- **后量子团队加密**：采用 `ML-KEM-768 + X25519` + `ChaCha20-Poly1305` 与 `ML-DSA-65` 管理员防篡改签名，适合 Git / OSS 团队按成员与 CI 精准授权和移除权限。
- **团队共享口令**：采用 `PBKDF2-HMAC-SHA256` + `ChaCha20-Poly1305`，全员凭统一工作区口令即可解锁团队密钥，无需交换公钥。
- **仅本机密钥加密**：共享文件仅存占位符，真实密钥值各自加密保存在本机 `secrets.enc`（由系统钥匙串或本地密钥库保护）。
- **不加密（明文）**：本地工作区默认选项，变量直接以明文 JSON 保存，开箱即用零配置。

详细说明：[工作区指南（本地 vs 共享）](https://getcat.io/zh/docs/workspaces) · [加密方式详解与选型](https://getcat.io/zh/docs/encryption) · [Git 与远程同步指南](https://getcat.io/zh/docs/sync)

### 数据目录

在 **设置 → 数据** 中可选择数据目录或恢复默认目录，**重启后生效**。选择空目录会得到全新的工作区，原目录数据不会自动搬移或删除；选择已有 GetCat 数据的目录会在重启后读取其中的数据。

下表为**系统默认目录**，也是“从系统默认目录迁移数据”按钮的固定来源。迁移只复制到没有 GetCat 数据的目标目录，不覆盖、不合并，来源保留；请在选择新目录后、重启前操作。

**Windows 免安装 exe** 首次使用默认在 exe 同级创建 `GetCatData`。已有同级数据时优先使用它；没有同级数据但系统默认目录已有旧数据时继续使用旧目录，避免升级后数据消失。恢复默认目录会切回同级 `GetCatData`；安装版和其它平台恢复到下表目录。

目录选择独立保存：Windows 免安装版用 exe 同级的 `getcat-storage.json`，其它版本用系统默认目录中的 `storage-location.json`。免安装版的默认目录以相对位置记录，移动整个文件夹仍可使用；自定义目录使用绝对路径。

迁移复制的是开始时的数据；之后的修改仍写入当前目录。迁移中断留下的目标目录会被拒绝加载，请保留文件并选择其他目录。

| 平台 | 目录 |
|---|---|
| macOS | `~/Library/Application Support/GetCat/` |
| Linux | `$XDG_DATA_HOME/getcat/`（默认 `~/.local/share/getcat/`） |
| Windows | `%APPDATA%\GetCat\data\` |

```
workspace.json          # Tab 顺序、侧栏、分栏方向、主题偏好
settings.json           # 应用设置
collections.json        # 文件夹树与文件夹设置
variables.json          # 全局 / 文件夹 / 环境变量
history.json            # 请求历史（开启「保存响应」时正文存于 history/<id>.body）
cookies.json            # Cookie 罐，每个环境一个
oauth_tokens.json       # OAuth 2.0 令牌缓存
schedules.json          # 定时任务（单次 / 间隔 / 每日 / Cron）
requests/<ulid>.json    # 一个已保存请求一个文件
drafts/<tab-id>.json    # 一个 Tab 一个草稿
```

写入是原子的（临时文件 → 替换），崩溃不会留下半个文件；解析失败的文件会被改名为 `.corrupt-<时间>` 并跳过。Header 里的 `Authorization` 等以明文保存（与 Postman / Insomnia 本地库一致），Unix 上文件权限 0600。

## 二次开发

### 架构

```
crates/
├─ getcat-core   # 无 UI 核心：请求模型、多协议发送（HTTP/1–3、gRPC、GraphQL、SSE、WS、Socket.IO、MQTT、MCP、S3、WebDAV、STUN/WebRTC、DIAG）、
│                #   大响应分档与落盘、变量与 QuickJS 脚本、导入导出、集合运行与压测、本地 Mock 与 MCP 服务、Git 与 JSON 文件存储
├─ getcat-app    # GPUI 界面：Workspace / RequestTab 状态、各抽屉与对话框、国际化、应用内更新
├─ getcat-cli    # 命令行集合运行器、压测、本地 MCP / Mock 服务与网络探测（二进制 getcat-cli），默认只读
└─ gpui-tokio    # tokio ⇄ gpui 桥接（移植自 Zed）
```

- UI 框架是 Zed 的 [gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui) + [GPUI Kit](https://github.com/longbridge/gpui-kit)（gpui-component 组件库），应用只依赖 crates.io 的 `gpui-kit`（`1.1`）一个包，由它锁定配套的 `gpui`（`0.3`）版本。
- 网络在 tokio 运行时里跑，结果通过 channel 回到 GPUI 主线程；后台处理（美化 / 建索引）被 `catch_unwind` 包裹，panic 只会显示为"后台处理异常"。
- 持久化没有数据库：`getcat-core/src/store` 负责读写，写入走独立线程并做 500 ms 合并。

### 构建与调试

- Rust ≥ 1.100（edition 2024）。macOS 不需要额外工具链；Linux 需要 Vulkan 与 Wayland / X11 / fontconfig 头文件（清单见 `.github/workflows/ci.yml`）；Windows 需要 MSVC 工具链，Direct3D 11 已含在 Windows SDK 里。
- 应用 logo：`crates/getcat-app/assets/logo/getcat-art.svg`（完整版）与 `getcat-art-mini.svg`（≤ 32 px 用的简化版）是原画，`scripts/gen-logo.py` 把它们合成成浅 / 深两套配色的产物 —— app 内嵌的 `getcat.png` 与 `getcat-mini.png`（浅色，另有 `-dark` 深色版，app 按主题切换）、macOS 图标源 `resources/macos/getcat-1024.png`、Windows exe 图标 `resources/windows/getcat.ico`；改 logo 后手动重跑脚本并提交产物（CI 不生成，需要 `pip install pillow numpy`，SVG 栅格化由 `tools/svg-raster` 完成）。
- Windows 的 exe 图标与版本信息由 `crates/getcat-app/build.rs` 嵌入，只在 Windows 上原生编译时生效（从 macOS 交叉编译出的 exe 没有图标）。安装包定义在 `crates/getcat-app/resources/windows/GetCat.wxs`，需要 WiX v6：`dotnet tool install --global wix --version 6.*`。

```bash
cargo run -p getcat-app                         # 运行
cargo test --workspace                          # 单元 + wiremock + gpui TestAppContext 测试
RUST_LOG=debug cargo run -p getcat-app          # 调整日志级别
cargo run -p getcat-app --features inspector    # 元素检查器：⌘⌥I / Ctrl+Shift+I 查看 id / role
GETCAT_UPDATE_CHECK=1 cargo run -p getcat-app   # 开发构建也在启动时检查更新（只检查不安装）
```

本地测试接口：`tools/testserver/server.py` 是一个零依赖（只用 Python 标准库）的小 server，专门提供难伺候的接口 —— 慢响应、超大响应体（1 / 5 / 10 / 20 / 50 MB）、chunked 滴流、大模型 SSE 流（OpenAI / Anthropic 两种事件格式，含 usage）、最小 MCP 端点、任意状态码、中途断连、超多超长响应头，用来手工验证大响应分档、流式进度与取消。启动后打开首页就是带参数说明的接口清单，每个示例都能一键复制完整 URL 粘到 GetCat。

```bash
python3 tools/testserver/server.py                             # 127.0.0.1:8765，首页即接口清单
python3 tools/testserver/server.py --port 9000 --host 0.0.0.0  # 换端口 / 让同网段设备也能访问
```

提交前：`cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。CI 按需手动触发（`gh workflow run ci.yml`），在三个平台上构建与测试，并用 cargo-deny 拦截 copyleft 依赖。

## 许可证

[Apache-2.0](LICENSE)。第三方依赖清单见 [THIRD-PARTY.md](THIRD-PARTY.md)。
