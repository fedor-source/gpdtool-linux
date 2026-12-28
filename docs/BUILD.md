# 构建指南

## 1. 环境要求

| 项 | 要求 |
| --- | --- |
| Rust | stable（edition 2021，含 cargo） |
| GTK4 开发库 | `libgtk-4-dev` + `pkg-config`（仅 `crates/ui` 需要） |
| 打包 | `dpkg-deb`（构建 `.deb` 时） |
| 运行 | Linux + systemd；目标机型 `G1638-01`；内核 `CONFIG_DEVPORT=y` |

Ubuntu / Debian：

```bash
sudo apt install build-essential pkg-config libgtk-4-dev dpkg-dev
```

> 若没有 root 权限安装 `libgtk-4-dev`，可把官方 `.deb` 解包到用户目录，再用 `PKG_CONFIG_PATH` / `LIBRARY_PATH` 指向解包后的 `.pc` 与 `.so`：这是本项目开发期的做法，开发库只用于**编译期**，不进入系统、也不是本软件的安装包。

## 2. 普通构建

```bash
cd gpdtool-linux        # 或你 clone 时指定的目录名
cargo build --release --workspace
cargo test  --workspace
```

编译产物在 `target/release/`：

| 产物 | 安装后的名字 |
| --- | --- |
| `gpdtool-daemon` | `gpdtool-daemon` |
| `gpdtool-cli` | `gpdtool` |
| `gpdtool-probe` | `gpdtool-probe` |
| `gpdtool-ui` | `gpdtool-ui` |

`Cargo.toml` 的 `[profile.release]` 开了 `lto = "thin"` 与 `strip = true`，产物较小；workspace 有 5 个 crate：`core`（配置/EC/IPC/策略/陀螺仪）、`daemon`、`cli`、`ui`、`probe`（严格只读）。

## 3. 离线构建（依赖固化）

仓库**不入库** `vendor/`（第三方 crate 源码，约 146 MB），`Cargo.lock` 已锁定全部版本。需要离线构建时：

```bash
# 联网环境执行一次，生成 vendor/ 与 .cargo/config.toml
cargo vendor

mkdir -p .cargo
cargo vendor | tee .cargo/config.toml     # 输出即为 [source.crates-io] 替换配置

# 离线构建
cargo build --offline --release --workspace
cargo test  --offline --workspace
```

`.cargo/config.toml` 形如：

```toml
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
```

`vendor/` 与 `target/`、`dist/` 均在 `.gitignore` 中，不会污染仓库。

## 4. 打包 deb

```bash
cargo build --release --workspace
./packaging/build-deb.sh
# => dist/gpdtool_0.1.0_amd64.deb
```

详见 [`../packaging/README.md`](../packaging/README.md)。

## 5. 真机预检与安装

```bash
./preflight.sh                  # 7 组只读检查，不修改任何文件/系统状态
sudo ./install.sh --dry-run     # 列出全部将更改的路径
sudo ./install.sh
sudo ./install.sh --audit       # 完整性/漂移校验
```

完整部署、启用/关闭、卸载流程见 [`使用帮助.md`](使用帮助.md)。

## 6. 开发期踩过的坑（改代码前请读）

1. **TOML 顶层字段顺序**：`hardware.toml` 的 `tdp_min_mw` 等顶层字段必须写在所有 `[表]` / `[[数组表]]` 之前，否则会被归进最后一个表，解析报 `missing field tdp_min_mw`，daemon 起不来、socket 不出现。`crates/core/src/hardware.rs` 有回归测试覆盖。
2. **配置失败要降级而非崩溃**：`State::init()` 读配置失败时使用内置安全配置（所有 EC 寄存器 `None`、写入禁用），保证崩溃/坏配置也能安全退出。
3. **socket 权限**：`RuntimeDirectoryMode=0750` + socket 默认 `root:root` 会让桌面用户连不上。unit 用 `Group=gpdtool`，daemon 通过 `getgrnam` + `chown(sock, 0, gid)` 修正；登录会话需重新登录才能刷新组。
4. **重启竞态**：`Type=simple` 的 `systemctl restart` 返回早于 daemon 完成 bind，CLI 会拿到 `os error 2`。`crates/core/src/ipc.rs` 的 `connect_with_retry`（8×150ms，仅对 `NotFound`/`ConnectionRefused` 重试，权限错误立即返回）由 CLI/UI 共用。
5. **覆盖运行中的二进制**：Linux 禁止写正在执行的文件（`ETXTBSY` / `Text file busy`），但允许 `rename` 覆盖。`install.sh` 用 `path.gpdtool-tmp` → `os.replace()` 原子替换。
6. **GTK4 UI**：CSS 需显式禁用主题默认 `background-image` / `box-shadow`，并给 `button label`、`:active` / `:checked` / `:disabled` 显式设色，否则白底浅字看不清。
7. **不要强开错板型的内核模块**：本机 `gpd-fan` 不带 `G1638-01` DMI 条目，`modprobe gpd_fan gpd_fan_board=win5` 之类强开是错误的；风扇转速走 `/dev/port` 的 EC 只读通路（见 [`HARDWARE.md`](HARDWARE.md)）。

## 7. 测试

```bash
cargo test --offline --workspace
```

当前 16/16 通过，覆盖：硬件配置解析与降级、IPC 连接重试、JSON-RPC 方法表、策略计算等。改动核心逻辑时请补对应单元测试。
