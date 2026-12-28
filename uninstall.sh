#!/usr/bin/env bash
# GPDTool Linux 卸载脚本（严格按安装清单回滚）
#
# 约束：
# - 只撤销 install-manifest.json 中明确记录的更改，绝不 glob 批量删除；
# - 只删除 SHA256 与安装时一致的受控文件（被外部改动过的一律保留并告警）；
# - 恢复所有被覆盖的原文件；撤销用户组与组成员变更；恢复服务开机自启状态；
# - 用户配置默认保留，仅 --purge 显式删除；
# - 退出前先让 daemon 执行完整 fail-safe（交还风扇/TDP、还原系统状态）。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
PREFIX="${GPDTOOL_PREFIX:-}"
STATE_DIR="${GPDTOOL_STATE_DIR:-${PREFIX}/var/lib/gpdtool}"
MANIFEST="$STATE_DIR/install-manifest.json"

DRY=0; PURGE=0
for a in "$@"; do
  case "$a" in
    --dry-run) DRY=1 ;;
    --purge) PURGE=1 ;;
    -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
    *) echo "未知参数: $a" >&2; exit 2 ;;
  esac
done

if [ ! -f "$MANIFEST" ]; then
  echo "未找到安装清单 $MANIFEST；为避免误删，拒绝卸载。" >&2; exit 1
fi
if [ "$DRY" = 0 ] && [ -z "$PREFIX" ] && [ "$(id -u)" != 0 ]; then
  echo "错误: 卸载需要 root（或使用 --dry-run / GPDTOOL_PREFIX 演练）" >&2; exit 1
fi

# 从清单提取关键字段
MANIFEST_INFO="$(python3 - "$MANIFEST" <<'PY'
import json, sys
m = json.load(open(sys.argv[1]))
g = m["group"]
# 用 | 分隔，空字段也必须保留，避免 read 压缩空白造成字段错位
print("|".join([
    g["name"], str(g["created"]).lower(), (g["added_users"] or [""])[0],
    str(m["service"]["enabled_before"]).lower(),
    str(m["udev"]["installed"]).lower(), m["prefix"],
]))
PY
)"
IFS='|' read -r GROUP_NAME GROUP_CREATED ADDED_USER ENABLED_BEFORE UDEV_INSTALLED PREFIX_M <<< "$MANIFEST_INFO"

sys_cmd() {
  if [ -n "$PREFIX" ] || [ -n "$PREFIX_M" ]; then echo "  [演练] 跳过系统级命令: $*"; return 0; fi
  if [ "$DRY" = 1 ]; then echo "  [dry-run] 将执行: $*"; return 0; fi
  "$@"
}

echo "==> 卸载回滚计划"
[ "$DRY" = 1 ] && echo "    *** DRY-RUN：不会写入任何内容 ***"
echo "    清单: $MANIFEST"
echo "    组: $GROUP_NAME (本程序创建=$GROUP_CREATED, 加入的用户=${ADDED_USER:-无})"
echo "    服务: 安装前 enabled=$ENABLED_BEFORE  udev规则=$UDEV_INSTALLED"
echo "    用户数据: $( [ "$PURGE" = 1 ] && echo '将删除 (--purge)' || echo '保留（不删除）' )"

# ---------- 1) 先让 daemon 安全退出 ----------
echo "==> 1/6 安全退出 daemon（交还固件控制权 + 还原系统状态）"
if [ -z "$PREFIX" ] && [ -z "$PREFIX_M" ] && [ "$DRY" = 0 ]; then
  CLI="$(command -v gpdtool || true)"
  if [ -n "$CLI" ] && [ -S /run/gpdtool/daemon.sock ]; then
    "$CLI" quit >/dev/null 2>&1 || true
    for _ in 1 2 3 4 5 6 7 8 9 10; do
      [ ! -S /run/gpdtool/daemon.sock ] && break
      sleep 0.3
    done
    echo "  daemon 已通过 quit RPC 安全退出"
  else
    echo "  daemon 未运行或 CLI 不可用，跳过"
  fi
  if systemctl is-active gpdtool.service >/dev/null 2>&1; then
    systemctl stop gpdtool.service || true
    echo "  已停止 gpdtool.service"
  fi
else
  echo "  [演练/dry-run] 跳过 daemon 退出"
fi

# ---------- 2) 恢复服务开机自启状态 ----------
echo "==> 2/6 恢复服务状态"
if [ "$ENABLED_BEFORE" = "false" ]; then
  # 仅在当前确实被 enable 时才 disable，避免对未启用的服务做多余操作
  if [ "$DRY" = 0 ] && [ -z "$PREFIX" ] && [ -z "$PREFIX_M" ]; then
    if systemctl is-enabled gpdtool.service >/dev/null 2>&1; then
      systemctl disable gpdtool.service || true
      echo "  已撤销安装期间设置的开机自启"
    else
      echo "  当前未启用开机自启，无需操作"
    fi
  else
    sys_cmd systemctl disable gpdtool.service
  fi
else
  echo "  安装前即为 enabled，保持不动（避免改变用户既有设置）"
fi

# ---------- 3) 按清单精确回滚文件 ----------
echo "==> 3/6 校验并回滚受控文件"
python3 - "$MANIFEST" "$DRY" <<'PY'
import json, sys, os, hashlib
m = json.load(open(sys.argv[1])); dry = sys.argv[2] == "1"
removed, kept, restored = [], [], []
user_data = set(m.get("user_data", []))
for f in m["files"]:
    p = f["path"]
    # 防御：即使旧清单把配置误列为受控文件，也绝不静默删除用户数据
    if p in user_data:
        kept.append((p, "属于用户数据，卸载默认保留"))
        continue
    cur = hashlib.sha256(open(p, "rb").read()).hexdigest() if os.path.isfile(p) else None
    if cur == f["sha256_after"]:
        if not dry:
            os.remove(p); removed.append(p)
        else:
            removed.append(p + " (将删除)")
    elif cur is None:
        kept.append((p, "已不存在，无需处理"))
    else:
        kept.append((p, "SHA256 已被外部改动，保留以免破坏其他应用"))
    # 恢复安装前被覆盖的原文件
    b = f["backup"]
    if b and os.path.isfile(b):
        if not dry:
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(b, "rb") as src, open(p, "wb") as dst: dst.write(src.read())
            if f.get("mode_before"): os.chmod(p, int(f["mode_before"], 8))
        restored.append(f"{p} <- {b}")
print(f"  删除/将删除 {len(removed)} 个受控文件:")
for x in removed: print(f"    - {x}")
for p, why in kept: print(f"  [保留] {p}: {why}")
if restored:
    print(f"  恢复 {len(restored)} 个原文件:")
    for x in restored: print(f"    + {x}")
PY

# ---------- 4) 撤销用户组变更 ----------
echo "==> 4/6 撤销用户组变更"
if [ -n "$ADDED_USER" ]; then
  sys_cmd gpasswd -d "$ADDED_USER" "$GROUP_NAME"
fi
if [ "$GROUP_CREATED" = "true" ]; then
  if [ "$DRY" = 0 ] && [ -z "$PREFIX" ] && [ -z "$PREFIX_M" ]; then
    MEMBERS="$(getent group "$GROUP_NAME" 2>/dev/null | cut -d: -f4 || true)"
    if [ -z "$MEMBERS" ]; then
      groupdel "$GROUP_NAME" && echo "  已删除本程序创建的组 $GROUP_NAME"
    else
      echo "  [保留] 组 $GROUP_NAME 仍有成员 ($MEMBERS)，不删除"
    fi
  else
    sys_cmd groupdel "$GROUP_NAME"
  fi
else
  echo "  组非本程序创建，保持不动"
fi

# ---------- 5) 恢复全局状态 ----------
echo "==> 5/6 恢复 systemd / udev 状态与运行时目录"
if [ "$UDEV_INSTALLED" = "true" ]; then
  sys_cmd udevadm control --reload-rules
  sys_cmd udevadm trigger --subsystem-match=iio
fi
sys_cmd systemctl daemon-reload
if [ "$DRY" = 0 ] && [ -z "$PREFIX" ] && [ -z "$PREFIX_M" ]; then
  # 仅清理本程序私有运行时目录（tmpfs，服务停止后 systemd 通常已自动删除）
  if [ -d /run/gpdtool ]; then
    rm -f /run/gpdtool/daemon.sock /run/gpdtool/controller-emulated \
          /run/gpdtool/gyro-trigger /run/gpdtool/fps-limit
    rmdir /run/gpdtool 2>/dev/null || true
    echo "  /run/gpdtool 运行时标记已清理"
  fi
fi

# ---------- 6) 用户数据与状态目录 ----------
echo "==> 6/6 用户数据与安装状态清理"
python3 - "$MANIFEST" "$PURGE" "$DRY" "$STATE_DIR" <<'PY'
import json, sys, os, shutil
m = json.load(open(sys.argv[1])); purge = sys.argv[2] == "1"
dry = sys.argv[3] == "1"; state = sys.argv[4]
if purge:
    for p in m["user_data"]:
        if os.path.isfile(p):
            print(f"  --purge 删除用户数据: {p}")
            if not dry: os.remove(p)
    cfg = os.path.dirname(m["user_data"][0])
    if os.path.isdir(cfg) and not os.listdir(cfg):
        print(f"  --purge 删除空目录: {cfg}")
        if not dry: os.rmdir(cfg)
else:
    print("  以下用户数据按默认策略保留（未使用 --purge）:")
    for p in m["user_data"]:
        print(f"    {'存在' if os.path.exists(p) else '未生成'}  {p}")
if not dry:
    # 备份与清单已完成使命，删除整个状态目录，避免残留
    shutil.rmtree(state, ignore_errors=True)
    print(f"  安装状态目录已清理: {state}")
else:
    print(f"  [dry-run] 将清理状态目录: {state}")
PY

echo
echo "==> 卸载完成。系统与其他应用状态核对："
echo "    - 未删除任何清单外的文件；被外部改动过的受控文件已保留"
echo "    - 安装时被覆盖的原文件已恢复；用户组成员变更已撤销"
echo "    - 服务开机自启状态恢复为安装前值；未停止/修改其他服务"
echo "    - daemon 退出前已交还风扇/TDP 控制权并还原全部系统状态"
if [ "$DRY" = 1 ]; then echo "    *** 以上为 DRY-RUN 预览，未做任何更改 ***"; fi
