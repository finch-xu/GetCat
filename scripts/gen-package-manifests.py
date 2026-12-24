#!/usr/bin/env python3
"""Generate cross-platform package manager manifests for GetCat releases.

Pure Python 3 standard library script that consumes a standard ``sha256sum``
file and produces manifests for:

- Homebrew Cask (``homebrew/Casks/getcat.rb``)
- Windows Package Manager / Winget (``winget/GetCat.GetCat*.yaml``)
- Scoop (``scoop/getcat.json``)
- Arch Linux AUR (``aur/PKGBUILD``)

Usage:
    scripts/gen-package-manifests.py \\
        --version 1.6.0 \\
        --checksums dist/SHA256SUMS \\
        --out-dir dist/package-manifests \\
        [--repo finch-xu/GetCat] \\
        [--check]
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

DEFAULT_REPO = "finch-xu/GetCat"
HOMEPAGE_URL = "https://getcat.io"
APP_ID = "top.catonthe.getcat"
MACOS_BUNDLE_ID = "dev.getcat.GetCat"
WINGET_SCHEMA_VERSION = "1.9.0"
MSI_UPGRADE_CODE = "{26F860EC-5F02-4840-B181-8AAB10D49A6E}"

REQUIRED_ASSETS = (
    "GetCat-macos-arm64.dmg",
    "GetCat-macos-x64.dmg",
    "GetCat-windows-x64.msi",
    "GetCat-windows-arm64.msi",
    "GetCat-windows-x64.exe",
    "GetCat-windows-arm64.exe",
    "GetCat-linux-x64.tar.gz",
    "GetCat-linux-arm64.tar.gz",
)

SEMVER_RE = re.compile(
    r"^(?P<core>\d+\.\d+\.\d+)(?:-(?P<pre>[0-9A-Za-z.-]+))?(?:\+(?P<build>[0-9A-Za-z.-]+))?$"
)
SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")
REPO_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")


def normalize_version(raw: str) -> str:
    """Validate and normalize a release version string (strip optional leading ``v``)."""
    version = raw.strip()
    if version.startswith("v"):
        version = version[1:]
    if not SEMVER_RE.match(version):
        raise ValueError(f"Invalid version '{raw}'; expected SemVer X.Y.Z (optional -prerelease)")
    return version


def validate_repo(raw: str) -> str:
    """Validate an ``owner/repo`` GitHub slug."""
    repo = raw.strip().strip("/")
    if not REPO_RE.match(repo):
        raise ValueError(f"Invalid repository '{raw}'; expected '<owner>/<name>'")
    return repo


def parse_checksums(path: Path) -> dict[str, str]:
    """Parse a standard ``sha256sum`` file into ``{basename: lowercase_hex}``."""
    if not path.is_file():
        raise ValueError(f"Checksums file not found: {path}")

    checksums: dict[str, str] = {}
    for line_no, raw_line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            raise ValueError(f"{path}:{line_no}: malformed checksum line: {raw_line!r}")
        digest, raw_name = parts
        if not SHA256_RE.match(digest):
            raise ValueError(f"{path}:{line_no}: invalid SHA-256 digest: {digest!r}")
        # Strip optional binary-mode '*' prefix and any leading directory components.
        cleaned_name = raw_name.strip().lstrip("*")
        filename = Path(cleaned_name).name
        checksums[filename] = digest.lower()

    missing = [asset for asset in REQUIRED_ASSETS if asset not in checksums]
    if missing:
        raise ValueError(
            f"Missing required asset checksums in {path}: {', '.join(missing)}"
        )
    return checksums


def render_homebrew_cask(version: str, checksums: dict[str, str], repo: str) -> str:
    """Render ``homebrew/Casks/getcat.rb`` for dual-arch macOS DMG releases."""
    arm_sha = checksums["GetCat-macos-arm64.dmg"]
    x64_sha = checksums["GetCat-macos-x64.dmg"]
    return (
        'cask "getcat" do\n'
        '  arch arm: "arm64", intel: "x64"\n'
        "\n"
        f'  version "{version}"\n'
        f'  sha256 arm:   "{arm_sha}",\n'
        f'         intel: "{x64_sha}"\n'
        "\n"
        f'  url "https://github.com/{repo}/releases/download/v#{{version}}/GetCat-macos-#{{arch}}.dmg",\n'
        f'      verified: "github.com/{repo}/"\n'
        '  name "GetCat"\n'
        '  desc "Native, cross-platform HTTP API client built with Rust and GPUI"\n'
        f'  homepage "{HOMEPAGE_URL}"\n'
        "\n"
        "  livecheck do\n"
        "    url :url\n"
        "    strategy :github_latest\n"
        "  end\n"
        "\n"
        '  depends_on macos: ">= :big_sur"\n'
        "\n"
        '  app "GetCat.app"\n'
        '  binary "#{appdir}/GetCat.app/Contents/MacOS/getcat-cli"\n'
        "\n"
        "  zap trash: [\n"
        '    "~/Library/Application Support/GetCat",\n'
        f'    "~/Library/Caches/{MACOS_BUNDLE_ID}",\n'
        f'    "~/Library/Preferences/{MACOS_BUNDLE_ID}.plist",\n'
        f'    "~/Library/Saved Application State/{MACOS_BUNDLE_ID}.savedState",\n'
        "  ]\n"
        "end\n"
    )


def render_winget_version(version: str) -> str:
    """Render ``winget/GetCat.GetCat.yaml``."""
    return (
        "# Created by scripts/gen-package-manifests.py\n"
        f"# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.{WINGET_SCHEMA_VERSION}.schema.json\n"
        "\n"
        "PackageIdentifier: GetCat.GetCat\n"
        f"PackageVersion: {version}\n"
        "DefaultLocale: en-US\n"
        "ManifestType: version\n"
        f"ManifestVersion: {WINGET_SCHEMA_VERSION}\n"
    )


def render_winget_installer(version: str, checksums: dict[str, str], repo: str) -> str:
    """Render ``winget/GetCat.GetCat.installer.yaml`` for x64 and arm64 MSI packages."""
    msi_version = version.split("-", 1)[0].split("+", 1)[0]
    base_url = f"https://github.com/{repo}/releases/download/v{version}"
    x64_sha = checksums["GetCat-windows-x64.msi"]
    arm64_sha = checksums["GetCat-windows-arm64.msi"]
    return (
        "# Created by scripts/gen-package-manifests.py\n"
        f"# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.{WINGET_SCHEMA_VERSION}.schema.json\n"
        "\n"
        "PackageIdentifier: GetCat.GetCat\n"
        f"PackageVersion: {version}\n"
        "InstallerLocale: en-US\n"
        "InstallerType: msi\n"
        "Scope: user\n"
        "UpgradeBehavior: install\n"
        "Commands:\n"
        "  - getcat\n"
        "  - getcat-cli\n"
        "AppsAndFeaturesEntries:\n"
        "  - DisplayName: GetCat\n"
        "    Publisher: finch-xu\n"
        f"    DisplayVersion: {msi_version}\n"
        f'    UpgradeCode: "{MSI_UPGRADE_CODE}"\n'
        "Installers:\n"
        "  - Architecture: x64\n"
        f"    InstallerUrl: {base_url}/GetCat-windows-x64.msi\n"
        f"    InstallerSha256: {x64_sha}\n"
        "  - Architecture: arm64\n"
        f"    InstallerUrl: {base_url}/GetCat-windows-arm64.msi\n"
        f"    InstallerSha256: {arm64_sha}\n"
        "ManifestType: installer\n"
        f"ManifestVersion: {WINGET_SCHEMA_VERSION}\n"
    )


def render_winget_locale_en(version: str, repo: str) -> str:
    """Render ``winget/GetCat.GetCat.locale.en-US.yaml``."""
    return (
        "# Created by scripts/gen-package-manifests.py\n"
        f"# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.{WINGET_SCHEMA_VERSION}.schema.json\n"
        "\n"
        "PackageIdentifier: GetCat.GetCat\n"
        f"PackageVersion: {version}\n"
        "PackageLocale: en-US\n"
        "Publisher: finch-xu\n"
        f"PublisherUrl: {HOMEPAGE_URL}\n"
        f"PublisherSupportUrl: https://github.com/{repo}/issues\n"
        "PackageName: GetCat\n"
        f"PackageUrl: {HOMEPAGE_URL}\n"
        "License: Apache-2.0\n"
        f"LicenseUrl: https://github.com/{repo}/blob/main/LICENSE\n"
        "ShortDescription: Native, cross-platform HTTP API client built with Rust and GPUI\n"
        "Description: >-\n"
        "  GetCat is a native, GPU-rendered HTTP API client built with Rust and GPUI.\n"
        "  It supports HTTP/1.1, HTTP/2, HTTP/3, gRPC, GraphQL, SSE, WebSocket, MQTT,\n"
        "  and MCP with local JSON file storage and no account required.\n"
        "Moniker: getcat\n"
        "Tags:\n"
        "  - api\n"
        "  - http\n"
        "  - rest\n"
        "  - graphql\n"
        "  - grpc\n"
        "  - websocket\n"
        "  - mcp\n"
        "  - postman\n"
        f"ReleaseNotesUrl: https://github.com/{repo}/releases/tag/v{version}\n"
        "ManifestType: defaultLocale\n"
        f"ManifestVersion: {WINGET_SCHEMA_VERSION}\n"
    )


def render_winget_locale_zh_cn(version: str, repo: str) -> str:
    """Render ``winget/GetCat.GetCat.locale.zh-CN.yaml``."""
    return (
        "# Created by scripts/gen-package-manifests.py\n"
        f"# yaml-language-server: $schema=https://aka.ms/winget-manifest.locale.{WINGET_SCHEMA_VERSION}.schema.json\n"
        "\n"
        "PackageIdentifier: GetCat.GetCat\n"
        f"PackageVersion: {version}\n"
        "PackageLocale: zh-CN\n"
        "Publisher: finch-xu\n"
        f"PublisherUrl: {HOMEPAGE_URL}\n"
        f"PublisherSupportUrl: https://github.com/{repo}/issues\n"
        "PackageName: GetCat\n"
        f"PackageUrl: {HOMEPAGE_URL}\n"
        "License: Apache-2.0\n"
        f"LicenseUrl: https://github.com/{repo}/blob/main/LICENSE\n"
        "ShortDescription: 基于 Rust 与 GPUI 构建的原生跨平台 HTTP 接口调试客户端\n"
        "Description: >-\n"
        "  GetCat 是一款基于 Rust 与 GPUI 构建的原生 GPU 渲染 HTTP 接口调试客户端，\n"
        "  支持 HTTP/1.1、HTTP/2、HTTP/3、gRPC、GraphQL、SSE、WebSocket、MQTT 与 MCP，\n"
        "  本地 JSON 文件存储，无需账号。\n"
        f"ReleaseNotesUrl: https://github.com/{repo}/releases/tag/v{version}\n"
        "ManifestType: locale\n"
        f"ManifestVersion: {WINGET_SCHEMA_VERSION}\n"
    )


def render_scoop_manifest(version: str, checksums: dict[str, str], repo: str) -> str:
    """Render ``scoop/getcat.json`` for portable Windows x64 and arm64 executables."""
    base_url = f"https://github.com/{repo}/releases/download/v{version}"
    manifest = {
        "version": version,
        "description": "Native, cross-platform HTTP API client built with Rust and GPUI",
        "homepage": HOMEPAGE_URL,
        "license": "Apache-2.0",
        "architecture": {
            "64bit": {
                "url": f"{base_url}/GetCat-windows-x64.exe",
                "hash": checksums["GetCat-windows-x64.exe"],
                "bin": [["GetCat-windows-x64.exe", "getcat"]],
                "shortcuts": [["GetCat-windows-x64.exe", "GetCat"]],
            },
            "arm64": {
                "url": f"{base_url}/GetCat-windows-arm64.exe",
                "hash": checksums["GetCat-windows-arm64.exe"],
                "bin": [["GetCat-windows-arm64.exe", "getcat"]],
                "shortcuts": [["GetCat-windows-arm64.exe", "GetCat"]],
            },
        },
        "persist": "GetCatData",
        "checkver": {
            "github": f"https://github.com/{repo}",
        },
        "autoupdate": {
            "architecture": {
                "64bit": {
                    "url": f"https://github.com/{repo}/releases/download/v$version/GetCat-windows-x64.exe",
                },
                "arm64": {
                    "url": f"https://github.com/{repo}/releases/download/v$version/GetCat-windows-arm64.exe",
                },
            },
            "hash": {
                "url": f"https://github.com/{repo}/releases/download/v$version/SHA256SUMS",
            },
        },
    }
    return json.dumps(manifest, ensure_ascii=False, indent=2) + "\n"


def render_aur_pkgbuild(version: str, checksums: dict[str, str], repo: str) -> str:
    """Render ``aur/PKGBUILD`` for the ``getcat-bin`` Arch Linux package."""
    x64_sha = checksums["GetCat-linux-x64.tar.gz"]
    arm64_sha = checksums["GetCat-linux-arm64.tar.gz"]

    # Arch pkgver cannot contain hyphens; map pre-release hyphens to underscores
    # while preserving the exact upstream tag in _pkgver.
    if "-" in version:
        pkgver = version.replace("-", "_")
        version_header = f"_pkgver={version}\npkgver={pkgver}\n"
        tag_ref = "${_pkgver}"
    else:
        version_header = f"pkgver={version}\n"
        tag_ref = "${pkgver}"

    return (
        "# Maintainer: finch-xu <https://github.com/finch-xu/GetCat>\n"
        "pkgname=getcat-bin\n"
        f"{version_header}"
        "pkgrel=1\n"
        'pkgdesc="Native, cross-platform HTTP API client built with Rust and GPUI"\n'
        "arch=('x86_64' 'aarch64')\n"
        f'url="{HOMEPAGE_URL}"\n'
        "license=('Apache-2.0')\n"
        "depends=('fontconfig' 'glibc' 'libxcb' 'libxkbcommon' 'libxkbcommon-x11' 'vulkan-icd-loader' 'wayland')\n"
        "provides=('getcat')\n"
        "conflicts=('getcat')\n"
        f'source_x86_64=("${{pkgname}}-${{pkgver}}-x86_64.tar.gz::https://github.com/{repo}/releases/download/v{tag_ref}/GetCat-linux-x64.tar.gz")\n'
        f'source_aarch64=("${{pkgname}}-${{pkgver}}-aarch64.tar.gz::https://github.com/{repo}/releases/download/v{tag_ref}/GetCat-linux-arm64.tar.gz")\n'
        f"sha256sums_x86_64=('{x64_sha}')\n"
        f"sha256sums_aarch64=('{arm64_sha}')\n"
        "\n"
        "package() {\n"
        '  install -Dm755 "${srcdir}/getcat" "${pkgdir}/usr/bin/getcat"\n'
        '  if [ -f "${srcdir}/getcat-cli" ]; then\n'
        '    install -Dm755 "${srcdir}/getcat-cli" "${pkgdir}/usr/bin/getcat-cli"\n'
        "  fi\n"
        '  install -Dm644 "${srcdir}/LICENSE" "${pkgdir}/usr/share/licenses/${pkgname}/LICENSE"\n'
        '  if [ -f "${srcdir}/THIRD-PARTY.md" ]; then\n'
        '    install -Dm644 "${srcdir}/THIRD-PARTY.md" "${pkgdir}/usr/share/licenses/${pkgname}/THIRD-PARTY.md"\n'
        "  fi\n"
        '  install -dm755 "${pkgdir}/usr/share/applications"\n'
        f'  cat > "${{pkgdir}}/usr/share/applications/{APP_ID}.desktop" <<\'EOF\'\n'
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Version=1.5\n"
        "Name=GetCat\n"
        "Comment=Native HTTP API client\n"
        "Comment[zh_CN]=原生 HTTP 接口调试客户端\n"
        "Comment[ja]=ネイティブ HTTP API クライアント\n"
        "Exec=/usr/bin/getcat\n"
        "Icon=getcat\n"
        "Terminal=false\n"
        "Categories=Development;Network;\n"
        "Keywords=http;api;rest;request;\n"
        f"StartupWMClass={APP_ID}\n"
        "EOF\n"
        f'  chmod 644 "${{pkgdir}}/usr/share/applications/{APP_ID}.desktop"\n'
        "}\n"
    )


def render_all(version: str, checksums: dict[str, str], repo: str = DEFAULT_REPO) -> dict[Path, str]:
    """Render all package manager manifests keyed by relative output path."""
    norm_version = normalize_version(version)
    norm_repo = validate_repo(repo)
    return {
        Path("homebrew/Casks/getcat.rb"): render_homebrew_cask(norm_version, checksums, norm_repo),
        Path("winget/GetCat.GetCat.yaml"): render_winget_version(norm_version),
        Path("winget/GetCat.GetCat.installer.yaml"): render_winget_installer(
            norm_version, checksums, norm_repo
        ),
        Path("winget/GetCat.GetCat.locale.en-US.yaml"): render_winget_locale_en(
            norm_version, norm_repo
        ),
        Path("winget/GetCat.GetCat.locale.zh-CN.yaml"): render_winget_locale_zh_cn(
            norm_version, norm_repo
        ),
        Path("scoop/getcat.json"): render_scoop_manifest(norm_version, checksums, norm_repo),
        Path("aur/PKGBUILD"): render_aur_pkgbuild(norm_version, checksums, norm_repo),
    }


def write_manifests(out_dir: Path, rendered: dict[Path, str]) -> list[Path]:
    """Write rendered manifests under ``out_dir`` and return written paths."""
    written: list[Path] = []
    for rel_path, content in rendered.items():
        target = out_dir / rel_path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8", newline="\n")
        written.append(target)
    return written


def check_manifests(out_dir: Path, rendered: dict[Path, str]) -> list[str]:
    """Check whether files under ``out_dir`` match rendered content byte-for-byte."""
    problems: list[str] = []
    for rel_path, expected in rendered.items():
        target = out_dir / rel_path
        if not target.is_file():
            problems.append(f"missing: {rel_path}")
            continue
        actual = target.read_text(encoding="utf-8")
        if actual != expected:
            problems.append(f"out of date: {rel_path}")
    return problems


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Generate cross-platform package manager manifests for GetCat."
    )
    parser.add_argument(
        "--version",
        required=True,
        help="Release version (e.g. 1.6.0; optional leading 'v' is stripped).",
    )
    parser.add_argument(
        "--checksums",
        required=True,
        type=Path,
        help="Path to a sha256sum file listing release assets.",
    )
    parser.add_argument(
        "--out-dir",
        required=True,
        type=Path,
        help="Output directory for generated manifests.",
    )
    parser.add_argument(
        "--repo",
        default=DEFAULT_REPO,
        help=f"GitHub repository slug in 'owner/name' form (default: {DEFAULT_REPO}).",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify that existing manifests in --out-dir are up to date without writing.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    try:
        version = normalize_version(args.version)
        repo = validate_repo(args.repo)
        checksums = parse_checksums(args.checksums)
        rendered = render_all(version, checksums, repo)
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1

    if args.check:
        problems = check_manifests(args.out_dir, rendered)
        if problems:
            for item in problems:
                print(f"error: {item}", file=sys.stderr)
            return 1
        print(f"OK: {len(rendered)} package manifests in {args.out_dir} are up to date.")
        return 0

    written = write_manifests(args.out_dir, rendered)
    print(f"Generated {len(written)} package manifests in {args.out_dir}:")
    for path in written:
        print(f"  - {path.relative_to(args.out_dir)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
