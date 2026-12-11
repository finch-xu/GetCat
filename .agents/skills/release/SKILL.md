---
name: release
description: >-
  Prepare a GetCat release (e.g., v1.2.0): audit commits since the previous tag,
  update CHANGELOG.md, author and validate 7-locale release notes under
  release-notes/<X.Y.Z>/, sync Cargo.toml and Cargo.lock via scripts/release.sh
  with full fmt/clippy/test verification, commit the release preparation, and
  hand off push/CI/tag commands to the maintainer. Use whenever the user asks
  to prepare, cut, or publish a GetCat release (发版 / 发布 vX.Y.Z).
---

# GetCat Release Preparation Runbook

Follow this runbook whenever preparing a new GetCat release (`X.Y.Z` or `X.Y.Z-rc.N`).

## Hard Rules

- **Version policy**: Continue releasing `1.x.x` versions; do not bump to `2.0.0` unless explicitly decided by the maintainer.
- **Version bump tool**: Always bump versions via `bash scripts/release.sh <X.Y.Z>` — never hand-edit `Cargo.toml` or `Cargo.lock` separately (both must stay in sync in the same commit, or `--locked` CI/release builds will fail).
- **Never tag or publish automatically**: `.github/workflows/release.yml` is triggered by pushing a `v*` tag and handles cross-platform builds, signing, notarization, minisign, GitHub Release creation, and Aliyun OSS mirroring. **Do not** run `git tag`, `git push origin v*`, `gh release create`, or manually upload/rename release assets. Always hand the exact push/CI/tag commands to the maintainer.

## Step-by-Step Procedure

### 1. Pre-flight Checks

1. Verify branch and working tree state:
   ```bash
   git status --short
   git branch --show-current
   git tag --sort=-v:refname | head -n 5
   ```
   - Ensure `Cargo.toml` and `Cargo.lock` are clean (`scripts/release.sh` requires this).
   - Validate `<X.Y.Z>` is valid SemVer without a `v` prefix (e.g., `1.2.0` or `1.2.0-rc.1`).
2. Review all commits since the previous release tag so no user-facing change or fix is missed:
   ```bash
   git log <prev_tag>..HEAD --stat
   ```
3. Check whether `THIRD-PARTY.md` is up to date if dependencies changed since `<prev_tag>`:
   ```bash
   python3 scripts/gen-third-party.py
   git diff --stat THIRD-PARTY.md
   ```

### 2. Update `CHANGELOG.md`

- Cut `## [Unreleased]` into `## [<X.Y.Z>] - YYYY-MM-DD`, leaving an empty `## [Unreleased]` section at the top.
- Reconcile every user-facing feature, change, and fix from `git log <prev_tag>..HEAD` under `### 新增`, `### 变更`, and `### 修复`.
- Add a `### 降级须知` section if any persistence format or backwards-compatibility behavior changed.

### 3. Author & Validate 7-Locale Release Notes

Multi-language release notes live under `release-notes/<X.Y.Z>/`. During release, `release.yml` invokes `scripts/ci/render-release-notes.py` to assemble them (English expanded by default; `zh-CN`, `zh-TW`, `ja`, `fr`, `de`, `es` folded with locale markers) for both GitHub Releases and the OSS mirror `latest.json` (used by GetCat's in-app Markdown release notes viewer).

1. Optionally generate drafts from `CHANGELOG.md` and `git log`:
   ```bash
   python3 scripts/gen-release-notes.py <X.Y.Z> --all-locales
   ```
2. Author or polish all 7 files with accurate, idiomatic copy matching `crates/getcat-app/locales/<locale>.yml` and `README.*.md`:
   - `release-notes/<X.Y.Z>/en.md` (**required**)
   - `release-notes/<X.Y.Z>/zh-CN.md`
   - `release-notes/<X.Y.Z>/zh-TW.md`
   - `release-notes/<X.Y.Z>/ja.md`
   - `release-notes/<X.Y.Z>/fr.md`
   - `release-notes/<X.Y.Z>/de.md`
   - `release-notes/<X.Y.Z>/es.md`
3. Remove all `<!-- TODO ... -->` markers and validate:
   ```bash
   python3 scripts/gen-release-notes.py --check <X.Y.Z>
   ```
   Confirm output shows `✅ release-notes/<X.Y.Z> 校验通过（已包含：en, zh-CN, zh-TW, ja, fr, de, es）`.

### 4. Bump Version & Run Full Local Verification

Run the official release preparation script:

```bash
bash scripts/release.sh <X.Y.Z>
```

This script automatically performs and verifies:
- Updates `[workspace.package].version` in `Cargo.toml`
- Runs `cargo update --workspace --offline` and verifies `Cargo.lock` changed **only** the 3 workspace crates (`getcat-core`, `getcat-app`, `getcat-cli`, exact 6-line diff)
- Runs `cargo metadata --locked --offline`
- Runs `cargo fmt --all -- --check`
- Runs `cargo clippy --workspace --all-targets --locked -- -D warnings`
- Raises `ulimit -n` to 4096 if needed on macOS and runs `cargo test --workspace --locked`
- Runs `python3 scripts/gen-release-notes.py --check <X.Y.Z>`

If anything fails, fix the issue (or revert with `git checkout -- Cargo.toml Cargo.lock` before re-running) and re-run until every check passes cleanly.

### 5. Commit Release Preparation

Stage `Cargo.toml`, `Cargo.lock`, `CHANGELOG.md`, `release-notes/<X.Y.Z>/` (and `THIRD-PARTY.md` if modified) into **one commit**, using an English Conventional Commit message with a clear summary body:

```bash
git add Cargo.toml Cargo.lock CHANGELOG.md release-notes/<X.Y.Z>
# Add THIRD-PARTY.md as well if it changed
git commit -m "release: prepare v<X.Y.Z>" -m "- Sync Cargo.toml and Cargo.lock workspace version to <X.Y.Z>
- Cut CHANGELOG.md section for <X.Y.Z>
- Add 7-locale release notes under release-notes/<X.Y.Z>/"
```

### 6. Hand Off to Maintainer

Report a concise summary of the commit and verification results, and provide the maintainer with the exact next commands:

```bash
# 1. Push main
git push origin main

# 2. (Optional) Trigger manual cross-platform CI to verify macOS / Linux / Windows
gh workflow run ci.yml -f platforms=all -f test=true --ref main

# 3. After CI is green, tag and push to trigger release.yml
git tag v<X.Y.Z> && git push origin v<X.Y.Z>
```

> If the maintainer decides to postpone the release before pushing, `git reset --hard HEAD~1` cleanly reverts the local release preparation commit.
