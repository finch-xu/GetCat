#!/usr/bin/env python3
"""Cross-platform static guardrails for GetCat.

Enforces structural, security, persistence, packaging, locale, and test-hygiene
invariants derived from historical regressions and CI failures. Uses Python 3
stdlib only so it runs identically on macOS, Linux, and Windows.
"""

from __future__ import annotations

import argparse
import plistlib
import re
import sys
import tomllib
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import Callable


RuleFn = Callable[[Path], list[str]]

SENSITIVE_FIELD_NAMES = (
    "password",
    "passphrase",
    "secret_key",
    "secret_access_key",
    "client_secret",
    "access_token",
    "refresh_token",
    "id_token",
    "session_token",
    "private_key",
    "signing_key",
    "credential",
    "api_key",
)

SENSITIVE_FIELD_RE = re.compile(
    r"\b(" + "|".join(SENSITIVE_FIELD_NAMES) + r")\s*:"
)

UNBOUNDED_CHANNEL_ALLOWLIST = frozenset(
    {
        "crates/getcat-core/src/workspace/watcher.rs",
        "crates/getcat-app/src/state/stun_turn.rs",
        "crates/getcat-app/src/state/runner.rs",
    }
)

CLI_FORBIDDEN_APIS = (
    "Store::open",
    "load_all(",
    "DataLocation::resolve",
    "DataLocation::select",
    "DataLocation::reset",
    "Layout::ensure",
)

TEMP_DIR_ALLOWLIST = frozenset(
    {
        "crates/getcat-core/src/body/spill.rs",
        "crates/getcat-app/src/state/update.rs",
    }
)

WINDOWS_RESERVED_CHARS = set('<>:"|?*')


def rel_posix(path: Path, root: Path) -> str:
    return path.relative_to(root).as_posix()


def strip_rust_comments(src: str) -> str:
    """Strip Rust // and /* */ comments while preserving string literals and line count."""
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        ch = src[i]
        # Raw strings r#"..."#
        if ch in ("r", "b") and (
            (ch == "r" and i + 1 < n and src[i + 1] in ('"', "#"))
            or (
                ch == "b"
                and i + 2 < n
                and src[i + 1] == "r"
                and src[i + 2] in ('"', "#")
            )
        ):
            start = i
            if ch == "b":
                i += 2
            else:
                i += 1
            hashes = 0
            while i < n and src[i] == "#":
                hashes += 1
                i += 1
            if i < n and src[i] == '"':
                i += 1
                closing = '"' + "#" * hashes
                end_idx = src.find(closing, i)
                if end_idx == -1:
                    out.append(src[start:])
                    break
                i = end_idx + len(closing)
                out.append(src[start:i])
                continue
            out.append(src[start:i])
            continue
        # Normal string literal
        if ch == '"':
            start = i
            i += 1
            while i < n:
                if src[i] == "\\":
                    i += 2
                    continue
                if src[i] == '"':
                    i += 1
                    break
                i += 1
            out.append(src[start:i])
            continue
        # Char literal (avoid confusing lifetimes like 'static)
        if ch == "'" and i + 1 < n:
            if src[i + 1] == "\\" and i + 3 < n:
                # e.g. '\n', '\'', '\x7f', '\u{...}'
                end_c = src.find("'", i + 2)
                if end_c != -1 and end_c - i <= 12:
                    out.append(src[i : end_c + 1])
                    i = end_c + 1
                    continue
            elif i + 2 < n and src[i + 2] == "'":
                out.append(src[i : i + 3])
                i += 3
                continue
        # Line comment
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            while i < n and src[i] != "\n":
                out.append(" ")
                i += 1
            continue
        # Nested block comment
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            depth = 1
            out.append("  ")
            i += 2
            while i < n and depth > 0:
                if src[i] == "/" and i + 1 < n and src[i + 1] == "*":
                    depth += 1
                    out.append("  ")
                    i += 2
                elif src[i] == "*" and i + 1 < n and src[i + 1] == "/":
                    depth -= 1
                    out.append("  ")
                    i += 2
                elif src[i] == "\n":
                    out.append("\n")
                    i += 1
                else:
                    out.append(" ")
                    i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def mask_rust_strings(cleaned: str) -> str:
    """Replace Rust string and char literal interiors 1-for-1 with spaces (preserving offsets and line counts)."""
    out = list(cleaned)
    i = 0
    n = len(cleaned)
    while i < n:
        ch = cleaned[i]
        if (ch == "r" and i + 1 < n and cleaned[i + 1] in ('"', "#")) or (
            ch == "b"
            and i + 2 < n
            and cleaned[i + 1] == "r"
            and cleaned[i + 2] in ('"', "#")
        ):
            i += 2 if ch == "b" else 1
            hashes = 0
            while i < n and cleaned[i] == "#":
                hashes += 1
                i += 1
            if i < n and cleaned[i] == '"':
                i += 1
                closing = '"' + "#" * hashes
                end_idx = cleaned.find(closing, i)
                end_body = n if end_idx == -1 else end_idx
                for k in range(i, end_body):
                    if out[k] != "\n":
                        out[k] = " "
                if end_idx == -1:
                    break
                i = end_idx + len(closing)
                continue
            continue
        if ch == '"':
            i += 1
            while i < n:
                if cleaned[i] == "\\":
                    if out[i] != "\n":
                        out[i] = " "
                    if i + 1 < n and out[i + 1] != "\n":
                        out[i + 1] = " "
                    i += 2
                    continue
                if cleaned[i] == '"':
                    i += 1
                    break
                if out[i] != "\n":
                    out[i] = " "
                i += 1
            continue
        if ch == "'" and i + 1 < n:
            if cleaned[i + 1] == "\\" and i + 3 < n:
                end_c = cleaned.find("'", i + 2)
                if end_c != -1 and end_c - i <= 12:
                    for k in range(i + 1, end_c):
                        if out[k] != "\n":
                            out[k] = " "
                    i = end_c + 1
                    continue
            elif i + 2 < n and cleaned[i + 2] == "'":
                if out[i + 1] != "\n":
                    out[i + 1] = " "
                i += 3
                continue
        i += 1
    return "".join(out)


def find_matching_brace(text: str, open_idx: int) -> int | None:
    """Find the index of the matching '}' for '{' at open_idx in comment-stripped Rust."""
    masked = mask_rust_strings(text)
    depth = 0
    for i in range(open_idx, len(masked)):
        ch = masked[i]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return i
    return None


def find_matching_delim(text: str, open_idx: int, open_ch: str, close_ch: str) -> int | None:
    depth = 0
    in_str = False
    i = open_idx
    n = len(text)
    while i < n:
        ch = text[i]
        if in_str:
            if ch == "\\":
                i += 2
                continue
            if ch == '"':
                in_str = False
            i += 1
            continue
        if ch == '"':
            in_str = True
            i += 1
            continue
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return i
        i += 1
    return None


def split_rust_non_test_and_test(raw: str, path: Path) -> tuple[str, str]:
    """Split a Rust source file into comment-stripped (non_test, test) slices.

    Preserves line numbers by blanking out excluded spans with newlines/spaces.
    """
    cleaned = strip_rust_comments(raw)
    name = path.name
    parts = path.parts
    is_whole_test_file = (
        name == "tests.rs"
        or name.endswith("_tests.rs")
        or "tests" in parts
    )
    if is_whole_test_file:
        blank = "".join("\n" if c == "\n" else " " for c in cleaned)
        return blank, cleaned

    # Identify all `#[cfg(test)]` blocks (modules or functions).
    masked = mask_rust_strings(cleaned)
    test_spans: list[tuple[int, int]] = []
    for m in re.finditer(r"#\[\s*cfg\s*\(\s*test\s*\)\s*\]", masked):
        start = m.start()
        # Look ahead past whitespace/attributes for the item body `{ ... }` or `;`
        pos = m.end()
        n = len(masked)
        while pos < n:
            ch = masked[pos]
            if ch == "{":
                end = find_matching_brace(cleaned, pos)
                if end is not None:
                    test_spans.append((start, end + 1))
                break
            if ch == ";":
                test_spans.append((start, pos + 1))
                break
            pos += 1

    if not test_spans:
        blank = "".join("\n" if c == "\n" else " " for c in cleaned)
        return cleaned, blank

    # Merge overlapping spans
    test_spans.sort()
    merged: list[tuple[int, int]] = []
    for s, e in test_spans:
        if merged and s <= merged[-1][1]:
            merged[-1] = (merged[-1][0], max(merged[-1][1], e))
        else:
            merged.append((s, e))

    non_test_chars = list(cleaned)
    test_chars = ["\n" if c == "\n" else " " for c in cleaned]
    for s, e in merged:
        for i in range(s, e):
            test_chars[i] = cleaned[i]
            if non_test_chars[i] != "\n":
                non_test_chars[i] = " "
    return "".join(non_test_chars), "".join(test_chars)


def line_number(text: str, pos: int) -> int:
    return text.count("\n", 0, pos) + 1


def iter_rust_files(root: Path) -> list[Path]:
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        return []
    return sorted(crates_dir.rglob("*.rs"))


# ---------------------------------------------------------------------------
# Rule 1: derive-debug-secrets
# ---------------------------------------------------------------------------


def check_derive_debug_secrets(root: Path) -> list[str]:
    violations: list[str] = []
    attr_re = re.compile(r"#\[derive\(([^)]*)\)\]")
    item_re = re.compile(
        r"^\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?(struct|enum)\s+([A-Za-z_][A-Za-z0-9_]*)[^{;]*\{"
    )

    for path in iter_rust_files(root):
        raw = path.read_text(encoding="utf-8")
        non_test, _ = split_rust_non_test_and_test(raw, path)
        for m in attr_re.finditer(non_test):
            derives = m.group(1)
            if not re.search(r"\bDebug\b", derives):
                continue
            rest = non_test[m.end() :]
            im = item_re.match(rest)
            if not im:
                continue
            kind, name = im.group(1), im.group(2)
            brace_open = m.end() + im.end() - 1
            brace_close = find_matching_brace(non_test, brace_open)
            if brace_close is None:
                continue
            body = non_test[brace_open + 1 : brace_close]
            matched_fields = sorted(set(SENSITIVE_FIELD_RE.findall(body)))
            if matched_fields:
                ln = line_number(non_test, m.start())
                violations.append(
                    f"[derive-debug-secrets] {rel_posix(path, root)}:{ln}: "
                    f"{kind} `{name}` derives Debug while holding sensitive field(s): "
                    f"{', '.join(matched_fields)}"
                )
            elif (
                kind == "struct"
                and name == "Variable"
                and re.search(r"\bsecret\s*:\s*bool\b", body)
                and re.search(r"\bvalue\s*:\s*String\b", body)
            ):
                ln = line_number(non_test, m.start())
                violations.append(
                    f"[derive-debug-secrets] {rel_posix(path, root)}:{ln}: "
                    "struct `Variable` derives Debug while holding conditional secret `value`"
                )
    return violations


# ---------------------------------------------------------------------------
# Rule 2: all-cfg-unsafe-safety-doc
# ---------------------------------------------------------------------------


def check_all_cfg_unsafe_safety_doc(root: Path) -> list[str]:
    violations: list[str] = []
    unsafe_re = re.compile(r"\bunsafe\s*(?:\{|extern\b|impl\b)")

    for path in iter_rust_files(root):
        raw = path.read_text(encoding="utf-8")
        non_test, _ = split_rust_non_test_and_test(raw, path)
        masked = mask_rust_strings(non_test)
        raw_lines = raw.splitlines()
        masked_lines = masked.splitlines()
        for m in unsafe_re.finditer(masked):
            ln = line_number(masked, m.start())
            # Inspect the unsafe line itself, then walk backwards up to 7 lines without
            # crossing blank lines or statement/block terminators (`;` or `}`).
            found = "// SAFETY:" in raw_lines[ln - 1]
            j = ln - 2
            while not found and j >= max(0, ln - 8):
                s = raw_lines[j].strip()
                if "// SAFETY:" in s:
                    found = True
                    break
                code_s = masked_lines[j].strip() if j < len(masked_lines) else ""
                if not s or code_s.endswith(";") or code_s.endswith("}"):
                    break
                j -= 1
            if not found:
                violations.append(
                    f"[all-cfg-unsafe-safety-doc] {rel_posix(path, root)}:{ln}: "
                    "`unsafe` block/extern/impl missing preceding `// SAFETY:` comment"
                )
    return violations


# ---------------------------------------------------------------------------
# Rule 3: no-new-unbounded-channel
# ---------------------------------------------------------------------------


def check_no_new_unbounded_channel(root: Path) -> list[str]:
    violations: list[str] = []
    pattern = re.compile(r"\bunbounded_channel\b")

    for path in iter_rust_files(root):
        rel = rel_posix(path, root)
        if rel in UNBOUNDED_CHANNEL_ALLOWLIST:
            continue
        raw = path.read_text(encoding="utf-8")
        non_test, _ = split_rust_non_test_and_test(raw, path)
        masked = mask_rust_strings(non_test)
        for m in pattern.finditer(masked):
            ln = line_number(masked, m.start())
            violations.append(
                f"[no-new-unbounded-channel] {rel}:{ln}: "
                "use a bounded channel with backpressure/drop policy instead of `unbounded_channel`"
            )
    return violations


# ---------------------------------------------------------------------------
# Rule 4: security-and-persistence-apis
# ---------------------------------------------------------------------------


def check_security_and_persistence_apis(root: Path) -> list[str]:
    violations: list[str] = []
    danger_re = re.compile(r"\bdanger_accept_invalid_certs\s*\(\s*true\s*\)")

    for path in iter_rust_files(root):
        rel = rel_posix(path, root)
        raw = path.read_text(encoding="utf-8")
        non_test, _ = split_rust_non_test_and_test(raw, path)
        masked = mask_rust_strings(non_test)

        # 1. Hardcoded `danger_accept_invalid_certs(true)` in production code
        for m in danger_re.finditer(masked):
            ln = line_number(masked, m.start())
            violations.append(
                f"[security-and-persistence-apis] {rel}:{ln}: "
                "hardcoded `danger_accept_invalid_certs(true)` is forbidden outside tests"
            )

        # 2. Mutating data-dir APIs in getcat-cli
        if rel.startswith("crates/getcat-cli/src/"):
            for api in CLI_FORBIDDEN_APIS:
                idx = 0
                while True:
                    pos = masked.find(api, idx)
                    if pos == -1:
                        break
                    ln = line_number(masked, pos)
                    violations.append(
                        f"[security-and-persistence-apis] {rel}:{ln}: "
                        f"read-only CLI must not call mutating data-dir API `{api}`"
                    )
                    idx = pos + len(api)

        # 3. `temp_dir()` in update.rs (must use private data-dir staging)
        if rel == "crates/getcat-app/src/state/update.rs":
            for m in re.finditer(r"\btemp_dir\s*\(\s*\)", masked):
                ln = line_number(masked, m.start())
                violations.append(
                    f"[security-and-persistence-apis] {rel}:{ln}: "
                    "updater must use a private data-dir staging directory, not `temp_dir()`"
                )

        # 4. `NamedTempFile::persist(` or `.persist(` (other than `persist_noclobber`) in disk.rs
        if rel == "crates/getcat-core/src/store/disk.rs":
            for m in re.finditer(r"(?:NamedTempFile::|\.)persist\s*\(", masked):
                ln = line_number(masked, m.start())
                violations.append(
                    f"[security-and-persistence-apis] {rel}:{ln}: "
                    "avoid `NamedTempFile::persist` in disk.rs (fails on Windows when target is open)"
                )

        # 5. Unscoped `git add -A` / `git add --all` or `git commit -a` in git.rs
        if rel == "crates/getcat-core/src/workspace/git.rs":
            # Scan array/vec literals in non_test for unscoped add/commit flags
            for m in re.finditer(r"\[([^\[\]]*)\]", non_test):
                inner = m.group(1)
                if '"add"' in inner and ('"-A"' in inner or '"--all"' in inner):
                    if '"--"' not in inner:
                        ln = line_number(non_test, m.start())
                        violations.append(
                            f"[security-and-persistence-apis] {rel}:{ln}: "
                            "`git add -A/--all` must be scoped with `\"--\"` and a workspace pathspec"
                        )
                if '"commit"' in inner and ('"-a"' in inner or '"--all"' in inner):
                    ln = line_number(non_test, m.start())
                    violations.append(
                        f"[security-and-persistence-apis] {rel}:{ln}: "
                        "unscoped `git commit -a/--all` is forbidden in workspace git ops"
                    )

        # 6. `Path::is_absolute` in desktop_entry.rs (XDG requires POSIX `/` prefix check)
        if rel == "crates/getcat-app/src/state/desktop_entry.rs":
            for m in re.finditer(r"\.is_absolute\s*\(", masked):
                ln = line_number(masked, m.start())
                violations.append(
                    f"[security-and-persistence-apis] {rel}:{ln}: "
                    "use POSIX `/` prefix check instead of `Path::is_absolute` in desktop_entry.rs"
                )

    return violations


# ---------------------------------------------------------------------------
# Rule 5: bash32-non-ascii-var
# ---------------------------------------------------------------------------


def _scan_bash_text(text: str, label: str, start_line: int = 1) -> list[str]:
    violations: list[str] = []
    # Match unbraced `$VAR` immediately followed by a non-ASCII char (ord >= 0x80).
    pattern = re.compile(r"(?<!\\)\$([A-Za-z_][A-Za-z0-9_]*)([^\x00-\x7f])")
    for offset, line in enumerate(text.splitlines()):
        stripped = line.lstrip()
        if stripped.startswith("#"):
            continue
        # Strip trailing unquoted `#` comments only when preceded by whitespace and not inside quotes
        code_part = line
        for m in pattern.finditer(code_part):
            # Ignore if inside single quotes by counting unescaped single quotes before match
            prefix = code_part[: m.start()]
            if prefix.count("'") % 2 == 1:
                continue
            var, ch = m.group(1), m.group(2)
            violations.append(
                f"[bash32-non-ascii-var] {label}:{start_line + offset}: "
                f"unbraced `${var}` immediately before non-ASCII `{ch}` fails on macOS bash 3.2 "
                f"(use `${{{var}}}{ch}`)"
            )
    return violations


def _extract_workflow_run_blocks(yml_text: str, target_shells: set[str]) -> list[tuple[int, str]]:
    """Extract (start_line, script_body) pairs for steps with matching `shell:` (or default bash)."""
    lines = yml_text.splitlines()
    blocks: list[tuple[int, str]] = []
    current_shell = "bash"
    i = 0
    n = len(lines)
    while i < n:
        line = lines[i]
        stripped = line.lstrip()
        indent = len(line) - len(stripped)

        if stripped.startswith("- ") and ("name:" in stripped or "uses:" in stripped or "run:" in stripped or "id:" in stripped):
            current_shell = "bash"

        shell_m = re.match(r"^\s*(?:-\s+)?shell:\s*(\S+)", line)
        if shell_m:
            current_shell = shell_m.group(1).strip("'\"")

        run_m = re.match(r"^(\s*(?:-\s+)?)run:\s*(.*)$", line)
        if run_m:
            run_indent = indent + (2 if stripped.startswith("- ") else 0)
            tail = run_m.group(2).strip()
            if tail in ("|", "|-", "|+", ">", ">-", ">+"):
                i += 1
                body_start = i + 1
                body_lines: list[str] = []
                while i < n:
                    l = lines[i]
                    if l.strip() == "":
                        body_lines.append("")
                        i += 1
                        continue
                    l_indent = len(l) - len(l.lstrip())
                    if l_indent <= run_indent:
                        break
                    body_lines.append(l)
                    i += 1
                if current_shell in target_shells:
                    blocks.append((body_start, "\n".join(body_lines)))
                continue
            elif tail:
                if current_shell in target_shells:
                    blocks.append((i + 1, tail))
        i += 1
    return blocks


def check_bash32_non_ascii_var(root: Path) -> list[str]:
    violations: list[str] = []
    scripts_dir = root / "scripts"
    if scripts_dir.is_dir():
        for sh in sorted(scripts_dir.rglob("*.sh")):
            violations.extend(
                _scan_bash_text(sh.read_text(encoding="utf-8"), rel_posix(sh, root))
            )

    wf_dir = root / ".github" / "workflows"
    if wf_dir.is_dir():
        for yml in sorted(wf_dir.glob("*.yml")):
            text = yml.read_text(encoding="utf-8")
            rel = rel_posix(yml, root)
            for start_line, body in _extract_workflow_run_blocks(text, {"bash"}):
                violations.extend(_scan_bash_text(body, rel, start_line=start_line))

    return violations


# ---------------------------------------------------------------------------
# Rule 6: cargo-version-lock-sync
# ---------------------------------------------------------------------------


def check_cargo_version_lock_sync(root: Path) -> list[str]:
    violations: list[str] = []
    cargo_toml = root / "Cargo.toml"
    cargo_lock = root / "Cargo.lock"
    if not cargo_toml.is_file() or not cargo_lock.is_file():
        return ["[cargo-version-lock-sync] Cargo.toml or Cargo.lock is missing"]

    toml_data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
    ws_version = toml_data.get("workspace", {}).get("package", {}).get("version")
    if not ws_version:
        return ["[cargo-version-lock-sync] [workspace.package].version missing in Cargo.toml"]

    lock_data = tomllib.loads(cargo_lock.read_text(encoding="utf-8"))
    pkg_versions: dict[str, list[str]] = {}
    for pkg in lock_data.get("package", []):
        name = pkg.get("name")
        ver = pkg.get("version")
        if name and ver:
            pkg_versions.setdefault(name, []).append(ver)

    for crate in ("getcat-core", "getcat-app", "getcat-cli"):
        versions = pkg_versions.get(crate, [])
        if versions != [ws_version]:
            violations.append(
                f"[cargo-version-lock-sync] Cargo.lock `{crate}` version {versions!r} "
                f"!= [workspace.package].version {ws_version!r}"
            )
    return violations


# ---------------------------------------------------------------------------
# Rule 7: windows-packaging-wix-sync
# ---------------------------------------------------------------------------


def check_windows_packaging_wix_sync(root: Path) -> list[str]:
    violations: list[str] = []
    wxs_path = root / "crates" / "getcat-app" / "resources" / "windows" / "GetCat.wxs"
    ci_path = root / ".github" / "workflows" / "ci.yml"
    ps1_path = root / "scripts" / "package-windows.ps1"
    build_rs = root / "crates" / "getcat-app" / "build.rs"

    if wxs_path.is_file():
        wxs_raw = wxs_path.read_text(encoding="utf-8")
        # 1. Pure ASCII outside XML comments
        without_comments = re.sub(
            r"<!--.*?-->",
            lambda m: "".join("\n" if c == "\n" else " " for c in m.group(0)),
            wxs_raw,
            flags=re.DOTALL,
        )
        for idx, line in enumerate(without_comments.splitlines(), 1):
            bad = [c for c in line if ord(c) >= 0x80]
            if bad:
                violations.append(
                    f"[windows-packaging-wix-sync] {rel_posix(wxs_path, root)}:{idx}: "
                    f"non-ASCII character(s) {''.join(sorted(set(bad)))!r} outside XML comment breaks WiX codepage 1252"
                )

        # 2. Parse XML: no duplicate Property Id, no ARPNOMODIFY, extract PayloadDir files
        try:
            tree = ET.fromstring(wxs_raw)
        except ET.ParseError as exc:
            violations.append(
                f"[windows-packaging-wix-sync] {rel_posix(wxs_path, root)}: invalid XML: {exc}"
            )
            tree = None

        wxs_payload: set[str] = set()
        if tree is not None:
            seen_props: set[str] = set()
            for elem in tree.iter():
                tag = elem.tag.rsplit("}", 1)[-1]
                if tag == "Property":
                    pid = elem.attrib.get("Id", "")
                    if pid == "ARPNOMODIFY":
                        violations.append(
                            f"[windows-packaging-wix-sync] {rel_posix(wxs_path, root)}: "
                            "must not define `ARPNOMODIFY` (already defined by WixUI_InstallDir)"
                        )
                    if pid in seen_props:
                        violations.append(
                            f"[windows-packaging-wix-sync] {rel_posix(wxs_path, root)}: "
                            f"duplicate `<Property Id=\"{pid}\">`"
                        )
                    seen_props.add(pid)
                elif tag == "File":
                    src = elem.attrib.get("Source", "")
                    prefix = "$(var.PayloadDir)\\"
                    if src.startswith(prefix):
                        wxs_payload.add(src[len(prefix) :])

            if not wxs_payload:
                violations.append(
                    f"[windows-packaging-wix-sync] {rel_posix(wxs_path, root)}: "
                    "no `$(var.PayloadDir)\\*` files found"
                )

            # Compare with ci.yml msi-payload list
            if ci_path.is_file():
                ci_text = ci_path.read_text(encoding="utf-8")
                m = re.search(
                    r"foreach\s*\(\s*\$name\s+in\s+([^\)]+)\)", ci_text
                )
                if not m:
                    violations.append(
                        f"[windows-packaging-wix-sync] {rel_posix(ci_path, root)}: "
                        "missing `foreach ($name in ...)` msi-payload file list"
                    )
                else:
                    ci_payload = set(re.findall(r"'([^']+)'", m.group(1)))
                    if ci_payload != wxs_payload:
                        violations.append(
                            f"[windows-packaging-wix-sync] payload mismatch between GetCat.wxs "
                            f"{sorted(wxs_payload)} and ci.yml {sorted(ci_payload)}"
                        )

            # Compare with scripts/package-windows.ps1 staged payload files
            if ps1_path.is_file():
                ps1_text = ps1_path.read_text(encoding="utf-8")
                ps1_payload = set(
                    re.findall(r"Join-Path\s+\$payloadDir\s+'([^']+)'", ps1_text)
                )
                if ps1_payload != wxs_payload:
                    violations.append(
                        f"[windows-packaging-wix-sync] payload mismatch between GetCat.wxs "
                        f"{sorted(wxs_payload)} and package-windows.ps1 {sorted(ps1_payload)}"
                    )

    # 3. PowerShell unquoted `-d Key=(...)` argument-mode hazard
    ps_sources: list[tuple[str, str, int]] = []
    scripts_dir = root / "scripts"
    if scripts_dir.is_dir():
        for ps1 in sorted(scripts_dir.rglob("*.ps1")):
            ps_sources.append((rel_posix(ps1, root), ps1.read_text(encoding="utf-8"), 1))
    wf_dir = root / ".github" / "workflows"
    if wf_dir.is_dir():
        for yml in sorted(wf_dir.glob("*.yml")):
            rel = rel_posix(yml, root)
            for start_line, body in _extract_workflow_run_blocks(
                yml.read_text(encoding="utf-8"), {"pwsh", "powershell"}
            ):
                ps_sources.append((rel, body, start_line))

    unquoted_d_re = re.compile(r"(?:^|\s)-d\s+[A-Za-z_][A-Za-z0-9_]*=\(")
    for label, text, base_ln in ps_sources:
        for offset, line in enumerate(text.splitlines()):
            if line.lstrip().startswith("#"):
                continue
            if unquoted_d_re.search(line):
                violations.append(
                    f"[windows-packaging-wix-sync] {label}:{base_ln + offset}: "
                    "unquoted PowerShell `-d Key=(...)` splits argv at `(`; assign to a variable first"
                )

    # 4. `include!`-ed files from `crates/getcat-app/build.rs` must not contain `//!` inner docs
    if build_rs.is_file():
        build_text = strip_rust_comments(build_rs.read_text(encoding="utf-8"))
        for inc_rel in re.findall(r'include!\s*\(\s*"([^"]+)"\s*\)', build_text):
            inc_path = build_rs.parent / inc_rel
            if not inc_path.is_file():
                violations.append(
                    f"[windows-packaging-wix-sync] {rel_posix(build_rs, root)}: "
                    f"included file `{inc_rel}` does not exist"
                )
                continue
            for idx, line in enumerate(
                inc_path.read_text(encoding="utf-8").splitlines(), 1
            ):
                if line.lstrip().startswith("//!"):
                    violations.append(
                        f"[windows-packaging-wix-sync] {rel_posix(inc_path, root)}:{idx}: "
                        "files included via `include!()` in build.rs must not contain `//!` inner doc comments"
                    )

    return violations


# ---------------------------------------------------------------------------
# Rule 8: locale-and-release-surface-sync
# ---------------------------------------------------------------------------


def _parse_supported_locales(i18n_rs: Path) -> list[str] | None:
    text = strip_rust_comments(i18n_rs.read_text(encoding="utf-8"))
    consts = dict(
        re.findall(r'pub\s+const\s+([A-Z0-9_]+)\s*:\s*&str\s*=\s*"([^"]+)"', text)
    )
    m = re.search(
        r"pub\s+const\s+SUPPORTED_LOCALES\s*:\s*&\[&str\]\s*=\s*&\[([^\]]+)\]",
        text,
    )
    if not m:
        return None
    locales: list[str] = []
    for tok in m.group(1).split(","):
        tok = tok.strip()
        if not tok:
            continue
        if tok.startswith('"') and tok.endswith('"'):
            locales.append(tok[1:-1])
        elif tok in consts:
            locales.append(consts[tok])
        else:
            return None
    return locales


def check_locale_and_release_surface_sync(root: Path) -> list[str]:
    violations: list[str] = []
    i18n_rs = root / "crates" / "getcat-app" / "src" / "i18n.rs"
    locales_dir = root / "crates" / "getcat-app" / "locales"
    info_plist = root / "crates" / "getcat-app" / "resources" / "macos" / "Info.plist"
    build_rs = root / "crates" / "getcat-app" / "build.rs"
    release_yml = root / ".github" / "workflows" / "release.yml"

    if i18n_rs.is_file():
        supported = _parse_supported_locales(i18n_rs)
        if not supported:
            violations.append(
                "[locale-and-release-surface-sync] could not parse `SUPPORTED_LOCALES` in i18n.rs"
            )
        else:
            supported_set = set(supported)

            # 1. locales/*.yml (excluding gpui_component.yml)
            if locales_dir.is_dir():
                yml_locales = {
                    p.stem
                    for p in locales_dir.glob("*.yml")
                    if p.name != "gpui_component.yml"
                }
                if yml_locales != supported_set:
                    violations.append(
                        f"[locale-and-release-surface-sync] locales/*.yml {sorted(yml_locales)} "
                        f"!= SUPPORTED_LOCALES {sorted(supported_set)}"
                    )

            # 2. macOS Info.plist CFBundleLocalizations
            if info_plist.is_file():
                plist_data = plistlib.loads(info_plist.read_bytes())
                dev_region = plist_data.get("CFBundleDevelopmentRegion")
                if dev_region != "en":
                    violations.append(
                        f"[locale-and-release-surface-sync] Info.plist CFBundleDevelopmentRegion "
                        f"must stay 'en', got {dev_region!r}"
                    )
                expected_plist = {
                    {"zh-CN": "zh-Hans", "zh-TW": "zh-Hant"}.get(loc, loc)
                    for loc in supported_set
                }
                actual_plist = set(plist_data.get("CFBundleLocalizations", []))
                if actual_plist != expected_plist:
                    violations.append(
                        f"[locale-and-release-surface-sync] Info.plist CFBundleLocalizations "
                        f"{sorted(actual_plist)} != expected {sorted(expected_plist)}"
                    )

            # 3. Root README files (`README.md` for `en`, `README.<locale>.md` for others)
            expected_readmes = {
                "README.md" if loc == "en" else f"README.{loc}.md"
                for loc in supported_set
            }
            actual_readmes = {
                p.name
                for p in root.glob("README*.md")
                if p.is_file()
            }
            if actual_readmes != expected_readmes:
                violations.append(
                    f"[locale-and-release-surface-sync] root README files {sorted(actual_readmes)} "
                    f"!= expected {sorted(expected_readmes)}"
                )

    # 4. build.rs watches locales
    if build_rs.is_file():
        b_text = build_rs.read_text(encoding="utf-8")
        if "rerun-if-changed" not in b_text or "locales" not in b_text:
            violations.append(
                "[locale-and-release-surface-sync] crates/getcat-app/build.rs must watch `locales` with `cargo:rerun-if-changed`"
            )

    # 5. release.yml sign job asset lists stay in sync with packaging scripts & updater naming
    if release_yml.is_file():
        ry_text = release_yml.read_text(encoding="utf-8")
        dl_match = re.search(
            r"for f in (GetCat-[^;]+); do", ry_text, flags=re.DOTALL
        )
        arr_match = re.search(
            r"assets=\((GetCat-[^\)]+)\)", ry_text, flags=re.DOTALL
        )
        if not dl_match or not arr_match:
            violations.append(
                "[locale-and-release-surface-sync] could not locate download/sign asset lists in release.yml"
            )
        else:
            dl_assets = sorted(
                tok
                for tok in re.split(r"[\s\\]+", dl_match.group(1).strip())
                if tok
            )
            arr_assets = sorted(
                tok
                for tok in re.split(r"[\s\\]+", arr_match.group(1).strip())
                if tok
            )
            if dl_assets != arr_assets:
                violations.append(
                    f"[locale-and-release-surface-sync] release.yml download verification list "
                    f"{dl_assets} != signing assets array {arr_assets}"
                )
            # Validate every asset obeys `GetCat-<os>-<arch>.<ext>` or `getcat-cli-<os>-<arch>.<ext>`
            asset_re = re.compile(
                r"^(GetCat|getcat-cli)-(macos|linux|windows)-(arm64|x64)\.(dmg|tar\.gz|exe|msi|zip)$"
            )
            for asset in arr_assets:
                if not asset_re.match(asset):
                    violations.append(
                        f"[locale-and-release-surface-sync] release.yml asset `{asset}` "
                        "does not match updater/packaging naming convention"
                    )

            # Verify packaging scripts emit matching filename templates
            script_templates = {
                "scripts/bundle-macos.sh": (
                    "GetCat-macos-",
                    "getcat-cli-macos-",
                ),
                "scripts/package-linux.sh": (
                    "GetCat-linux-",
                    "getcat-cli-linux-",
                ),
                "scripts/package-windows.ps1": (
                    "GetCat-windows-",
                    "getcat-cli-windows-",
                ),
            }
            for script_rel, prefixes in script_templates.items():
                sp = root / script_rel
                if sp.is_file():
                    st = sp.read_text(encoding="utf-8")
                    for pref in prefixes:
                        if pref not in st:
                            violations.append(
                                f"[locale-and-release-surface-sync] {script_rel} missing expected asset prefix `{pref}`"
                            )

    return violations


# ---------------------------------------------------------------------------
# Rule 9: workflow-and-test-hygiene
# ---------------------------------------------------------------------------


def _extract_test_functions(test_src: str) -> list[tuple[int, str, str]]:
    """Extract (line_no, attrs_and_sig, body) for each #[test]/#[gpui_kit::test]/#[tokio::test] fn."""
    results: list[tuple[int, str, str]] = []
    # Match one or more attributes including a test attribute, followed by optional async + fn name(...) {
    pat = re.compile(
        r"((?:#\[[^\]]*\]\s*)+)(?:pub\s+)?(?:async\s+)?fn\s+[A-Za-z_][A-Za-z0-9_]*\s*\([^)]*\)[^{]*\{"
    )
    for m in pat.finditer(test_src):
        attrs = m.group(1)
        if not re.search(r"#\[(?:[A-Za-z0-9_:]+::)?test(?:\([^)]*\))?\]", attrs):
            continue
        brace_open = m.end() - 1
        brace_close = find_matching_brace(test_src, brace_open)
        if brace_close is None:
            continue
        results.append(
            (
                line_number(test_src, m.start()),
                m.group(0),
                test_src[brace_open + 1 : brace_close],
            )
        )
    return results


def check_workflow_and_test_hygiene(root: Path) -> list[str]:
    violations: list[str] = []

    # 1. Every workflow declares top-level `permissions:`
    wf_dir = root / ".github" / "workflows"
    if wf_dir.is_dir():
        for yml in sorted(wf_dir.glob("*.yml")):
            text = yml.read_text(encoding="utf-8")
            if not re.search(r"^permissions\s*:", text, flags=re.MULTILINE):
                violations.append(
                    f"[workflow-and-test-hygiene] {rel_posix(yml, root)}: missing top-level `permissions:`"
                )

    # 2. ci.yml runs Clippy across all 3 OSes with --all-targets --all-features
    ci_yml = wf_dir / "ci.yml"
    if ci_yml.is_file():
        ci_text = ci_yml.read_text(encoding="utf-8")
        if "cargo clippy --workspace --all-targets --all-features --locked -- -D warnings" not in ci_text:
            violations.append(
                "[workflow-and-test-hygiene] .github/workflows/ci.yml must run "
                "`cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`"
            )
        clippy_step = re.search(
            r"-\s+name:\s*Clippy\b(.*?)(?:\n\s*-\s+name:|\Z)",
            ci_text,
            flags=re.DOTALL,
        )
        if clippy_step and re.search(r"\bif:\s*runner\.os\s*==\s*'macOS'", clippy_step.group(1)):
            violations.append(
                "[workflow-and-test-hygiene] .github/workflows/ci.yml Clippy step must not be restricted to macOS"
            )

    # 3. `.gitattributes` pins `eol=lf` on `tests/fixtures`
    gitattributes = root / ".gitattributes"
    if not gitattributes.is_file():
        violations.append("[workflow-and-test-hygiene] missing `.gitattributes`")
    else:
        ga_text = gitattributes.read_text(encoding="utf-8")
        if not re.search(r"tests/fixtures/\*\*.*eol=lf", ga_text):
            violations.append(
                "[workflow-and-test-hygiene] .gitattributes must pin `eol=lf` on `tests/fixtures/**`"
            )

    # 4-7. Rust test hygiene checks across all crates
    join_lit_re = re.compile(r'\.join\s*\(\s*"([^"\\]+)"\s*\)')
    for path in iter_rust_files(root):
        rel = rel_posix(path, root)
        raw = path.read_text(encoding="utf-8")
        _, test_src = split_rust_non_test_and_test(raw, path)
        if not test_src.strip():
            continue
        masked_test = mask_rust_strings(test_src)

        # 4. No `temp_dir()` in tests outside allowlisted files
        if rel not in TEMP_DIR_ALLOWLIST:
            for m in re.finditer(r"\btemp_dir\s*\(\s*\)", masked_test):
                ln = line_number(masked_test, m.start())
                violations.append(
                    f"[workflow-and-test-hygiene] {rel}:{ln}: "
                    "use `tempfile::tempdir()` instead of `std::env::temp_dir()` in tests"
                )

        # 5. Test files spawning `Command::new("git")` must configure `core.autocrlf`
        if 'Command::new("git")' in test_src and "core.autocrlf" not in test_src:
            ln = line_number(test_src, test_src.find('Command::new("git")'))
            violations.append(
                f"[workflow-and-test-hygiene] {rel}:{ln}: "
                "tests spawning `Command::new(\"git\")` must set `core.autocrlf=false` for Windows parity"
            )

        # 6 & 7. Per-test-function checks: Windows-reserved filenames & locale_test_lock
        for fn_ln, header, body in _extract_test_functions(test_src):
            is_unix_only = bool(re.search(r"#\[cfg\([^)]*\bunix\b[^)]*\)\]", header))

            # 6. Non-unix-only tests must not join Windows-reserved filename characters
            if not is_unix_only:
                for jm in join_lit_re.finditer(body):
                    seg = jm.group(1)
                    # Skip subpaths like `a/b` split per component
                    bad_chars = sorted(
                        {c for c in seg if c in WINDOWS_RESERVED_CHARS}
                    )
                    if bad_chars:
                        violations.append(
                            f"[workflow-and-test-hygiene] {rel}:{fn_ln}: "
                            f"non-#[cfg(unix)] test uses Windows-reserved character(s) "
                            f"{bad_chars!r} in `.join({seg!r})`"
                        )

            # 7. Tests mutating process-wide locale in getcat-app must hold `locale_test_lock()`
            if rel.startswith("crates/getcat-app/src/"):
                if (
                    "rust_i18n::set_locale(" in body
                    or "i18n::apply(" in body
                ) and "locale_test_lock(" not in body:
                    violations.append(
                        f"[workflow-and-test-hygiene] {rel}:{fn_ln}: "
                        "test mutating process-wide locale must hold `crate::i18n::locale_test_lock()`"
                    )

    return violations


RULES: dict[str, RuleFn] = {
    "derive-debug-secrets": check_derive_debug_secrets,
    "all-cfg-unsafe-safety-doc": check_all_cfg_unsafe_safety_doc,
    "no-new-unbounded-channel": check_no_new_unbounded_channel,
    "security-and-persistence-apis": check_security_and_persistence_apis,
    "bash32-non-ascii-var": check_bash32_non_ascii_var,
    "cargo-version-lock-sync": check_cargo_version_lock_sync,
    "windows-packaging-wix-sync": check_windows_packaging_wix_sync,
    "locale-and-release-surface-sync": check_locale_and_release_surface_sync,
    "workflow-and-test-hygiene": check_workflow_and_test_hygiene,
}


def run_all(root: Path, selected: list[str] | None = None) -> list[str]:
    names = selected if selected else list(RULES.keys())
    violations: list[str] = []
    for name in names:
        violations.extend(RULES[name](root))
    return violations


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run GetCat static guardrails.")
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="Repository root directory",
    )
    parser.add_argument(
        "--rule",
        action="append",
        choices=sorted(RULES.keys()),
        help="Run only the named rule(s)",
    )
    args = parser.parse_args(argv)

    violations = run_all(args.root.resolve(), args.rule)
    if violations:
        print(f"Guardrail check FAILED with {len(violations)} violation(s):", file=sys.stderr)
        for v in violations:
            print(f"  - {v}", file=sys.stderr)
        return 1

    checked = args.rule if args.rule else list(RULES.keys())
    print(f"Guardrail check passed ({len(checked)} rules verified).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
