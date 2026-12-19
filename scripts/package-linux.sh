#!/usr/bin/env bash
# Linux 打包：构建 getcat 与 getcat-cli 的 release 二进制，strip 后连同 LICENSE 与 THIRD-PARTY.md 打成 tar.gz。
#
#   OUT_DIR     输出目录（默认 dist）
#   ARCH_LABEL  文件名里的架构后缀（默认 x64）
#   SKIP_BUILD  1 = 跳过 cargo build
#
# 产物：
#   $OUT_DIR/GetCat-linux-$ARCH_LABEL.tar.gz       内含 getcat、getcat-cli、LICENSE 与 THIRD-PARTY.md（无子目录）。
#   $OUT_DIR/getcat-cli-linux-$ARCH_LABEL.tar.gz   独立 CLI 包，内含 getcat-cli、LICENSE 与 THIRD-PARTY.md（无子目录）。
# 二进制必须叫 getcat：应用内更新器解包后按当前可执行文件名找新文件来替换。
set -euo pipefail

OUT_DIR="${OUT_DIR:-dist}"
ARCH_LABEL="${ARCH_LABEL:-x64}"
SKIP_BUILD="${SKIP_BUILD:-0}"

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
rm -rf "$stage"

echo "已生成 ${tarball}："
tar -tzvf "$tarball"
echo "已生成 ${cli_tarball}："
tar -tzvf "$cli_tarball"
