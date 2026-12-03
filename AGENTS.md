# AGENTS.md

给在本仓库工作的 AI 编码代理（Claude Code、Codex、Cursor 等）看的项目说明。人类贡献者也适用。
本文件公开提交；**不要在这里写密钥、私有地址、个人信息或未公开的计划**——那些放 `CLAUDE.local.md`（已忽略）。

## 项目概况

GetCat：Rust + GPUI 写的原生跨平台 HTTP 接口调试工具（Postman 替代品），macOS / Linux / Windows。
没有 Electron / WebView，没有账号，数据全部是本地 JSON 文件。

```
crates/
├─ getcat-core   # 无 UI：请求模型、发送（reqwest + tokio）、大响应分级与落盘、变量/前后置操作、curl 导入、代码生成、JSON 文件存储、
│                #        GraphQL（introspection / 补全）、WebSocket（ws）、MCP 客户端（mcp）、LLM 指标（llm）
├─ getcat-app    # GPUI 界面：Workspace / RequestTab 状态（src/state）、视图（src/ui）、i18n、应用内更新
├─ getcat-cli    # 命令行集合运行器（二进制 getcat-cli）：只读数据目录，复用 core 的 runner / report
└─ gpui-tokio    # tokio ⇄ gpui 桥接（移植自 zed）
tools/testserver # 纯标准库的"难伺候"测试服务器：慢响应、大响应体、SSE、MCP、断连等
scripts/         # 打包（bundle-macos.sh / package-linux.sh / package-windows.ps1）、发版、logo、第三方许可证
```

- UI 只依赖 crates.io 的 `gpui-kit`（锁定配套 gpui）：`use gpui_kit::*` 即 gpui，组件在 `gpui_kit::component`。
- 网络在 tokio 运行时上跑，结果经 channel 回 GPUI 主线程；后台处理包 `catch_unwind`，panic 只表现为"后台处理错误"。
- 业务逻辑优先放 `getcat-core`（可脱离 UI 测试），`getcat-app` 只做状态编排和渲染。

## 常用命令

```bash
cargo run -p getcat-app                          # 运行
cargo run -p getcat-cli -- run "API/Users"       # 命令行运行一个文件夹（--help 看全部参数）
cargo test --workspace --locked                  # 全部测试（单元 + wiremock + gpui TestAppContext）
cargo test -p getcat-core <名字过滤>              # 只跑 core 的部分测试
cargo fmt --all
cargo clippy --workspace --all-targets --locked -- -D warnings
RUST_LOG=debug cargo run -p getcat-app
cargo run -p getcat-app --features inspector     # 元素检查器
python3 tools/testserver/server.py               # 本地测试接口 127.0.0.1:8765
```

Rust ≥ 1.100（edition 2024）。Linux 构建依赖见 `.github/workflows/ci.yml` 的 "Install Linux dependencies"。

**提交前必须**：`cargo fmt --all`、clippy（`-D warnings`）、`cargo test --workspace --locked` 全部通过。

## CI 与发版

- `ci.yml` **只能手动触发**（不随 push / PR 自动跑，节省 Actions 额度）：
  `gh workflow run ci.yml [-f platforms=all|macos|linux|windows] [-f test=true|false] [-f package=true] [-f licenses=true] [--ref 分支]`。
  `package=true` 产出未签名测试包（workflow artifact，保留 7 天）。
- `release.yml` 由推送 `v*` tag 触发，负责签名、公证、minisign、发布与镜像。**不要**自行打 tag、发 release 或手动上传/改名 release 资产。
- 版本号策略：持续发布 `1.x.x` 版本，暂无 `2.0.0` 发布计划。
- 改版本号只用 `scripts/release.sh <X.Y.Z>`（同时同步 Cargo.toml 与 Cargo.lock）。
- 多语更新说明放在 `release-notes/<X.Y.Z>/`（`en.md` 必填，可选 `zh-CN.md` / `zh-TW.md` / `ja.md` / `fr.md`），可用 `python3 scripts/gen-release-notes.py <X.Y.Z>` 生成草稿并 `--check` 校验；发版时 `release.yml` 自动拼装（英文默认展开，其余语言折叠）并同步写入 GitHub Release 与 OSS 镜像 `latest.json`。
- 资产命名 `GetCat-<os>-<arch>.<ext>` 与应用内更新器（`crates/getcat-app/src/state/update.rs`）耦合，改名必须两边同步。
- 新增依赖：不得引入 copyleft 许可证（`deny.toml`，cargo-deny 检查）；依赖变化后运行 `python3 scripts/gen-third-party.py` 更新 `THIRD-PARTY.md`。

## 代码约定

- **注释与提交信息用中文**；标识符英文。注释写"为什么"，不复述代码。
- 提交信息格式：`type(scope): 中文描述`，type ∈ feat / fix / refactor / style / docs / test / chore / release，scope 如 ui、store、i18n、core。
- 错误用 `thiserror`；不要在非测试代码里 `unwrap()` 可能失败的 IO / 解析。
- 跨平台：路径、文件替换、文件句柄在 Windows 上行为不同（例如打开中的文件不能被原子替换，除非以 `FILE_SHARE_DELETE` 打开）。涉及文件系统的改动要考虑三个平台。

### 持久化（`getcat-core/src/store`）

- 所有落盘文件走 `store::codec::encode/decode`：美化 JSON、顶层带 `"version"`。字段增删靠 `#[serde(default)]`；结构性变更才递增 `FORMAT_VERSION` 并写迁移。
- 新字段必须让旧数据可读、坏数据可隔离（损坏文件改名隔离，不能让整个工作区加载失败）。
- 写入一律经 `Store` 的写入线程（500 ms 合并 + 原子写）；不要在 UI 线程直接写文件。
- 新增数据目录根文件时，同步加入 `store/location.rs` 的 `ROOT_FILES`，否则"迁移数据目录"会漏掉它。
- `getcat-cli` 对数据目录**只读**：用 `disk::load_all_readonly` 与 `DataLocation::peek`，不隔离坏文件、不建目录、不写回变量 / cookie / 令牌。

### 界面与 i18n

- 所有用户可见文案放 `crates/getcat-app/locales/app.yml`，**每个 key 必须同时有 `en` / `zh-CN` / `zh-TW` / `ja` / `fr` 五种**；代码里用 `tr!("key")`。
- 每个可交互控件都要有可访问名称（aria label）。
- 深色 / 浅色两套主题都要检查。

### 测试

- 新功能与修 bug 先写失败的测试（TDD）。纯逻辑测在 `getcat-core`；状态流转用 `#[gpui_kit::test]` + `TestAppContext`，放在 `crates/getcat-app/src/state/tests.rs`。
- 会触发真实 tokio 任务（发请求、写文件）的 gpui 测试，开头必须 `cx.executor().allow_parking()`。
- gpui 测试时钟是虚拟的：用 `advance_clock` 推进时间，不要真的 sleep。
- HTTP 行为用 `wiremock` 模拟，不访问外网。

## 本地文件约定

- `docs/`（设计文档与实施计划）、`.superpowers/`、`.claude/`、`mydata/`、`CLAUDE.local.md` 只在本地，不提交。代码注释里出现的 "spec §x" 指本地设计文档，可能不在你的工作区。
- 不要提交 `target/`、`dist/` 等构建产物。
