#!/usr/bin/env bash
# Linux packaging: builds release binaries (getcat and getcat-cli), strips them,
# and creates .tar.gz archives (plus an optional .deb package when --deb is passed).
#
#   OUT_DIR     Output directory (default: dist)
#   ARCH_LABEL  Architecture suffix in filenames (default: x64)
#   SKIP_BUILD  1 = skip cargo build
#   BUILD_DEB   1 = also build GetCat-linux-$ARCH_LABEL.deb (same as passing --deb)
#
# Outputs:
#   $OUT_DIR/GetCat-linux-$ARCH_LABEL.tar.gz       Contains getcat, getcat-cli, LICENSE, THIRD-PARTY.md (flat)
#   $OUT_DIR/getcat-cli-linux-$ARCH_LABEL.tar.gz   Standalone CLI archive (getcat-cli, LICENSE, THIRD-PARTY.md)
#   $OUT_DIR/GetCat-linux-$ARCH_LABEL.deb          Optional Debian package (built when --deb / BUILD_DEB=1 and dpkg-deb is available)
# The binary must be named `getcat`: the in-app updater locates the replacement by executable name.
set -euo pipefail

OUT_DIR="${OUT_DIR:-dist}"
ARCH_LABEL="${ARCH_LABEL:-x64}"
SKIP_BUILD="${SKIP_BUILD:-0}"
BUILD_DEB="${BUILD_DEB:-0}"

while [ $# -gt 0 ]; do
  case "$1" in
    --deb)
      BUILD_DEB=1
      ;;
    -h|--help)
      echo "Usage: $0 [--deb]"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      echo "Usage: $0 [--deb]" >&2
      exit 1
      ;;
  esac
  shift
done

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

if [ "$SKIP_BUILD" != "1" ]; then
  cargo build --release --locked -p getcat-app -p getcat-cli
fi
binary="target/release/getcat"
cli_binary="target/release/getcat-cli"
[ -x "$binary" ] || { echo "找不到 $binary" >&2; exit 1; }
[ -x "$cli_binary" ] || { echo "找不到 $cli_binary" >&2; exit 1; }

stage="$OUT_DIR/linux"
rm -rf "$stage"
mkdir -p "$stage"
cp "$binary" "$stage/getcat"
cp "$cli_binary" "$stage/getcat-cli"
cp LICENSE "$stage/LICENSE"
cp THIRD-PARTY.md "$stage/THIRD-PARTY.md"
strip "$stage/getcat"
strip "$stage/getcat-cli"
chmod 755 "$stage/getcat" "$stage/getcat-cli"

tarball="$OUT_DIR/GetCat-linux-$ARCH_LABEL.tar.gz"
cli_tarball="$OUT_DIR/getcat-cli-linux-$ARCH_LABEL.tar.gz"
rm -f "$tarball" "$cli_tarball"
tar -C "$stage" -cf - getcat getcat-cli LICENSE THIRD-PARTY.md | gzip -9 > "$tarball"
tar -C "$stage" -cf - getcat-cli LICENSE THIRD-PARTY.md | gzip -9 > "$cli_tarball"

echo "已生成 ${tarball}："
tar -tzvf "$tarball"
echo "已生成 ${cli_tarball}："
tar -tzvf "$cli_tarball"

if [ "$BUILD_DEB" = "1" ]; then
  if ! command -v dpkg-deb >/dev/null 2>&1; then
    echo "warning: dpkg-deb not found; skipping .deb package" >&2
  else
    case "$ARCH_LABEL" in
      x64|amd64) deb_arch="amd64" ;;
      arm64|aarch64) deb_arch="arm64" ;;
      *)
        echo "Unsupported ARCH_LABEL for .deb: $ARCH_LABEL (expected x64 or arm64)" >&2
        rm -rf "$stage"
        exit 1
        ;;
    esac

    # Single source of truth for version is [workspace.package].version in root Cargo.toml.
    version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
    [ -n "$version" ] || { echo "Could not read version from Cargo.toml" >&2; rm -rf "$stage"; exit 1; }

    deb_stage="$OUT_DIR/deb-stage"
    deb_file="$OUT_DIR/GetCat-linux-$ARCH_LABEL.deb"
    rm -rf "$deb_stage" "$deb_file"
    mkdir -p \
      "$deb_stage/DEBIAN" \
      "$deb_stage/usr/bin" \
      "$deb_stage/usr/share/applications" \
      "$deb_stage/usr/share/icons/hicolor/512x512/apps" \
      "$deb_stage/usr/share/doc/getcat"

    install -m 755 "$stage/getcat" "$deb_stage/usr/bin/getcat"
    if [ -x "$stage/getcat-cli" ]; then
      install -m 755 "$stage/getcat-cli" "$deb_stage/usr/bin/getcat-cli"
    fi

    icon_src="crates/getcat-app/assets/logo/getcat.png"
    [ -f "$icon_src" ] || { echo "Missing icon file: $icon_src" >&2; rm -rf "$stage" "$deb_stage"; exit 1; }
    install -m 644 "$icon_src" "$deb_stage/usr/share/icons/hicolor/512x512/apps/getcat.png"
    install -m 644 LICENSE "$deb_stage/usr/share/doc/getcat/copyright"
    install -m 644 THIRD-PARTY.md "$deb_stage/usr/share/doc/getcat/THIRD-PARTY.md"

    cat > "$deb_stage/usr/share/applications/top.catonthe.getcat.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Version=1.5
Name=GetCat
Comment=Native HTTP API client
Comment[zh_CN]=原生 HTTP 接口调试客户端
Comment[ja]=ネイティブ HTTP API クライアント
Exec=/usr/bin/getcat
Icon=getcat
Terminal=false
Categories=Development;Network;
Keywords=http;api;rest;request;
StartupWMClass=top.catonthe.getcat
EOF
    chmod 644 "$deb_stage/usr/share/applications/top.catonthe.getcat.desktop"

    cat > "$deb_stage/DEBIAN/control" <<EOF
Package: getcat
Version: ${version}
Section: devel
Priority: optional
Architecture: ${deb_arch}
Maintainer: finch-xu <https://github.com/finch-xu/GetCat>
Homepage: https://getcat.io
Depends: libc6 (>= 2.35), libfontconfig1, libvulkan1, libwayland-client0, libx11-xcb1, libxkbcommon0, libxkbcommon-x11-0
Description: Native, cross-platform HTTP API client built with Rust and GPUI
 GetCat is a GPU-rendered native HTTP API client supporting HTTP/1.1,
 HTTP/2, HTTP/3, gRPC, GraphQL, SSE, WebSocket, MQTT, and MCP with
 local JSON file storage and no account required.
EOF
    chmod 644 "$deb_stage/DEBIAN/control"

    dpkg-deb --build --root-owner-group "$deb_stage" "$deb_file"
    rm -rf "$deb_stage"
    echo "Built ${deb_file}:"
    dpkg-deb -I "$deb_file"
  fi
fi

rm -rf "$stage"
