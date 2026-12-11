#!/usr/bin/env python3
"""生成或校验 release-notes/<X.Y.Z>/ 下的多语种更新说明草稿。

用法：
    python3 scripts/gen-release-notes.py 1.2.0                 # 从 CHANGELOG.md + git log 生成 en / zh-CN 草稿
    python3 scripts/gen-release-notes.py 1.2.0 --all-locales   # 同时创建 zh-TW / ja / fr / de / es 模板
    python3 scripts/gen-release-notes.py --check 1.2.0         # 校验发版说明是否完整、无残留 TODO

生成的草稿位于 `release-notes/<X.Y.Z>/`，审校或补齐其余语种后随版本提交入仓库；
打 tag 时 `release.yml` 会调用 `scripts/ci/render-release-notes.py` 将其自动拼装并填入
GitHub Release 页面与阿里云 OSS 镜像的 `latest.json`。
"""

from __future__ import annotations

import argparse
import importlib.util
import re
import subprocess
import sys
from pathlib import Path

SEMVER_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$")
COMMIT_RE = re.compile(r"^(?P<type>[a-z]+)(?:\((?P<scope>[^)]+)\))?!?:\s*(?P<desc>.+)$")
TODO_MARKER = "<!-- TODO"

REPO_ROOT = Path(__file__).resolve().parent.parent


def _load_renderer():
    spec = importlib.util.spec_from_file_location(
        "render_release_notes", REPO_ROOT / "scripts" / "ci" / "render-release-notes.py"
    )
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def collect_commits(prev_tag: str | None, repo_root: Path) -> dict[str, list[str]]:
    """按 Conventional Commits 收集上一 tag 以来面向用户的提交摘要。"""
    rev_range = f"{prev_tag}..HEAD" if prev_tag else "HEAD"
    try:
        proc = subprocess.run(
            ["git", "log", rev_range, "--no-merges", "--pretty=format:%s"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=True,
        )
    except (subprocess.CalledProcessError, FileNotFoundError):
        return {}

    groups: dict[str, list[str]] = {"feat": [], "fix": [], "other": []}
    for raw in proc.stdout.splitlines():
        line = raw.strip()
        if not line or line.startswith("release "):
            continue
        m = COMMIT_RE.match(line)
        if not m:
            continue
        ctype = m.group("type")
        desc = m.group("desc").strip()
        if ctype == "feat":
            groups["feat"].append(desc)
        elif ctype == "fix":
            groups["fix"].append(desc)
        elif ctype in ("perf", "refactor"):
            groups["other"].append(desc)
    return groups


def format_zh_draft(version: str, changelog_section: str | None, commits: dict[str, list[str]]) -> str:
    if changelog_section:
        return f"## GetCat {version}\n\n{changelog_section}\n"

    lines = [f"## GetCat {version}", "", "<!-- TODO: 润色为面向用户的更新说明 -->", ""]
    if commits.get("feat"):
        lines.append("### ✨ 新增")
        lines.extend(f"- {item}" for item in commits["feat"])
        lines.append("")
    if commits.get("fix"):
        lines.append("### 🔧 修复")
        lines.extend(f"- {item}" for item in commits["fix"])
        lines.append("")
    if commits.get("other"):
        lines.append("### ♻️ 改进")
        lines.extend(f"- {item}" for item in commits["other"])
        lines.append("")
    if len(lines) == 4:
        lines.extend(["### ✨ 新增", "- （待补充）", ""])
    return "\n".join(lines)


def format_en_draft(version: str, zh_body: str) -> str:
    source_comment = "\n".join(f"  {line}" if line else "" for line in zh_body.strip().splitlines())
    return (
        f"## GetCat {version}\n\n"
        f"<!-- TODO: translate and polish into English release notes -->\n\n"
        f"### ✨ Highlights\n"
        f"- ...\n\n"
        f"### 🔧 Improvements & fixes\n"
        f"- ...\n\n"
        f"<!-- Source draft (zh-CN):\n{source_comment}\n-->\n"
    )


def format_locale_stub(version: str, locale: str) -> str:
    titles = {
        "zh-TW": (f"## GetCat {version}", "### ✨ 亮點", "### 🔧 改進與修復"),
        "ja": (f"## GetCat {version}", "### ✨ 主な新機能", "### 🔧 改善・修正"),
        "fr": (f"## GetCat {version}", "### ✨ Nouveautés", "### 🔧 Améliorations et corrections"),
        "de": (f"## GetCat {version}", "### ✨ Neuheiten", "### 🔧 Verbesserungen & Fehlerbehebungen"),
        "es": (f"## GetCat {version}", "### ✨ Novedades", "### 🔧 Mejoras y correcciones"),
    }
    h2, h_new, h_fix = titles[locale]
    return (
        f"{h2}\n\n"
        f"<!-- TODO: translate from en.md / zh-CN.md into {locale} -->\n\n"
        f"{h_new}\n- ...\n\n"
        f"{h_fix}\n- ...\n"
    )


def check_version_dir(version: str, notes_dir: Path, changelog: Path) -> int:
    renderer = _load_renderer()
    version_dir = notes_dir / version
    if not version_dir.is_dir():
        print(f"错误：目录 {version_dir} 不存在", file=sys.stderr)
        return 1

    errors: list[str] = []
    present: list[str] = []

    for locale in renderer.ALL_LOCALES:
        path = version_dir / f"{locale}.md"
        if not path.is_file():
            if locale == renderer.PRIMARY_LOCALE:
                errors.append(f"缺少必填文件 {path}")
            continue
        text = path.read_text(encoding="utf-8")
        if not text.strip():
            errors.append(f"{path} 内容为空")
            continue
        if TODO_MARKER in text:
            errors.append(f"{path} 仍含未完成的 {TODO_MARKER} 占位注释")
        present.append(locale)

    try:
        renderer.render_release_notes(
            tag=f"v{version}",
            notes_dir=notes_dir,
            changelog_path=changelog,
            auto_detect_prev_tag=False,
        )
    except ValueError as err:
        errors.append(str(err))

    if errors:
        for e in errors:
            print(f"错误：{e}", file=sys.stderr)
        return 1

    missing_optional = [c for c in renderer.ALL_LOCALES if c not in present]
    print(f"✅ release-notes/{version} 校验通过（已包含：{', '.join(present)}）")
    if missing_optional:
        print(f"提示：尚未提供以下可选语种（GitHub 与应用内将自动跳过或回退英文）：{', '.join(missing_optional)}")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="生成或校验多语种 Release Notes 草稿")
    ap.add_argument("version", help="版本号，如 1.2.0（可带 v 前缀）")
    ap.add_argument("--check", action="store_true", help="只校验，不写文件")
    ap.add_argument("--all-locales", action="store_true", help="同时生成 zh-TW / ja / fr / de / es 占位草稿")
    ap.add_argument("--force", action="store_true", help="覆盖已存在的草稿文件")
    ap.add_argument("--prev-tag", default=None, help="手动指定上一版本 tag")
    ap.add_argument("--notes-dir", type=Path, default=REPO_ROOT / "release-notes")
    ap.add_argument("--changelog", type=Path, default=REPO_ROOT / "CHANGELOG.md")
    args = ap.parse_args(argv)

    version = args.version.removeprefix("v")
    if not SEMVER_RE.match(version):
        print(f'错误：版本号 "{args.version}" 不合法，应形如 1.2.0 或 1.2.0-rc.1', file=sys.stderr)
        return 1

    if args.check:
        return check_version_dir(version, args.notes_dir, args.changelog)

    renderer = _load_renderer()
    prev_tag = args.prev_tag or renderer.detect_prev_tag(f"v{version}", REPO_ROOT)
    changelog_section = (
        renderer.extract_changelog_section(args.changelog, version)
        or renderer.extract_changelog_section(args.changelog, "Unreleased")
    )
    commits = collect_commits(prev_tag, REPO_ROOT)

    version_dir = args.notes_dir / version
    version_dir.mkdir(parents=True, exist_ok=True)

    zh_draft = format_zh_draft(version, changelog_section, commits)
    files: dict[str, str] = {
        "zh-CN.md": zh_draft,
        "en.md": format_en_draft(version, zh_draft),
    }
    if args.all_locales:
        for locale in ("zh-TW", "ja", "fr", "de", "es"):
            files[f"{locale}.md"] = format_locale_stub(version, locale)

    created: list[Path] = []
    skipped: list[Path] = []
    for name, content in files.items():
        target = version_dir / name
        if target.exists() and not args.force:
            skipped.append(target)
            continue
        target.write_text(content, encoding="utf-8")
        created.append(target)

    if created:
        print("已生成草稿：")
        for p in created:
            print(f"  - {p.relative_to(REPO_ROOT) if p.is_relative_to(REPO_ROOT) else p}")
    if skipped:
        print("已存在，跳过（传 --force 可覆盖）：")
        for p in skipped:
            print(f"  - {p.relative_to(REPO_ROOT) if p.is_relative_to(REPO_ROOT) else p}")
    print(f"\n审校并补齐多语后运行校验：\n  python3 scripts/gen-release-notes.py --check {version}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
