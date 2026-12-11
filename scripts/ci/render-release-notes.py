#!/usr/bin/env python3
"""将 release-notes/<X.Y.Z>/ 下的多语种更新说明拼装成 GitHub Release 正文。

排版约定：
  - 英文（en.md）默认直接展开在最上方；
  - 其余语种按 简体中文 → 繁體中文 → 日本語 → Français → Deutsch → Español 顺序以 <details> 折叠；
  - 每段正文用 `<!-- getcat-notes:<locale> -->` / `<!-- /getcat-notes:<locale> -->`
    包裹（GitHub 页面上不可见），供 GetCat 客户端与 OSS 镜像 `latest.json` 精准按界面语言提取；
  - 末尾自动附带与上一版本 tag 的 Full Changelog 对比链接。

兜底策略：
  - 若 `release-notes/<X.Y.Z>/` 目录存在，则 `en.md` 必须存在且非空，否则报错退出；
  - 若该目录不存在（例如紧急补丁版），尝试从 CHANGELOG.md 提取 `## [X.Y.Z]`；
  - 若仍无条目：带 `--allow-missing` 时写出空文件并退出 0（交由 release.yml 回退到
    `gh release create --generate-notes`），不带时报错退出 1。

用法：
    python3 scripts/ci/render-release-notes.py --tag v1.2.0 --out release-notes.md
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

PRIMARY_LOCALE = "en"
FOLDED_LOCALES: list[tuple[str, str]] = [
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁體中文"),
    ("ja", "日本語"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("es", "Español"),
]
ALL_LOCALES = [PRIMARY_LOCALE] + [code for code, _ in FOLDED_LOCALES]


def wrap_locale(locale: str, body: str) -> str:
    return f"<!-- getcat-notes:{locale} -->\n{body.strip()}\n<!-- /getcat-notes:{locale} -->"


def extract_changelog_section(changelog_path: Path, version: str) -> str | None:
    """从 Keep a Changelog 格式的文件中提取 `## [<version>]` 章节正文。"""
    if not changelog_path.is_file():
        return None
    lines = changelog_path.read_text(encoding="utf-8").splitlines()
    heading_re = re.compile(rf"^##\s+\[{re.escape(version)}\](?:\s|$)")
    collecting = False
    collected: list[str] = []
    for line in lines:
        if collecting:
            if line.startswith("## "):
                break
            collected.append(line)
        elif heading_re.match(line):
            collecting = True
    body = "\n".join(collected).strip()
    return body or None


def detect_prev_tag(current_tag: str, repo_root: Path) -> str | None:
    """按版本号倒序找到紧邻 `current_tag` 之前的发布 tag；正式版跳过 prerelease。"""
    try:
        proc = subprocess.run(
            ["git", "tag", "--sort=-v:refname", "--list", "v*"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=True,
        )
    except (subprocess.CalledProcessError, FileNotFoundError):
        return None

    tags = [t.strip() for t in proc.stdout.splitlines() if t.strip()]
    is_prerelease = "-" in current_tag

    if current_tag in tags:
        candidates = tags[tags.index(current_tag) + 1 :]
    else:
        candidates = tags

    for tag in candidates:
        if not is_prerelease and "-" in tag:
            continue
        return tag
    return None


def render_from_version_dir(version_dir: Path) -> str:
    """从 `release-notes/<X.Y.Z>/` 拼装多语种 Markdown。"""
    en_file = version_dir / f"{PRIMARY_LOCALE}.md"
    if not en_file.is_file():
        raise ValueError(f"{version_dir} 缺少必填的英文说明 {en_file.name}")
    en_body = en_file.read_text(encoding="utf-8").strip()
    if not en_body:
        raise ValueError(f"{en_file} 内容为空")

    blocks = [wrap_locale(PRIMARY_LOCALE, en_body)]

    for code, summary in FOLDED_LOCALES:
        path = version_dir / f"{code}.md"
        if not path.is_file():
            continue
        body = path.read_text(encoding="utf-8").strip()
        if not body:
            continue
        wrapped = wrap_locale(code, body)
        blocks.append(f"<details>\n<summary>{summary}</summary>\n\n{wrapped}\n\n</details>")

    return "\n\n".join(blocks)


def render_release_notes(
    tag: str,
    notes_dir: Path,
    changelog_path: Path,
    repo: str | None = "finch-xu/GetCat",
    prev_tag: str | None = None,
    auto_detect_prev_tag: bool = True,
    repo_root: Path | None = None,
) -> str | None:
    version = tag.removeprefix("v")
    version_dir = notes_dir / version

    if version_dir.is_dir():
        content = render_from_version_dir(version_dir)
    else:
        section = extract_changelog_section(changelog_path, version)
        if section is None:
            return None
        # CHANGELOG.md 以简体中文维护，打上 zh-CN 标记供客户端识别
        content = wrap_locale("zh-CN", section)

    resolved_prev = prev_tag
    if resolved_prev is None and auto_detect_prev_tag:
        resolved_prev = detect_prev_tag(tag, repo_root or Path.cwd())

    if resolved_prev and repo:
        content += f"\n\n---\n**Full Changelog**: https://github.com/{repo}/compare/{resolved_prev}...{tag}"

    return content + "\n"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="拼装多语种 GitHub Release Notes")
    ap.add_argument("--tag", required=True, help="发布 tag，如 v1.2.0")
    ap.add_argument("--notes-dir", type=Path, default=Path("release-notes"))
    ap.add_argument("--changelog", type=Path, default=Path("CHANGELOG.md"))
    ap.add_argument("--repo", default="finch-xu/GetCat", help="owner/repo，用于生成对比链接")
    ap.add_argument("--prev-tag", default=None, help="显式指定上一版本 tag（默认自动探测）")
    ap.add_argument("--no-compare", action="store_true", help="不附加 Full Changelog 对比链接")
    ap.add_argument("--allow-missing", action="store_true", help="无对应说明时写出空文件并返回 0")
    ap.add_argument("--out", required=True, type=Path, help="输出 Markdown 文件路径")
    args = ap.parse_args(argv)

    try:
        rendered = render_release_notes(
            tag=args.tag,
            notes_dir=args.notes_dir,
            changelog_path=args.changelog,
            repo=None if args.no_compare else args.repo,
            prev_tag=args.prev_tag,
            auto_detect_prev_tag=not args.no_compare,
        )
    except ValueError as err:
        print(f"错误：{err}", file=sys.stderr)
        return 1

    if rendered is None:
        if args.allow_missing:
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text("", encoding="utf-8")
            print(f"未找到 {args.tag} 的更新说明，已写出空文件供流水线回退到自动生成。")
            return 0
        print(
            f"错误：未找到 {args.notes_dir / args.tag.removeprefix('v')}，"
            f"且 {args.changelog} 中也没有 [{args.tag.removeprefix('v')}] 章节。",
            file=sys.stderr,
        )
        return 1

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(rendered, encoding="utf-8")
    print(f"已生成 {args.out}（{len(rendered.encode('utf-8'))} 字节）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
