#!/usr/bin/env python3
"""Unit tests for scripts/ci/check_guardrails.py.

Verifies every rule against synthetic positive/negative repositories as well as
against the live GetCat repository.
"""

from __future__ import annotations

import importlib.util
import tempfile
import unittest
from pathlib import Path


SCRIPT_PATH = Path(__file__).resolve().parent / "check_guardrails.py"
REPO_ROOT = Path(__file__).resolve().parents[2]

SPEC = importlib.util.spec_from_file_location("check_guardrails", SCRIPT_PATH)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


def write_file(root: Path, rel: str, content: str) -> Path:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    return path


class GuardrailsTests(unittest.TestCase):
    def test_live_repository_passes_all_rules(self) -> None:
        violations = MOD.run_all(REPO_ROOT)
        self.assertEqual(violations, [], "\n".join(violations))

    def test_derive_debug_secrets(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(
                root,
                "crates/getcat-core/src/bad.rs",
                """
#[derive(Debug, Clone)]
pub struct BadCreds {
    pub username: String,
    pub password: String,
}

#[derive(Clone)]
pub struct GoodCreds {
    pub password: String,
}

#[cfg(test)]
mod tests {
    #[derive(Debug)]
    struct TestOnly {
        password: String,
    }
}
""",
            )
            violations = MOD.check_derive_debug_secrets(root)
            self.assertEqual(len(violations), 1, violations)
            self.assertIn("BadCreds", violations[0])
            self.assertIn("password", violations[0])

    def test_all_cfg_unsafe_safety_doc(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(
                root,
                "crates/getcat-core/src/win.rs",
                """
#[cfg(windows)]
fn ok_win() {
    // SAFETY: valid FFI invariant.
    unsafe { do_win(); }
}

#[cfg(windows)]
fn bad_win() {
    unsafe { do_win(); }
}
""",
            )
            violations = MOD.check_all_cfg_unsafe_safety_doc(root)
            self.assertEqual(len(violations), 1, violations)
            self.assertIn("win.rs:10", violations[0])

    def test_no_new_unbounded_channel(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(
                root,
                "crates/getcat-core/src/workspace/watcher.rs",
                "fn ok() { let _ = tokio::sync::mpsc::unbounded_channel::<u8>(); }\n",
            )
            write_file(
                root,
                "crates/getcat-core/src/stream.rs",
                "fn bad() { let _ = tokio::sync::mpsc::unbounded_channel::<u8>(); }\n",
            )
            violations = MOD.check_no_new_unbounded_channel(root)
            self.assertEqual(len(violations), 1, violations)
            self.assertIn("stream.rs", violations[0])

    def test_security_and_persistence_apis(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(
                root,
                "crates/getcat-core/src/net.rs",
                "fn bad(b: Builder) { b.danger_accept_invalid_certs(true); }\n"
                "fn ok(b: Builder, skip: bool) { b.danger_accept_invalid_certs(skip); }\n",
            )
            write_file(
                root,
                "crates/getcat-cli/src/main.rs",
                "fn main() { let _ = Store::open(); }\n",
            )
            write_file(
                root,
                "crates/getcat-app/src/state/update.rs",
                "fn bad() { let _ = std::env::temp_dir(); }\n",
            )
            write_file(
                root,
                "crates/getcat-core/src/store/disk.rs",
                "fn bad(f: NamedTempFile) { let _ = f.persist(\"x\"); }\n",
            )
            write_file(
                root,
                "crates/getcat-core/src/workspace/git.rs",
                'fn bad() { let _ = ["add", "-A"]; let _ = ["commit", "-a", "-m", "x"]; }\n'
                'fn ok() { let _ = ["--literal-pathspecs", "add", "-A", "--", ".getcat"]; }\n',
            )
            write_file(
                root,
                "crates/getcat-app/src/state/desktop_entry.rs",
                "fn bad(p: &Path) -> bool { p.is_absolute() }\n",
            )
            violations = MOD.check_security_and_persistence_apis(root)
            self.assertEqual(len(violations), 7, violations)

    def test_bash32_non_ascii_var(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(
                root,
                "scripts/demo.sh",
                """#!/usr/bin/env bash
# comment $var（ignored）
echo "ok ${var}（braced）"
echo "bad $var（unbraced）"
echo 'single-quoted $var（ignored）'
""",
            )
            write_file(
                root,
                ".github/workflows/demo.yml",
                """name: Demo
permissions:
  contents: read
jobs:
  j:
    runs-on: ubuntu-latest
    steps:
      - name: Bad bash
        shell: bash
        run: |
          echo "bad $RELEASE_TAG（oops）"
          echo "good ${RELEASE_TAG}（ok）"
""",
            )
            violations = MOD.check_bash32_non_ascii_var(root)
            self.assertEqual(len(violations), 2, violations)

    def test_cargo_version_lock_sync(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(root, "Cargo.toml", '[workspace.package]\nversion = "1.9.0"\n')
            write_file(
                root,
                "Cargo.lock",
                """
[[package]]
name = "getcat-core"
version = "1.9.0"

[[package]]
name = "getcat-app"
version = "1.8.0"

[[package]]
name = "getcat-cli"
version = "1.9.0"
""",
            )
            violations = MOD.check_cargo_version_lock_sync(root)
            self.assertEqual(len(violations), 1, violations)
            self.assertIn("getcat-app", violations[0])

    def test_windows_packaging_wix_sync(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(
                root,
                "crates/getcat-app/resources/windows/GetCat.wxs",
                """<?xml version="1.0" encoding="UTF-8"?>
<!-- 中文注释允许 -->
<Wix>
  <Package Name="GetCat">
    <Property Id="ARPNOMODIFY" Value="1" />
    <Property Id="DUP" Value="1" />
    <Property Id="DUP" Value="2" />
    <Property Id="BAD" Value="中文" />
    <File Id="A" Source="$(var.PayloadDir)\\getcat.exe" />
  </Package>
</Wix>
""",
            )
            write_file(
                root,
                ".github/workflows/ci.yml",
                """jobs:
  test:
    steps:
      - name: Windows packaging
        shell: pwsh
        run: |
          foreach ($name in 'getcat.exe', 'extra.txt') { }
          wix build -d IconFile=(Resolve-Path 'a.ico')
""",
            )
            write_file(
                root,
                "scripts/package-windows.ps1",
                "Copy-Item -Destination (Join-Path $payloadDir 'getcat.exe')\n",
            )
            write_file(
                root,
                "crates/getcat-app/build.rs",
                'mod b { include!("src/brand.rs"); }\n',
            )
            write_file(
                root,
                "crates/getcat-app/src/brand.rs",
                "//! forbidden inner doc\npub const APP_NAME: &str = \"GetCat\";\n",
            )
            violations = MOD.check_windows_packaging_wix_sync(root)
            # Non-ASCII + ARPNOMODIFY + DUP + ci.yml payload mismatch + unquoted -d + //! in brand.rs
            self.assertEqual(len(violations), 6, violations)

    def test_locale_and_release_surface_sync(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(
                root,
                "crates/getcat-app/src/i18n.rs",
                'pub const EN: &str = "en";\npub const ZH_CN: &str = "zh-CN";\n'
                "pub const SUPPORTED_LOCALES: &[&str] = &[EN, ZH_CN];\n",
            )
            write_file(root, "crates/getcat-app/locales/en.yml", "_version: 1\n")
            write_file(
                root,
                "crates/getcat-app/resources/macos/Info.plist",
                """<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleLocalizations</key><array><string>en</string></array>
</dict></plist>
""",
            )
            write_file(root, "README.md", "# GetCat\n")
            write_file(root, "crates/getcat-app/build.rs", "fn main() {}\n")
            violations = MOD.check_locale_and_release_surface_sync(root)
            # Missing zh-CN.yml, missing zh-Hans in Info.plist, missing README.zh-CN.md, missing locales watch in build.rs
            self.assertEqual(len(violations), 4, violations)

    def test_workflow_and_test_hygiene(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(
                root,
                ".github/workflows/ci.yml",
                """name: CI
jobs:
  test:
    steps:
      - name: Clippy
        if: runner.os == 'macOS'
        run: cargo clippy --workspace --all-targets --locked -- -D warnings
""",
            )
            write_file(root, ".gitattributes", "*.rs text\n")
            write_file(
                root,
                "crates/getcat-app/src/bad_tests.rs",
                """
#[test]
fn bad_temp_and_colon_and_locale() {
    let p = std::env::temp_dir().join("bad:name.txt");
    rust_i18n::set_locale("zh-CN");
    let _ = Command::new("git");
}

#[test]
#[cfg(unix)]
fn unix_colon_is_allowed() {
    let p = Path::new("/tmp").join("ok:name.txt");
}
""",
            )
            violations = MOD.check_workflow_and_test_hygiene(root)
            # missing permissions + missing all-features clippy + macOS-only clippy +
            # missing gitattributes eol=lf + temp_dir() + Command::new("git") without autocrlf +
            # Windows-reserved `:` + set_locale without locale_test_lock
            self.assertEqual(len(violations), 8, violations)


if __name__ == "__main__":
    unittest.main()
