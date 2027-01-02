#!/usr/bin/env python3
"""Unit tests for scripts/gen-package-manifests.py."""

from __future__ import annotations

import importlib.util
import io
import json
import shutil
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent


def load_generator():
    spec = importlib.util.spec_from_file_location(
        "gen_package_manifests", REPO_ROOT / "scripts" / "gen-package-manifests.py"
    )
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


gen_mod = load_generator()

SAMPLE_HASHES = {
    "GetCat-macos-arm64.dmg": "a" * 64,
    "GetCat-macos-x64.dmg": "b" * 64,
    "GetCat-windows-x64.msi": "c" * 64,
    "GetCat-windows-arm64.msi": "d" * 64,
    "GetCat-windows-x64.exe": "e" * 64,
    "GetCat-windows-arm64.exe": "f" * 64,
    "GetCat-linux-x64.tar.gz": "1" * 64,
    "GetCat-linux-arm64.tar.gz": "2" * 64,
}


def write_checksums(path: Path, entries: dict[str, str]) -> Path:
    lines = [f"{digest}  {name}" for name, digest in entries.items()]
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return path


class PackageManifestGeneratorTests(unittest.TestCase):
    def test_generates_all_four_manifest_families(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sums_file = write_checksums(root / "SHA256SUMS", SAMPLE_HASHES)
            out_dir = root / "manifests"

            rc = gen_mod.main(
                [
                    "--version",
                    "1.6.0",
                    "--checksums",
                    str(sums_file),
                    "--out-dir",
                    str(out_dir),
                ]
            )
            self.assertEqual(rc, 0)

            expected_files = [
                "homebrew/Casks/getcat.rb",
                "winget/GetCat.GetCat.yaml",
                "winget/GetCat.GetCat.installer.yaml",
                "winget/GetCat.GetCat.locale.en-US.yaml",
                "winget/GetCat.GetCat.locale.zh-CN.yaml",
                "scoop/getcat.json",
                "aur/PKGBUILD",
            ]
            for rel in expected_files:
                self.assertTrue((out_dir / rel).is_file(), f"Missing generated file: {rel}")

    def test_homebrew_cask_format_and_syntax(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sums_file = write_checksums(root / "SHA256SUMS", SAMPLE_HASHES)
            out_dir = root / "manifests"

            rc = gen_mod.main(
                [
                    "--version",
                    "v1.6.0",
                    "--checksums",
                    str(sums_file),
                    "--out-dir",
                    str(out_dir),
                ]
            )
            self.assertEqual(rc, 0)

            cask_path = out_dir / "homebrew" / "Casks" / "getcat.rb"
            cask = cask_path.read_text(encoding="utf-8")
            self.assertIn('arch arm: "arm64", intel: "x64"', cask)
            self.assertIn('version "1.6.0"', cask)
            self.assertIn(f'arm:   "{SAMPLE_HASHES["GetCat-macos-arm64.dmg"]}"', cask)
            self.assertIn(f'intel: "{SAMPLE_HASHES["GetCat-macos-x64.dmg"]}"', cask)
            self.assertIn(
                'url "https://github.com/finch-xu/GetCat/releases/download/v#{version}/GetCat-macos-#{arch}.dmg"',
                cask,
            )
            self.assertIn('app "GetCat.app"', cask)
            self.assertNotIn("getcat-cli", cask)

            if shutil.which("ruby"):
                proc = subprocess.run(
                    ["ruby", "-c", str(cask_path)],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_winget_manifests_and_arch_urls(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sums_file = write_checksums(root / "SHA256SUMS", SAMPLE_HASHES)
            out_dir = root / "manifests"

            rc = gen_mod.main(
                [
                    "--version",
                    "1.6.0",
                    "--checksums",
                    str(sums_file),
                    "--out-dir",
                    str(out_dir),
                    "--repo",
                    "acme/GetCat",
                ]
            )
            self.assertEqual(rc, 0)

            winget_dir = out_dir / "winget"
            version_yaml = (winget_dir / "GetCat.GetCat.yaml").read_text(encoding="utf-8")
            installer_yaml = (winget_dir / "GetCat.GetCat.installer.yaml").read_text(encoding="utf-8")
            en_yaml = (winget_dir / "GetCat.GetCat.locale.en-US.yaml").read_text(encoding="utf-8")
            zh_yaml = (winget_dir / "GetCat.GetCat.locale.zh-CN.yaml").read_text(encoding="utf-8")

            self.assertIn("PackageIdentifier: GetCat.GetCat", version_yaml)
            self.assertIn("PackageVersion: 1.6.0", version_yaml)
            self.assertIn("DefaultLocale: en-US", version_yaml)
            self.assertIn("ManifestType: version", version_yaml)

            self.assertIn("Commands:\n  - getcat\n", installer_yaml)
            self.assertNotIn("getcat-cli", installer_yaml)
            self.assertIn("InstallerType: msi", installer_yaml)
            self.assertIn(
                "InstallerUrl: https://github.com/acme/GetCat/releases/download/v1.6.0/GetCat-windows-x64.msi",
                installer_yaml,
            )
            self.assertIn(
                f"InstallerSha256: {SAMPLE_HASHES['GetCat-windows-x64.msi']}",
                installer_yaml,
            )
            self.assertIn(
                "InstallerUrl: https://github.com/acme/GetCat/releases/download/v1.6.0/GetCat-windows-arm64.msi",
                installer_yaml,
            )
            self.assertIn(
                f"InstallerSha256: {SAMPLE_HASHES['GetCat-windows-arm64.msi']}",
                installer_yaml,
            )

            self.assertIn("PackageLocale: en-US", en_yaml)
            self.assertIn("ManifestType: defaultLocale", en_yaml)
            self.assertIn("License: Apache-2.0", en_yaml)
            self.assertIn("https://github.com/acme/GetCat/releases/tag/v1.6.0", en_yaml)

            self.assertIn("PackageLocale: zh-CN", zh_yaml)
            self.assertIn("ManifestType: locale", zh_yaml)
            self.assertIn("原生跨平台 HTTP 接口调试客户端", zh_yaml)

            try:
                import yaml  # type: ignore[import-not-found]
            except ImportError:
                yaml = None
            if yaml is not None:
                for path in (
                    winget_dir / "GetCat.GetCat.yaml",
                    winget_dir / "GetCat.GetCat.installer.yaml",
                    winget_dir / "GetCat.GetCat.locale.en-US.yaml",
                    winget_dir / "GetCat.GetCat.locale.zh-CN.yaml",
                ):
                    parsed = yaml.safe_load(path.read_text(encoding="utf-8"))
                    self.assertEqual(parsed["PackageIdentifier"], "GetCat.GetCat")
                    self.assertEqual(parsed["PackageVersion"], "1.6.0")

                inst_data = yaml.safe_load(installer_yaml)
                arches = {item["Architecture"]: item for item in inst_data["Installers"]}
                self.assertEqual(set(arches.keys()), {"x64", "arm64"})
                self.assertEqual(arches["x64"]["InstallerSha256"], SAMPLE_HASHES["GetCat-windows-x64.msi"])
                self.assertEqual(arches["arm64"]["InstallerSha256"], SAMPLE_HASHES["GetCat-windows-arm64.msi"])

    def test_scoop_manifest_json_and_autoupdate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sums_file = write_checksums(root / "SHA256SUMS", SAMPLE_HASHES)
            out_dir = root / "manifests"

            rc = gen_mod.main(
                [
                    "--version",
                    "1.6.0",
                    "--checksums",
                    str(sums_file),
                    "--out-dir",
                    str(out_dir),
                ]
            )
            self.assertEqual(rc, 0)

            scoop_data = json.loads((out_dir / "scoop" / "getcat.json").read_text(encoding="utf-8"))
            self.assertEqual(scoop_data["version"], "1.6.0")
            self.assertEqual(scoop_data["license"], "Apache-2.0")
            self.assertEqual(scoop_data["persist"], "GetCatData")

            arch64 = scoop_data["architecture"]["64bit"]
            arch_arm = scoop_data["architecture"]["arm64"]
            self.assertEqual(
                arch64["url"],
                "https://github.com/finch-xu/GetCat/releases/download/v1.6.0/GetCat-windows-x64.exe",
            )
            self.assertEqual(arch64["hash"], SAMPLE_HASHES["GetCat-windows-x64.exe"])
            self.assertEqual(
                arch_arm["url"],
                "https://github.com/finch-xu/GetCat/releases/download/v1.6.0/GetCat-windows-arm64.exe",
            )
            self.assertEqual(arch_arm["hash"], SAMPLE_HASHES["GetCat-windows-arm64.exe"])

            autoupdate = scoop_data["autoupdate"]
            self.assertIn("$version", autoupdate["architecture"]["64bit"]["url"])
            self.assertIn("$version", autoupdate["architecture"]["arm64"]["url"])
            self.assertTrue(autoupdate["hash"]["url"].endswith("/v$version/SHA256SUMS"))

    def test_aur_pkgbuild_format_and_shell_syntax(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sums_file = write_checksums(root / "SHA256SUMS", SAMPLE_HASHES)
            out_dir = root / "manifests"

            rc = gen_mod.main(
                [
                    "--version",
                    "1.6.0",
                    "--checksums",
                    str(sums_file),
                    "--out-dir",
                    str(out_dir),
                ]
            )
            self.assertEqual(rc, 0)

            pkgbuild_path = out_dir / "aur" / "PKGBUILD"
            pkgbuild = pkgbuild_path.read_text(encoding="utf-8")
            self.assertIn("pkgname=getcat-bin", pkgbuild)
            self.assertIn("pkgver=1.6.0", pkgbuild)
            self.assertIn("arch=('x86_64' 'aarch64')", pkgbuild)
            self.assertIn("license=('Apache-2.0')", pkgbuild)
            self.assertIn("GetCat-linux-x64.tar.gz", pkgbuild)
            self.assertIn("GetCat-linux-arm64.tar.gz", pkgbuild)
            self.assertIn(f"sha256sums_x86_64=('{SAMPLE_HASHES['GetCat-linux-x64.tar.gz']}')", pkgbuild)
            self.assertIn(f"sha256sums_aarch64=('{SAMPLE_HASHES['GetCat-linux-arm64.tar.gz']}')", pkgbuild)
            self.assertIn("[Desktop Entry]", pkgbuild)
            self.assertIn('install -Dm755 "${srcdir}/getcat" "${pkgdir}/usr/bin/getcat"', pkgbuild)
            self.assertNotIn("getcat-cli", pkgbuild)

            proc = subprocess.run(
                ["bash", "-n", str(pkgbuild_path)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_prerelease_version_normalizes_aur_pkgver_and_msi_display_version(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sums_file = write_checksums(root / "SHA256SUMS", SAMPLE_HASHES)
            out_dir = root / "manifests"

            rc = gen_mod.main(
                [
                    "--version",
                    "1.7.0-rc.1",
                    "--checksums",
                    str(sums_file),
                    "--out-dir",
                    str(out_dir),
                ]
            )
            self.assertEqual(rc, 0)

            pkgbuild = (out_dir / "aur" / "PKGBUILD").read_text(encoding="utf-8")
            self.assertIn("_pkgver=1.7.0-rc.1", pkgbuild)
            self.assertIn("pkgver=1.7.0_rc.1", pkgbuild)
            self.assertIn("/releases/download/v${_pkgver}/GetCat-linux-x64.tar.gz", pkgbuild)

            installer = (out_dir / "winget" / "GetCat.GetCat.installer.yaml").read_text(encoding="utf-8")
            self.assertIn("PackageVersion: 1.7.0-rc.1", installer)
            self.assertIn("DisplayVersion: 1.7.0", installer)

    def test_check_mode_passes_when_up_to_date_and_fails_on_drift_or_missing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sums_file = write_checksums(root / "SHA256SUMS", SAMPLE_HASHES)
            out_dir = root / "manifests"

            # Before generating: --check fails due to missing files.
            stderr_buf = io.StringIO()
            with redirect_stderr(stderr_buf):
                rc_missing = gen_mod.main(
                    [
                        "--version",
                        "1.6.0",
                        "--checksums",
                        str(sums_file),
                        "--out-dir",
                        str(out_dir),
                        "--check",
                    ]
                )
            self.assertEqual(rc_missing, 1)
            self.assertIn("missing:", stderr_buf.getvalue())
            self.assertFalse(out_dir.exists())

            # Generate manifests, then --check passes.
            self.assertEqual(
                gen_mod.main(
                    [
                        "--version",
                        "1.6.0",
                        "--checksums",
                        str(sums_file),
                        "--out-dir",
                        str(out_dir),
                    ]
                ),
                0,
            )
            stdout_buf = io.StringIO()
            with redirect_stdout(stdout_buf):
                rc_ok = gen_mod.main(
                    [
                        "--version",
                        "1.6.0",
                        "--checksums",
                        str(sums_file),
                        "--out-dir",
                        str(out_dir),
                        "--check",
                    ]
                )
            self.assertEqual(rc_ok, 0)

            # Mutate one manifest -> --check fails and reports the stale file without overwriting.
            scoop_path = out_dir / "scoop" / "getcat.json"
            scoop_path.write_text('{"stale": true}\n', encoding="utf-8")
            stderr_buf = io.StringIO()
            with redirect_stderr(stderr_buf):
                rc_drift = gen_mod.main(
                    [
                        "--version",
                        "1.6.0",
                        "--checksums",
                        str(sums_file),
                        "--out-dir",
                        str(out_dir),
                        "--check",
                    ]
                )
            self.assertEqual(rc_drift, 1)
            self.assertIn("out of date: scoop/getcat.json", stderr_buf.getvalue())
            self.assertEqual(scoop_path.read_text(encoding="utf-8"), '{"stale": true}\n')

    def test_missing_checksum_returns_nonzero_with_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            incomplete = dict(SAMPLE_HASHES)
            del incomplete["GetCat-windows-arm64.msi"]
            sums_file = write_checksums(root / "SHA256SUMS", incomplete)
            out_dir = root / "manifests"

            stderr_buf = io.StringIO()
            with redirect_stderr(stderr_buf):
                rc = gen_mod.main(
                    [
                        "--version",
                        "1.6.0",
                        "--checksums",
                        str(sums_file),
                        "--out-dir",
                        str(out_dir),
                    ]
                )
            self.assertEqual(rc, 1)
            self.assertIn("GetCat-windows-arm64.msi", stderr_buf.getvalue())
            self.assertFalse(out_dir.exists())

    def test_parses_checksums_with_uppercase_hex_star_prefix_and_subdir_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            lines = ["# generated checksums"]
            for name, digest in SAMPLE_HASHES.items():
                lines.append(f"{digest.upper()} *dist/{name}")
            sums_file = root / "SHA256SUMS"
            sums_file.write_text("\n".join(lines) + "\n", encoding="utf-8")

            parsed = gen_mod.parse_checksums(sums_file)
            for name, digest in SAMPLE_HASHES.items():
                self.assertEqual(parsed[name], digest.lower())

    def test_rejects_invalid_digest_and_invalid_version(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bad_hashes = dict(SAMPLE_HASHES)
            bad_hashes["GetCat-macos-arm64.dmg"] = "not-a-sha256"
            sums_file = write_checksums(root / "SHA256SUMS", bad_hashes)
            with self.assertRaises(ValueError):
                gen_mod.parse_checksums(sums_file)

            with self.assertRaises(ValueError):
                gen_mod.normalize_version("not-a-version")


if __name__ == "__main__":
    unittest.main()
