#!/usr/bin/env bash
# 从已构建的 release 二进制复现 Debian 包。
#
# 用法（在仓库根目录执行）：
#   cargo build --release --workspace
#   ./packaging/build-deb.sh
#   GPDTOOL_BUILD_DIR=/path/to/target/release ./packaging/build-deb.sh   # 用外部构建目录
#
# 产物：dist/gpdtool_0.1.0_amd64.deb
# 只依赖 dpkg-deb；不安装任何东西到当前系统， staging 目录在临时目录里。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="0.1.0"
ARCH="amd64"
NAME="gpdtool_${VERSION}_${ARCH}"
OUT="$ROOT/dist"
BUILD_DIR="${GPDTOOL_BUILD_DIR:-$ROOT/target/release}"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

for tool in dpkg-deb install du; do
  command -v "$tool" >/dev/null || { echo "缺少工具: $tool" >&2; exit 1; }
done

for b in gpdtool-cli gpdtool-daemon gpdtool-probe gpdtool-ui; do
  if [ ! -x "$BUILD_DIR/$b" ]; then
    echo "缺少构建产物 $BUILD_DIR/$b，请先 cargo build --release --workspace" >&2
    echo "（或用 GPDTOOL_BUILD_DIR 指向已有的 target/release）" >&2
    exit 1
  fi
done

PKG="$STAGE/$NAME"
mkdir -p \
  "$PKG/DEBIAN" \
  "$PKG/usr/bin" \
  "$PKG/usr/lib/systemd/system" \
  "$PKG/etc/gpdtool" \
  "$PKG/usr/share/doc/gpdtool" \
  "$PKG/var/lib/gpdtool"

# 可执行文件（注意 gpdtool-cli 安装名是 gpdtool）
install -m 0755 "$BUILD_DIR/gpdtool-daemon" "$PKG/usr/bin/gpdtool-daemon"
install -m 0755 "$BUILD_DIR/gpdtool-cli"    "$PKG/usr/bin/gpdtool"
install -m 0755 "$BUILD_DIR/gpdtool-probe"  "$PKG/usr/bin/gpdtool-probe"
install -m 0755 "$BUILD_DIR/gpdtool-ui"     "$PKG/usr/bin/gpdtool-ui"

# systemd unit（deb 版 ExecStart 指向 /usr/bin，与源码 install.sh 的 /usr/local/bin 不同）
install -m 0644 "$ROOT/packaging/deb/gpdtool.service" "$PKG/usr/lib/systemd/system/gpdtool.service"

# conffile：dpkg 管理，remove 保留、purge 删除；已存在且被修改时由 dpkg 走标准冲突提示
install -m 0644 "$ROOT/config/hardware-g1638-01.toml" "$PKG/etc/gpdtool/hardware.toml"

# 文档与版权
install -m 0644 "$ROOT/packaging/deb/copyright" "$PKG/usr/share/doc/gpdtool/copyright"
install -m 0644 "$ROOT/LICENSE"                 "$PKG/usr/share/doc/gpdtool/LICENSE"
install -m 0644 "$ROOT/README.md"               "$PKG/usr/share/doc/gpdtool/README.md"
install -m 0644 "$ROOT/docs/使用帮助.md"        "$PKG/usr/share/doc/gpdtool/使用帮助.md"

# DEBIAN 元数据
cp "$ROOT/packaging/deb/control"    "$PKG/DEBIAN/control"
cp "$ROOT/packaging/deb/conffiles"  "$PKG/DEBIAN/conffiles"
sed -i "s/^Installed-Size:.*/Installed-Size: $(du -sk "$PKG" | cut -f1)/" "$PKG/DEBIAN/control"
for s in postinst prerm postrm; do
  install -m 0755 "$ROOT/packaging/deb/$s" "$PKG/DEBIAN/$s"
  sh -n "$PKG/DEBIAN/$s"
done

# 校验 conffile 路径真实存在
while read -r c; do
  [ -f "$PKG$c" ] || { echo "conffiles 中的路径不存在: $c" >&2; exit 1; }
done < "$PKG/DEBIAN/conffiles"

# 规范化目录权限（Debian 包内目录一律 0755），属主由 --root-owner-group 处理
find "$PKG" -type d -exec chmod 0755 {} +

mkdir -p "$OUT"
dpkg-deb --build --root-owner-group "$PKG" "$OUT/${NAME}.deb"

echo
echo "==> 包信息"
dpkg-deb -I "$OUT/${NAME}.deb"
echo
echo "==> 包内文件"
dpkg-deb -c "$OUT/${NAME}.deb"
echo
echo "==> 完成: $OUT/${NAME}.deb"
