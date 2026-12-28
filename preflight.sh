#!/usr/bin/env bash
# GPDTool Linux 真机预检（只读，不修改任何文件/系统状态）
# 用法: ./preflight.sh        普通用户即可，用于确认真机条件
set -u

ROOT="$(cd "$(dirname "$0")" && pwd)"
ok=0; warn=0
mark() { printf '  [OK]   %s\n' "$1"; ok=$((ok+1)); }
miss() { printf '  [缺失] %s\n' "$1"; warn=$((warn+1)); }
info() { printf '  [信息] %s\n' "$1"; }
head_() { printf '\n== %s ==\n' "$1"; }

echo "GPDTool Linux 真机预检（只读）"
echo "时间: $(date -Is)"

head_ "1/7 机器识别"
PN="$(cat /sys/class/dmi/id/product_name 2>/dev/null || echo '?')"
SV="$(cat /sys/class/dmi/id/sys_vendor 2>/dev/null || echo '?')"
BV="$(cat /sys/class/dmi/id/bios_version 2>/dev/null || echo '?')"
info "sys_vendor=$SV  product_name=$PN  bios=$BV"
info "kernel=$(uname -r)  cpu=$(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ *//')"
if [ "$PN" = "G1638-01" ]; then mark "机型匹配 G1638-01 (GPD WIN Max 3)"; else miss "机型 $PN 与配置模板 G1638-01 不符，需重新核对 hardware.toml"; fi

head_ "2/7 提权能力"
info "当前 uid=$(id -u) user=$(id -un)"
if [ "$(id -u)" = 0 ]; then
  mark "已是 root"
elif sudo -n true >/dev/null 2>&1; then
  mark "sudo 可用"
else
  miss "当前无法提权；安装/探测请在真机终端用 sudo 执行，勿在受限容器中运行"
fi

head_ "3/7 关键设备节点（EC/输入注入）"
for f in /dev/port /dev/uinput /dev/uhid /dev/cpu/0/msr; do
  if [ -e "$f" ]; then mark "$f 存在"; else miss "$f 不存在"; fi
done
if [ -e /dev/port ]; then
  CFG=""
  [ -r "/boot/config-$(uname -r)" ] && CFG="/boot/config-$(uname -r)"
  if [ -n "$CFG" ] && grep -q '^CONFIG_DEVPORT=y' "$CFG"; then mark "内核 CONFIG_DEVPORT=y"; else info "内核配置不可读，若 /dev/port 打不开请检查 CONFIG_DEVPORT"; fi
fi

head_ "4/7 传感器与背光"
if ls /sys/bus/iio/devices/*/name 2>/dev/null | xargs -r grep -l 'bmi260' >/dev/null 2>&1; then
  mark "BMI260 IIO 陀螺仪已就绪"; else miss "未发现 BMI260 IIO 设备（体感/虚拟手柄不可用，不影响核心功能）"; fi
HWMON="$(ls /sys/class/hwmon/ 2>/dev/null | wc -l)"
info "hwmon 节点数: $HWMON"
for n in /sys/class/backlight/*; do
  [ -d "$n" ] && info "背光: $(basename "$n")  max=$(cat "$n/max_brightness" 2>/dev/null)  cur=$(cat "$n/brightness" 2>/dev/null)"
done
for n in /sys/class/power_supply/*; do
  [ -d "$n" ] && info "电源: $(basename "$n")  type=$(cat "$n/type" 2>/dev/null)  online=$(cat "$n/online" 2>/dev/null)"
done

head_ "5/7 systemd / GTK4 运行时"
if command -v systemctl >/dev/null && systemctl is-system-running >/dev/null 2>&1; then mark "systemd 正在运行"; else miss "systemd 不可用，daemon 服务方式不适用"; fi
if ldconfig -p 2>/dev/null | grep -q 'libgtk-4.so.1'; then mark "GTK4 运行时库存在（图形界面可运行）"; else miss "缺 libgtk-4.so.1，图形界面无法启动（CLI/daemon 不受影响）"; fi
info "DISPLAY=${DISPLAY:-未设置}  WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-未设置}  XDG_SESSION_TYPE=${XDG_SESSION_TYPE:-未设置}"

head_ "6/7 构建产物与脚本"
for b in gpdtool-daemon gpdtool-cli gpdtool-probe gpdtool-ui; do
  if [ -x "$ROOT/target/release/$b" ]; then mark "$b 已构建 ($(du -h "$ROOT/target/release/$b" | cut -f1))"; else miss "$b 未构建，需 cargo build --release --offline"; fi
done
for s in install.sh uninstall.sh preflight.sh systemd/gpdtool.service config/hardware-g1638-01.toml; do
  [ -f "$ROOT/$s" ] && mark "$s 存在" || miss "$s 缺失"
done

head_ "7/7 现有安装痕迹（应为全无）"
if [ -f /var/lib/gpdtool/install-manifest.json ]; then miss "已有安装清单，说明此前安装过，请先 sudo ./uninstall.sh"; else mark "无安装清单（干净状态）"; fi
if ls /usr/local/bin/gpdtool* >/dev/null 2>&1; then miss "/usr/local/bin/gpdtool* 已存在，install.sh 会备份并覆盖"; else mark "/usr/local/bin 下无同名二进制"; fi
ST="$(systemctl is-enabled gpdtool.service 2>/dev/null || true)"
info "gpdtool.service: ${ST:-not-found}"

echo
echo "== 预检结论 =="
echo "   OK 项: $ok   需关注项: $warn"
if [ "$warn" -gt 0 ]; then
  echo "   存在缺失项，建议先处理；核心功能（daemon/CLI）通常仍可安装验证。"
else
  echo "   条件齐备，可直接进入安装演练。"
fi
echo "   本脚本只读，未修改任何文件或系统状态。"
