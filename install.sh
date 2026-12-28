#!/usr/bin/env bash
# GPDTool Linux 安装脚本（可审计、可回滚）
#
# 核心约束：安装过程中的**每一次文件系统更改都被记录**，包括修改前的
# SHA256/权限/备份位置，写入 /var/lib/gpdtool/install-manifest.json。
# uninstall.sh 只依据该清单回滚，绝不猜测或批量删除。
#
# 用法：
#   sudo ./install.sh                 安装（默认不装 udev 规则）
#   sudo ./install.sh --dry-run       仅列出将要做的全部更改，不写任何东西
#   sudo ./install.sh --audit         校验已安装文件的完整性与漂移，输出变更报告
#   sudo ./install.sh --rollback      按清单回滚到安装前状态（不删用户数据）
#   sudo ./install.sh --with-udev     额外安装 udev 规则（会改变 /dev 节点属组，见下方风险说明）
#   GPDTOOL_PREFIX=/tmp/sandbox ./install.sh --dry-run   在隔离前缀下演练
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
PREFIX="${GPDTOOL_PREFIX:-}"
STATE_DIR="${GPDTOOL_STATE_DIR:-${PREFIX}/var/lib/gpdtool}"
MANIFEST="$STATE_DIR/install-manifest.json"
BACKUP_DIR="$STATE_DIR/backup"

DRY=0; AUDIT=0; ROLLBACK=0; WITH_UDEV=0; NO_GROUP=0
for a in "$@"; do
  case "$a" in
    --dry-run) DRY=1 ;;
    --audit) AUDIT=1 ;;
    --rollback) ROLLBACK=1 ;;
    --with-udev) WITH_UDEV=1 ;;
    --no-group) NO_GROUP=1 ;;
    -h|--help) sed -n '2,18p' "$0"; exit 0 ;;
    *) echo "未知参数: $a" >&2; exit 2 ;;
  esac
done

# 路径加安装前缀（用于隔离演练）
p() { printf '%s%s' "$PREFIX" "$1"; }

sha() { sha256sum "$1" 2>/dev/null | cut -d' ' -f1 || true; }
mode() { stat -c '%a' "$1" 2>/dev/null || true; }

# 系统级命令：演练前缀下一律跳过，避免污染真实系统
sys_cmd() {
  if [ -n "$PREFIX" ]; then echo "  [演练] 跳过系统级命令: $*"; return 0; fi
  "$@"
}

# ---------- 审计模式 ----------
if [ "$AUDIT" = 1 ]; then
  if [ ! -f "$MANIFEST" ]; then echo "未找到安装清单 $MANIFEST（可能未安装或已卸载）"; exit 1; fi
  python3 - "$MANIFEST" <<'PY'
import json, sys, os, hashlib
m = json.load(open(sys.argv[1]))
print("=" * 68)
print("GPDTool 安装变更审计报告")
print("=" * 68)
print(f"安装时间 : {m['installed_at']}")
print(f"安装清单 : {sys.argv[1]}")
print(f"备份目录 : {m['backup_dir']}")
print(f"安装前缀 : {m['prefix'] or '(真实系统 /)'}")
print()
print("— 受控文件（仅这些文件由本程序安装）—")
drift = 0
for f in m["files"]:
    path = f["path"]
    cur = hashlib.sha256(open(path, "rb").read()).hexdigest() if os.path.isfile(path) else None
    if cur == f["sha256_after"]:
        state = "OK 一致"
    elif cur is None:
        state = "缺失"; drift += 1
    else:
        state = "已漂移（被外部修改）"; drift += 1
    before = f["sha256_before"] or "原本不存在"
    print(f"  [{state}] {path}")
    print(f"      安装前: {before[:16]}…  安装后: {f['sha256_after'][:16]}…  备份: {f['backup'] or '无'}")
print()
print("— 系统级更改 —")
g = m["group"]
print(f"  用户组    : {g['name']}  由本程序创建={g['created']}  加入的用户={g['added_users'] or '无'}")
s = m["service"]
print(f"  服务      : 安装前 enabled={s['enabled_before']} active={s['active_before']}")
print(f"  udev 规则 : {'已安装' if m['udev']['installed'] else '未安装（默认，零全局副作用）'}")
print(f"  全局操作  : {', '.join(m['global_effects']) or '无'}")
print()
print("— 用户数据（卸载默认保留，仅 --purge 删除）—")
created = m.get("install_created_configs", [])
for d in m["user_data"]:
    tag = "（由安装创建的默认配置）" if d in created else ""
    print(f"  {'存在' if os.path.exists(d) else '尚未生成'}  {d}{tag}")
print()
print(f"漂移/缺失项: {drift}")
print("提示: install.sh --audit 只读；uninstall.sh 会按本清单精确回滚。")
PY
  exit 0
fi

# ---------- 回滚模式（复用卸载脚本） ----------
if [ "$ROLLBACK" = 1 ]; then
  exec "$ROOT/uninstall.sh"
fi

# ---------- 权限检查 ----------
if [ "$DRY" = 0 ] && [ -z "$PREFIX" ] && [ "$(id -u)" != 0 ]; then
  echo "错误: 安装需要 root（或使用 --dry-run / GPDTOOL_PREFIX 演练）" >&2; exit 1
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
ACTIONS="$TMP/actions.ndjson"; : > "$ACTIONS"
BACKUPS="$TMP/backups.ndjson"; : > "$BACKUPS"
# 已有清单中受控文件的哈希：重复安装时，本程序上一次安装的旧版本
# 不算"安装前原文件"，不应备份并在卸载时恢复，否则卸载后会有旧二进制残留。
OLD_SHAS="$TMP/old-shas"
if [ -f "$MANIFEST" ]; then
  python3 - "$MANIFEST" > "$OLD_SHAS" <<'PY'
import json, sys
for f in json.load(open(sys.argv[1]))["files"]:
    print(f["sha256_after"])
PY
else
  : > "$OLD_SHAS"
fi

# 记录一条安装动作（安装前 sha256 / 权限 / 备份文件）
record_action() {
  local path="$1" src="$2" destmode="$3"
  local abs; abs="$(p "$path")"
  local before_b="" before_m="" backup_rel=""
  if [ -e "$abs" ]; then
    before_b="$(sha "$abs")"; before_m="$(mode "$abs")"
    if [ "$DRY" = 0 ] && ! grep -qxF "$before_b" "$OLD_SHAS"; then
      local bname; bname="$(printf '%s' "$path" | tr '/' '_')"
      backup_rel="$BACKUP_DIR/$bname"
      mkdir -p "$(dirname "$backup_rel")"
      # 不用 cp -a：保留 mtime/utime 会被部分环境的沙箱策略拒绝。
      # 只需内容 + 权限即可完整恢复原文件，时间戳不属于安装变更。
      python3 - "$abs" "$backup_rel" "$before_m" <<'PY'
import sys, os
import shutil
shutil.copyfile(sys.argv[1], sys.argv[2])
if sys.argv[3]:
    os.chmod(sys.argv[2], int(sys.argv[3], 8))
PY
      printf '{"path":"%s","backup":"%s"}\n' "$abs" "$backup_rel" >> "$BACKUPS"
    elif [ "$DRY" = 0 ]; then
      echo "         旧文件为本程序上次安装的版本，不备份（卸载时直接删除）"
    fi
  fi
  local after_b; after_b="$(sha "$src")"
  local act="created"; [ -n "$before_b" ] && act="overwritten"
  printf '{"path":"%s","source":"%s","mode":"%s","action":"%s","sha256_before":%s,"mode_before":%s,"sha256_after":"%s","backup":%s}\n' \
    "$abs" "$src" "$destmode" "$act" \
    "$( [ -n "$before_b" ] && printf '"%s"' "$before_b" || printf 'null' )" \
    "$( [ -n "$before_m" ] && printf '"%s"' "$before_m" || printf 'null' )" \
    "$after_b" \
    "$( [ -n "$backup_rel" ] && printf '"%s"' "$backup_rel" || printf 'null' )" >> "$ACTIONS"
  echo "  [$act] $abs  (${before_b:-原本不存在} -> ${after_b:0:16}…)  mode=$destmode"
  if [ -n "$backup_rel" ]; then echo "         原文件已备份: $backup_rel"; fi
}

echo "==> 安装计划（以下为全部将被更改的路径）"
if [ "$DRY" = 1 ]; then echo "    *** DRY-RUN：不会写入任何内容 ***"; fi
if [ -n "$PREFIX" ]; then echo "    *** 隔离前缀: $PREFIX（系统级命令将跳过）***"; fi

# 1) 二进制
BIN_LIST=(
  "/usr/local/bin/gpdtool-daemon:$ROOT/target/release/gpdtool-daemon:0755"
  "/usr/local/bin/gpdtool:$ROOT/target/release/gpdtool-cli:0755"
  "/usr/local/bin/gpdtool-probe:$ROOT/target/release/gpdtool-probe:0755"
)
[ -f "$ROOT/target/release/gpdtool-ui" ] && BIN_LIST+=("/usr/local/bin/gpdtool-ui:$ROOT/target/release/gpdtool-ui:0755")
for item in "${BIN_LIST[@]}"; do
  IFS=: read -r path src dm <<< "$item"
  if [ ! -f "$src" ]; then echo "缺少构建产物 $src，请先 cargo build --release" >&2; exit 1; fi
  record_action "$path" "$src" "$dm"
done

# 2) 配置目录与默认硬件配置（已存在则绝不覆盖）
CFG_DIR="$(p /etc/gpdtool)"
echo "  [mkdir -p] $CFG_DIR"
HW_DEST="$CFG_DIR/hardware.toml"
if [ -e "$HW_DEST" ]; then
  echo "  [保留] $HW_DEST 已存在，不覆盖（用户数据）"
else
  # 这是「安装时生成的默认配置」，但用户会探测 EC 寄存器后改写它，
  # 因此归入 user_data：卸载默认保留，仅 --purge 才删除，绝不静默丢失用户数据。
  echo "  [created] $HW_DEST  <- $ROOT/config/hardware-g1638-01.toml（用户数据，卸载默认保留）"
  if [ "$DRY" = 0 ]; then
    mkdir -p "$(dirname "$HW_DEST")"
    cp "$ROOT/config/hardware-g1638-01.toml" "$HW_DEST"
    chmod 0644 "$HW_DEST"
  fi
fi

# 3) systemd unit
record_action "/etc/systemd/system/gpdtool.service" "$ROOT/systemd/gpdtool.service" "0644"

# 4) udev 规则：默认不安装（会全局改变 /dev/uinput 等节点属组，影响其他应用）
if [ "$WITH_UDEV" = 1 ]; then
  echo "  [警告] --with-udev 会改变 /dev/uinput、/dev/uhid、IIO 节点属组，可能影响 ydotool / Steam Input / Handheld Daemon 等"
  record_action "/etc/udev/rules.d/99-gpdtool.rules" "$ROOT/udev/99-gpdtool.rules" "0644"
else
  echo "  [跳过] udev 规则（默认不安装：daemon 以 root 运行，无需改写 /dev 节点权限，零全局副作用）"
fi

if [ "$DRY" = 1 ]; then
  echo
  echo "==> DRY-RUN 结束：共 $(wc -l < "$ACTIONS") 个文件更改，另有组/服务/全局操作如下（不执行）："
  echo "    - 创建系统组 gpdtool 并将 ${SUDO_USER:-$USER} 加入（卸载时撤销）"
  echo "    - systemctl daemon-reload"
  [ "$WITH_UDEV" = 1 ] && echo "    - udevadm control --reload-rules"
  echo "    - 不改开机自启状态；不启动服务；不改任何现有服务/应用配置"
  exit 0
fi

# ---------- 实际安装 ----------
mkdir -p "$STATE_DIR" "$BACKUP_DIR" "$(p /usr/local/bin)" "$(p /etc/systemd/system)" "$CFG_DIR"
[ "$WITH_UDEV" = 1 ] && mkdir -p "$(p /etc/udev/rules.d)"

python3 - "$ACTIONS" <<'PY'
import json, sys, os, shutil
for line in open(sys.argv[1]):
    a = json.loads(line)
    os.makedirs(os.path.dirname(a["path"]), exist_ok=True)
    # 原子替换：Linux 禁止写入正在执行的二进制（ETXTBSY / Text file busy），
    # 但允许 rename 覆盖它——运行中的进程继续持有旧 inode，服务重启后生效。
    # 这样重复安装无需先停 daemon，也不会留下半成品文件。
    tmp = a["path"] + ".gpdtool-tmp"
    try:
        shutil.copyfile(a["source"], tmp)
        os.chmod(tmp, int(a["mode"], 8))
        os.replace(tmp, a["path"])
    finally:
        if os.path.exists(tmp): os.unlink(tmp)
PY

# 系统组（供 socket 0660 访问控制）；记录是否为本次创建
GROUP_NAME=gpdtool; GROUP_CREATED=false; ADDED_USER=""
if [ "$NO_GROUP" = 0 ] && [ -z "$PREFIX" ]; then
  if ! getent group "$GROUP_NAME" >/dev/null; then
    groupadd --system "$GROUP_NAME" && GROUP_CREATED=true
    echo "  [groupadd] $GROUP_NAME（本次创建）"
  else
    echo "  [保留] 组 $GROUP_NAME 已存在，未创建"
  fi
  TARGET_USER="${SUDO_USER:-${USER:-}}"
  if [ -n "$TARGET_USER" ] && id "$TARGET_USER" >/dev/null 2>&1; then
    if ! id -nG "$TARGET_USER" | tr ' ' '\n' | grep -qx "$GROUP_NAME"; then
      usermod -aG "$GROUP_NAME" "$TARGET_USER" && ADDED_USER="$TARGET_USER"
      echo "  [usermod] $TARGET_USER 加入 $GROUP_NAME（卸载时撤销）"
    fi
  fi
elif [ "$NO_GROUP" = 0 ]; then
  echo "  [演练] 跳过 groupadd/usermod"
fi

ENABLED_BEFORE=false; ACTIVE_BEFORE=false
if [ -z "$PREFIX" ]; then
  systemctl is-enabled gpdtool.service >/dev/null 2>&1 && ENABLED_BEFORE=true || true
  systemctl is-active gpdtool.service >/dev/null 2>&1 && ACTIVE_BEFORE=true || true
fi

sys_cmd systemctl daemon-reload
[ "$WITH_UDEV" = 1 ] && sys_cmd udevadm control --reload-rules

# ---------- 写清单 ----------
python3 - "$ACTIONS" "$MANIFEST" "$STATE_DIR" "$BACKUP_DIR" "$PREFIX" "$GROUP_CREATED" "$ADDED_USER" "$ENABLED_BEFORE" "$ACTIVE_BEFORE" "$WITH_UDEV" <<'PY'
import json, sys, os, datetime
actions, manifest, state, backup, prefix = sys.argv[1:6]
gcreated, added, en_before, act_before, with_udev = sys.argv[6:11]
files = [json.loads(l) for l in open(actions) if l.strip()]
effects = ["systemctl daemon-reload"]
if with_udev == "1": effects.append("udevadm control --reload-rules")

# 重复安装：必须在覆盖清单前继承旧清单里的「安装前状态」，
# 否则会把本程序创建的组/组成员、开机自启误记成用户既有设置，卸载时永久残留。
old = json.load(open(manifest)) if os.path.isfile(manifest) else None
created_bool = gcreated == "true"
added_user = added
en_before_bool = en_before == "true"
act_before_bool = act_before == "true"
udev_bool = with_udev == "1"
if old:
    og = old.get("group", {})
    if og.get("created"): created_bool = True
    if og.get("added_users"): added_user = og["added_users"][0]
    osvc = old.get("service", {})
    if osvc.get("enabled_before"): en_before_bool = True
    if osvc.get("active_before"): act_before_bool = True
    if old.get("udev", {}).get("installed"):
        udev_bool = True
        if with_udev != "1":
            # 本次未带 --with-udev 也要保留旧规则记录，保证卸载能按 SHA 精确删除
            for f in old["files"]:
                if "99-gpdtool.rules" in f["path"] and all(x["path"] != f["path"] for x in files):
                    files.append(f)

m = {
    "schema": 1,
    "program": "gpdtool-linux",
    "installed_at": datetime.datetime.now().astimezone().isoformat(),
    "installer": "install.sh v2 (auditable)",
    "prefix": prefix,
    "state_dir": state,
    "backup_dir": backup,
    "files": files,
    "dirs": [os.path.join(prefix, "etc/gpdtool"), os.path.join(prefix, "usr/local/bin")],
    "group": {"name": "gpdtool", "created": created_bool,
              "added_users": [added_user] if added_user else []},
    "service": {"unit": "gpdtool.service", "enabled_before": en_before_bool,
                "active_before": act_before_bool, "started_by_installer": False},
    "udev": {"installed": udev_bool,
             "path": os.path.join(prefix, "etc/udev/rules.d/99-gpdtool.rules")},
    "global_effects": effects,
    "user_data": [os.path.join(prefix, "etc/gpdtool/hardware.toml"),
                  os.path.join(prefix, "etc/gpdtool/profile.toml")],
    # 安装时生成的默认配置，属于用户数据，卸载默认保留
    "install_created_configs": [os.path.join(prefix, "etc/gpdtool/hardware.toml")],
    "runtime_dir": "/run/gpdtool",
}
os.makedirs(state, exist_ok=True)
with open(manifest, "w") as f: json.dump(m, f, indent=2, ensure_ascii=False)
print(f"  清单已写入 {manifest}")
PY

echo
echo "==> 安装完成。所有更改已记录，可用 ./install.sh --audit 查看/校验。"
if [ -z "$PREFIX" ] && systemctl is-active gpdtool.service >/dev/null 2>&1; then
  echo "    [注意] 检测到 gpdtool.service 正在运行，仍在使用旧二进制/旧 unit，请执行："
  echo "           sudo systemctl daemon-reload && sudo systemctl restart gpdtool"
fi
echo "    1) sudo gpdtool-probe > probe-report.json 探测 EC 寄存器并填入 /etc/gpdtool/hardware.toml"
echo "    2) 开机自启: systemctl enable --now gpdtool  （或 gpdtool autostart on）"
echo "    3) 图形界面: gpdtool-ui   |   变更审计: gpdtool changes   |   安全退出: gpdtool quit"
echo "    4) 完整卸载: sudo ./uninstall.sh   （--purge 才会删除用户配置）"
