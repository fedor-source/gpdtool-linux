# Debian 打包说明

本项目提供两种安装方式，**互斥，不要在同一台机器上混用**：

| 方式 | 二进制路径 | systemd unit | 管理方 |
| --- | --- | --- | --- |
| `install.sh`（源码，可审计回滚） | `/usr/local/bin/gpdtool*` | `/etc/systemd/system/gpdtool.service` | `/var/lib/gpdtool/install-manifest.json` |
| `gpdtool_0.1.0_amd64.deb` | `/usr/bin/gpdtool*` | `/usr/lib/systemd/system/gpdtool.service` | dpkg |

deb 路径遵循 Debian 规范（`/usr/local` 不属于任何软件包），因此 `packaging/deb/gpdtool.service` 与 `systemd/gpdtool.service` **唯一差异是 `ExecStart` 路径**。

## 复现构建

在仓库根目录：

```bash
cargo build --release --workspace        # 需要 libgtk-4-dev
cargo test --workspace
./packaging/build-deb.sh                 # 产物 dist/gpdtool_0.1.0_amd64.deb
```

脚本只读取 `target/release/` 的 4 个二进制与仓库里的源码/配置/文档，在临时目录组装 staging 后用 `dpkg-deb --build --root-owner-group` 生成包，**不改动当前系统**，无需 root 或 fakeroot。若二进制在别处，用 `GPDTOOL_BUILD_DIR` 指向已有的 `target/release`：

```bash
GPDTOOL_BUILD_DIR=/path/to/gpdtool-linux/target/release ./packaging/build-deb.sh
```

脚本会校验 4 个二进制存在、`sh -n` 检查 3 个 maintainer scripts、核对 conffiles 路径，最后打印 `dpkg-deb -I` 与 `dpkg-deb -c` 结果。

## 包内文件布局

| 路径 | 说明 |
| --- | --- |
| `/usr/bin/gpdtool-daemon` | root systemd 守护进程 |
| `/usr/bin/gpdtool` | CLI（由 `gpdtool-cli` 编译产物改名） |
| `/usr/bin/gpdtool-probe` | 只读硬件/EC 探测工具 |
| `/usr/bin/gpdtool-ui` | GTK4 控制面板 |
| `/usr/lib/systemd/system/gpdtool.service` | unit，含 `ExecStopPost` 进程外 fail-safe |
| `/etc/gpdtool/hardware.toml` | **conffile**：dpkg 管理，remove 保留、purge 删除 |
| `/usr/share/doc/gpdtool/` | `copyright`、`LICENSE`、`README.md`、`使用帮助.md` |
| `/var/lib/gpdtool/` | maintainer scripts 的组状态标记（`.deb-created-group` / `.deb-added-user`） |

**默认不安装 udev 规则**（与源码安装一致）：daemon 以 root 运行，不需要改写 `/dev/uinput`、`/dev/uhid` 的全局属组，避免影响其他应用。

## maintainer scripts 行为

| 脚本 | 时机 | 动作 |
| --- | --- | --- |
| `postinst configure` | 安装/升级完成 | 创建 `gpdtool` 系统组（记录是否由本包创建）、把 `SUDO_USER` 加入该组（记录具体用户）、`systemctl daemon-reload`；**不 enable、不 start**；打印启用提示 |
| `prerm remove` | 卸载/降级前 | `gpdtool quit` 触发 Rust 侧 `SafetyGuard`（逆序还原 `ChangeTracker` + 交还 EC 固件）；`systemctl stop/disable` 让 `ExecStopPost` 再兜底一次 |
| `postrm remove` | 卸载后 | 只撤销 postinst 记录的那一条组成员关系与那个组；`daemon-reload`；**保留 `/etc/gpdtool/`** |
| `postrm purge` | purge | 上述动作 + 只删 `hardware.toml` / `profile.toml` 两个已知文件（不 glob、不 `rm -rf`），目录空则 `rmdir` |

升级（`prerm upgrade`）不主动停服务：dpkg 以原子替换方式换二进制，服务下次重启时用新版本。

## 依赖与适用发行版

`Depends` 由 `dpkg-shlibdeps` 从实际二进制计算得出：

```
libc6 (>= 2.39), libgcc-s1 (>= 4.2), libglib2.0-0t64 (>= 2.54.0) | libglib2.0-0,
libgtk-4-1 (>= 4.0.0), systemd, adduser
```

`libglib2.0-0t64` 是 Ubuntu 24.04+/Debian 13+ 的 64 位时间迁移包名，alternatives 里保留 Debian 旧名 `libglib2.0-0`。`libc6 (>= 2.39)` 意味着二进制适用于 Ubuntu 24.04+ / Debian 13+ 等较新发行版；更老的系统请从源码编译。

`Recommends: ryzenadj`（TDP 下发，非必需但强烈建议），`Suggests` 里是可选功能后端（gamescope、mangohud、pipewire、wlr-randr、grim、wvkbd）。

## 安装 / 卸载

```bash
sudo apt install ./dist/gpdtool_0.1.0_amd64.deb
sudo systemctl enable --now gpdtool     # 或 gpdtool autostart on
gpdtool-ui
gpdtool status
gpdtool quit                            # 安全退出并交还控制权

sudo apt remove gpdtool                 # 保留 /etc/gpdtool/
sudo apt purge gpdtool                  # 连同配置一起删除
```

## 发布信息（已填妥）

- `packaging/deb/control` 的 `Maintainer:` 与 `packaging/deb/copyright` 的 `Upstream-Contact:` 为 `335621775@qq.com`
- `packaging/deb/copyright` 的 `Source:` 为 `https://github.com/fedor-source/gpdtool-linux`
- 若改了版本，同步修改 `Cargo.toml` 的 `workspace.package.version`、`packaging/deb/control` 的 `Version`、`packaging/build-deb.sh` 的 `VERSION`、`CHANGELOG.md`

## 校验

```bash
dpkg-deb -I dist/gpdtool_0.1.0_amd64.deb     # 元数据
dpkg-deb -c dist/gpdtool_0.1.0_amd64.deb     # 文件清单与权限
for s in packaging/deb/postinst packaging/deb/prerm packaging/deb/postrm; do sh -n "$s"; done
```
