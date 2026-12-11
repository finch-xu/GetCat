#!/usr/bin/env python3
"""scripts/ci/render-release-notes.py、gen-release-notes.py 与 gen-oss-manifest.py 的单元测试。"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent.parent


def load_module(rel_path: str, name: str):
    spec = importlib.util.spec_from_file_location(name, REPO_ROOT / rel_path)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


render_mod = load_module("scripts/ci/render-release-notes.py", "render_release_notes")
gen_mod = load_module("scripts/gen-release-notes.py", "gen_release_notes")
manifest_mod = load_module("scripts/ci/gen-oss-manifest.py", "gen_oss_manifest")


class RenderReleaseNotesTests(unittest.TestCase):
    def test_renders_english_expanded_and_other_locales_folded_in_order(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            vdir = root / "release-notes" / "1.2.0"
            vdir.mkdir(parents=True)
            (vdir / "en.md").write_text("## English\n- Item A\n", encoding="utf-8")
            (vdir / "zh-CN.md").write_text("## 简体中文\n- 条目 A\n", encoding="utf-8")
            (vdir / "zh-TW.md").write_text("## 繁體中文\n- 條目 A\n", encoding="utf-8")
            (vdir / "ja.md").write_text("## 日本語\n- 項目 A\n", encoding="utf-8")
            (vdir / "fr.md").write_text("## Français\n- Point A\n", encoding="utf-8")
            (vdir / "de.md").write_text("## Deutsch\n- Punkt A\n", encoding="utf-8")
            (vdir / "es.md").write_text("## Español\n- Punto A\n", encoding="utf-8")

            out = render_mod.render_release_notes(
                tag="v1.2.0",
                notes_dir=root / "release-notes",
                changelog_path=root / "CHANGELOG.md",
                repo="finch-xu/GetCat",
                prev_tag="v1.1.0",
                auto_detect_prev_tag=False,
            )
            assert out is not None
            # 英文默认展开在顶部，不包在 <details> 里
            self.assertTrue(out.startswith("<!-- getcat-notes:en -->\n## English\n- Item A\n<!-- /getcat-notes:en -->"))
            # 折叠顺序：简体中文 -> 繁體中文 -> 日本語 -> Français -> Deutsch -> Español
            order = [
                "<summary>简体中文</summary>",
                "<summary>繁體中文</summary>",
                "<summary>日本語</summary>",
                "<summary>Français</summary>",
                "<summary>Deutsch</summary>",
                "<summary>Español</summary>",
            ]
            positions = [out.index(marker) for marker in order]
            self.assertEqual(positions, sorted(positions))
            # 每个语种都有成对的机器可读注释标记
            for locale in ("en", "zh-CN", "zh-TW", "ja", "fr", "de", "es"):
                self.assertIn(f"<!-- getcat-notes:{locale} -->", out)
                self.assertIn(f"<!-- /getcat-notes:{locale} -->", out)
            # 末尾对比链接
            self.assertIn("https://github.com/finch-xu/GetCat/compare/v1.1.0...v1.2.0", out)

    def test_skips_missing_optional_locales(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            vdir = root / "release-notes" / "1.2.0"
            vdir.mkdir(parents=True)
            (vdir / "en.md").write_text("English only\n", encoding="utf-8")
            (vdir / "zh-CN.md").write_text("简体中文\n", encoding="utf-8")

            out = render_mod.render_release_notes(
                tag="v1.2.0",
                notes_dir=root / "release-notes",
                changelog_path=root / "CHANGELOG.md",
                auto_detect_prev_tag=False,
            )
            assert out is not None
            self.assertIn("<summary>简体中文</summary>", out)
            self.assertNotIn("<summary>繁體中文</summary>", out)
            self.assertNotIn("<summary>日本語</summary>", out)
            self.assertNotIn("<summary>Français</summary>", out)
            self.assertNotIn("<summary>Deutsch</summary>", out)
            self.assertNotIn("<summary>Español</summary>", out)

    def test_missing_en_in_existing_version_dir_raises(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            vdir = root / "release-notes" / "1.2.0"
            vdir.mkdir(parents=True)
            (vdir / "zh-CN.md").write_text("仅中文\n", encoding="utf-8")

            with self.assertRaises(ValueError):
                render_mod.render_release_notes(
                    tag="v1.2.0",
                    notes_dir=root / "release-notes",
                    changelog_path=root / "CHANGELOG.md",
                    auto_detect_prev_tag=False,
                )

    def test_falls_back_to_changelog_when_version_dir_absent(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            changelog = root / "CHANGELOG.md"
            changelog.write_text(
                "# Changelog\n\n## [Unreleased]\n\n## [1.1.1] - 2026-12-05\n\n### 修复\n- 修复崩溃\n\n## [1.1.0] - 2026-12-03\n- 旧版\n",
                encoding="utf-8",
            )
            out = render_mod.render_release_notes(
                tag="v1.1.1",
                notes_dir=root / "release-notes",
                changelog_path=changelog,
                auto_detect_prev_tag=False,
            )
            assert out is not None
            self.assertIn("<!-- getcat-notes:zh-CN -->", out)
            self.assertIn("- 修复崩溃", out)
            self.assertNotIn("旧版", out)

    def test_allow_missing_writes_empty_file_and_exits_zero(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out_file = root / "out.md"
            rc = render_mod.main(
                [
                    "--tag",
                    "v9.9.9",
                    "--notes-dir",
                    str(root / "release-notes"),
                    "--changelog",
                    str(root / "CHANGELOG.md"),
                    "--no-compare",
                    "--allow-missing",
                    "--out",
                    str(out_file),
                ]
            )
            self.assertEqual(rc, 0)
            self.assertEqual(out_file.read_text(encoding="utf-8"), "")


class GenReleaseNotesCheckTests(unittest.TestCase):
    def test_check_rejects_leftover_todo_marker(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            vdir = root / "release-notes" / "1.2.0"
            vdir.mkdir(parents=True)
            (vdir / "en.md").write_text("## GetCat 1.2.0\n<!-- TODO: finish -->\n", encoding="utf-8")
            rc = gen_mod.check_version_dir("1.2.0", root / "release-notes", root / "CHANGELOG.md")
            self.assertEqual(rc, 1)

    def test_check_accepts_clean_notes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            vdir = root / "release-notes" / "1.2.0"
            vdir.mkdir(parents=True)
            (vdir / "en.md").write_text("## GetCat 1.2.0\n- Ready\n", encoding="utf-8")
            (vdir / "zh-CN.md").write_text("## GetCat 1.2.0\n- 完成\n", encoding="utf-8")
            rc = gen_mod.check_version_dir("1.2.0", root / "release-notes", root / "CHANGELOG.md")
            self.assertEqual(rc, 0)


class OssManifestNotesTests(unittest.TestCase):
    def test_embeds_notes_and_release_url_when_notes_file_provided(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "assets"
            assets_dir.mkdir()
            sums_lines = []
            for name, _, _, _ in manifest_mod.EXPECTED_ASSETS:
                payload = f"binary-{name}".encode("utf-8")
                (assets_dir / name).write_bytes(payload)
                (assets_dir / f"{name}.minisig").write_text("sig", encoding="utf-8")
                digest = hashlib.sha256(payload).hexdigest()
                sums_lines.append(f"{digest}  {name}")
            (assets_dir / "SHA256SUMS").write_text("\n".join(sums_lines) + "\n", encoding="utf-8")

            notes_file = root / "notes.md"
            notes_file.write_text("<!-- getcat-notes:en -->\nHello\n<!-- /getcat-notes:en -->\n", encoding="utf-8")
            out_json = root / "latest.json"

            # 临时替换 sys.argv 调用 main
            import sys
            old_argv = sys.argv
            try:
                sys.argv = [
                    "gen-oss-manifest.py",
                    "--tag",
                    "v1.2.0",
                    "--assets-dir",
                    str(assets_dir),
                    "--base-url",
                    "https://d.mirror.catonthe.top/GetCat",
                    "--notes-file",
                    str(notes_file),
                    "--out",
                    str(out_json),
                ]
                rc = manifest_mod.main()
            finally:
                sys.argv = old_argv

            self.assertEqual(rc, 0)
            data = json.loads(out_json.read_text(encoding="utf-8"))
            self.assertEqual(
                data["release_url"],
                "https://github.com/finch-xu/GetCat/releases/tag/v1.2.0",
            )
            self.assertEqual(
                data["notes_url"],
                "https://github.com/finch-xu/GetCat/releases/tag/v1.2.0",
            )
            self.assertEqual(
                data["notes"],
                "<!-- getcat-notes:en -->\nHello\n<!-- /getcat-notes:en -->",
            )


if __name__ == "__main__":
    unittest.main()
