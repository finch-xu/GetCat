# AGENTS.md

Project instructions for AI coding agents (Claude Code, Codex, Cursor, Antigravity, etc.) working in this repository. Human contributors should follow the same conventions.
This file is publicly committed; **never put secrets, private URLs, personal information, or unreleased plans here** — put those in `CLAUDE.local.md` (gitignored).

## Project Overview

GetCat: a native, cross-platform HTTP API client (Postman alternative) built with Rust + GPUI for macOS, Linux, and Windows.
No Electron, no WebView, no account — all data is stored as local JSON files.

```
crates/
├─ getcat-core   # Headless core: request model, HTTP sending (reqwest + tokio), large-response tiering & spill-to-disk,
│                #                variables & pre/post ops, curl import, codegen, JSON file storage,
│                #                GraphQL (introspection / completion), WebSocket (ws), MCP client (mcp), LLM metrics (llm)
├─ getcat-app    # GPUI desktop UI: Workspace / RequestTab state (src/state), views (src/ui), i18n, in-app updater
├─ getcat-cli    # CLI collection runner (binary: getcat-cli): read-only access to the data directory, reusing core runner/report
└─ gpui-tokio    # tokio ⇄ gpui bridge (ported from Zed)
tools/testserver # Pure stdlib "hostile" test server: slow responses, huge bodies, SSE, MCP, WebSocket, disconnects, etc. (see tools/testserver/README.md)
scripts/         # Packaging (bundle-macos.sh / package-linux.sh / package-windows.ps1), releases, logo, third-party licenses
```

- The UI depends only on `gpui-kit` from crates.io (pinning the matching `gpui`): `use gpui_kit::*` gives `gpui`, and UI components live in `gpui_kit::component`.
- Networking runs on the tokio runtime and sends results back to the GPUI main thread over channels; background work is wrapped in `catch_unwind` so panics surface as background processing errors rather than crashing the app.
- Keep business logic in `getcat-core` (testable without UI); `getcat-app` should focus on state orchestration and rendering.

## Common Commands

```bash
cargo run -p getcat-app                          # Run the desktop app
cargo run -p getcat-cli -- run "API/Users"       # Run a folder from the CLI (--help for all flags)
cargo test --workspace --locked                  # Full test suite (unit + wiremock + gpui TestAppContext)
cargo test -p getcat-core <name-filter>          # Run a subset of core tests
cargo fmt --all
cargo clippy --workspace --all-targets --locked -- -D warnings
RUST_LOG=debug cargo run -p getcat-app
cargo run -p getcat-app --features inspector     # Element inspector
python3 tools/testserver/server.py               # Local test server at 127.0.0.1:8765 (see tools/testserver/README.md)
```

Rust ≥ 1.100 (edition 2024). For Linux build dependencies, see "Install Linux dependencies" in `.github/workflows/ci.yml`.

**Required before every code commit**: `cargo fmt --all`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and `cargo test --workspace --locked` must all pass (skip for documentation-only changes such as `README*.md`, `CHANGELOG.md`, `release-notes/`, or `AGENTS.md` that do not touch Rust code, `Cargo.*`, or locale YAML files).

## CI & Releases

- `ci.yml` is **manual-only** (not triggered automatically on push/PR to conserve Actions minutes):
  `gh workflow run ci.yml [-f platforms=all|macos|linux|windows] [-f test=true|false] [-f package=true] [-f licenses=true] [-f advisories=true] [--ref <branch>]`.
  `package=true` produces unsigned test bundles as workflow artifacts (retained for 7 days).
- `release.yml` is triggered by pushing a `v*` tag and handles signing, notarization, minisign, publishing, and OSS mirroring. **Never** create/push tags, create GitHub Releases, or manually upload/rename release assets yourself.
- Version policy: continue releasing `1.x.x` versions; there is currently no plan to release `2.0.0`.
- Bump versions exclusively via `scripts/release.sh <X.Y.Z>` (keeps `Cargo.toml` and `Cargo.lock` in sync).
- Multilingual release notes live under `release-notes/<X.Y.Z>/` (`en.md` required; optional `zh-CN.md` / `zh-TW.md` / `ja.md` / `fr.md` / `de.md` / `es.md`). Use `python3 scripts/gen-release-notes.py <X.Y.Z>` to generate drafts and `--check` to validate. During release, `release.yml` assembles them automatically (English expanded by default, other locales collapsed) and publishes them to both GitHub Releases and the OSS mirror `latest.json`.
- The full release preparation workflow is documented as a repository skill in [`.agents/skills/release/SKILL.md`](.agents/skills/release/SKILL.md); follow it whenever preparing a release.
- Asset naming `GetCat-<os>-<arch>.<ext>` is coupled to the in-app updater (`crates/getcat-app/src/state/update.rs`); any rename must update both places together.
- Adding dependencies: never introduce copyleft licenses (`deny.toml`, checked by `cargo-deny`); after dependency changes, run `python3 scripts/gen-third-party.py` to update `THIRD-PARTY.md`.

## Coding Conventions

- **Code comments, identifiers, and Git commit messages must all be in English**; comments should explain *why*, not restate the code.
- **Git commit messages must be in English with a clear, appropriate body description**:
  - Subject format: `type(scope): concise English summary` (imperative mood), where `type` ∈ `feat` / `fix` / `refactor` / `perf` / `style` / `docs` / `test` / `chore` / `release`, and `scope` is e.g. `ui`, `store`, `i18n`, `core`, `cli`, `release`.
  - Body: leave a blank line after the subject and concisely explain the motivation, key changes, or impact in English (may be omitted only for trivial one-line fixes).
- Use `thiserror` for errors; never `unwrap()` fallible I/O or parsing in non-test code.
- Cross-platform: paths, file replacement, and file handles behave differently on Windows (e.g., an open file cannot be atomically replaced unless opened with `FILE_SHARE_DELETE`). Consider all three platforms for any filesystem change.

### Persistence (`getcat-core/src/store`)

- All on-disk files go through `store::codec::encode/decode`: pretty-printed JSON with a top-level `"version"` field. Add/remove fields using `#[serde(default)]`; bump `FORMAT_VERSION` and write a migration only for structural changes.
- New fields must keep old data readable and corrupt data isolatable (corrupt files are renamed and quarantined so they never break workspace loading).
- All writes must go through `Store`'s writer thread (500 ms coalescing + atomic write); never write files directly on the UI thread.
- When adding a new root file to the data directory, also add it to `ROOT_FILES` in `store/location.rs`, otherwise data-directory migration will miss it.
- `getcat-cli` is **read-only** with respect to the data directory: use `disk::load_all_readonly` and `DataLocation::peek` — never quarantine corrupt files, create directories, or write back variables / cookies / tokens.

### UI & i18n

- All user-visible strings belong in per-locale `_version: 1` files under `crates/getcat-app/locales/` (`<locale>.yml`); **every key must exist in all 7 locales (`en` / `zh-CN` / `zh-TW` / `ja` / `fr` / `de` / `es`)** with matching `%{...}` placeholders and be referenced in code via `tr!("key")`.
- Upstream `gpui-component` built-in overrides (currently missing `fr`, `de`, and `es` translations) live in `crates/getcat-app/locales/gpui_component.yml` under the `gpui_component:` namespace and are registered once via `i18n::init()` (`rust_i18n::extend!(gpui_component)`) **before** `gpui_kit::init(cx)`.
- Any entity that caches localized strings (such as `InputState::placeholder` or `EditorState::placeholder`) must subscribe via `cx.observe_global_in::<Locale>(window, ...)` so runtime language switches refresh it immediately; `i18n::apply` also keeps `gpui_kit::base::LayoutDirection` synced with the active UI locale.
- When changing the set of supported locales, keep `CFBundleLocalizations` in `crates/getcat-app/resources/macos/Info.plist` in sync (`CFBundleDevelopmentRegion` stays `en`).
- Every interactive control must have an accessible name (aria label).
- Verify both dark and light themes.

### Testing

- Follow TDD for new features and bug fixes (write a failing test first). Test pure logic in `getcat-core`; test state transitions with `#[gpui_kit::test]` + `TestAppContext` in `crates/getcat-app/src/state/tests.rs`.
- Any GPUI test that triggers real tokio tasks (sending requests, writing files) must call `cx.executor().allow_parking()` at the start.
- Tests that assert translated text or change the locale must hold `crate::i18n::locale_test_lock()` (and restore `en`) because `rust-i18n`'s locale is process-wide.
- The GPUI test clock is virtual: use `advance_clock` instead of real sleeps.
- Mock HTTP behavior with `wiremock`; never hit external networks in tests.
- For manual debugging and interactive verification of HTTP edge cases, LLM SSE streams, MCP (stateless & session, tools/resources/prompts, SSE notifications), and WebSocket sessions, run the local test server documented in [`tools/testserver/README.md`](tools/testserver/README.md).

## Local Files

- `docs/` (design docs and implementation plans), `.superpowers/`, `.claude/`, `mydata/`, and `CLAUDE.local.md` are local-only and gitignored. References like "spec §x" in code comments point to local design docs that may not exist in your checkout.
- Never commit build outputs such as `target/` or `dist/`.
