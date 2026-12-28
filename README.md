# GPDTool for Linux

**GPD WIN Max 3（`G1638-01`）上的开源硬件控制台 —— Windows GPDTool 的 Linux/Rust 复刻。**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Language](https://img.shields.io/badge/Rust-2021-orange.svg)](Cargo.toml)
[![UI](https://img.shields.io/badge/UI-GTK4-green.svg)](crates/ui)
[![Platform](https://img.shields.io/badge/Platform-Linux%20%2F%20systemd-lightgrey.svg)](systemd/gpdtool.service)

> **English TL;DR** — An open-source reimplementation of GPD's Windows `GPDTool` for the GPD WIN Max 3 under Linux. A Rust `systemd` daemon owns all hardware access (EC I/O ports `0x4E/0x4F`, hwmon, IIO, sysfs), exposing a line-delimited JSON-RPC 2.0 API over a Unix socket to a GTK4 control panel and a CLI. It controls TDP/PL1-PL2, fan curves, brightness, volume, refresh rate, FPS limit, OSD and BMI260 gyro-to-gamepad injection. **Hard constraint: registers that have not been verified on real hardware are never written to the EC**, and on quit / crash / uninstall the fan and power control is handed back to the system firmware with all side effects rolled back.

---

## 目录

- [为什么做这个](#为什么做这个)
- [核心设计：三重交还机制](#核心设计三重交还机制)
- [功能](#功能)
- [架构](#架构)
- [快速开始](#快速开始)
- [从源码构建](#从源码构建)
- [已确认的硬件寄存器](#已确认的硬件寄存器)
- [安全禁用与已知限制](#安全禁用与已知限制)
- [文档](#文档)
- [贡献与许可证](#贡献与许可证)

---

## 为什么做这个

GPD 在 Windows 上提供 `GPDTool`（v1.70 / v1.72），通过 EC I/O + PawnIO/WinRing0 + SMU 实现 TDP、风扇、陀螺仪、背键、充电上限等控制，但 Linux 下没有对应实现。Linux 内核的 `gpd-fan` 驱动不带 `G1638-01` 的 DMI 条目，风扇由 EC 固件自行温控，用户拿不到转速读数也改不了策略。

本项目把 Windows 侧的功能逐项映射到 Linux 原生接口，并在调研阶段先做了一轮完整的实现分析（Inno Setup 打包、ImGui/DX11 UI、RTSS OSD、BMI260、虚拟手柄、EC 端口与 ECRAM 布局），再按「**先只读探测、后谨慎写入**」的顺序落地。

**适用机型**：目前仅 `product_name = G1638-01`（GPD WIN Max 3 / AMD Ryzen AI Max+ 395 "Strix Halo"）。其他机型需先跑 `preflight.sh` 与 `gpdtool-probe` 确认寄存器，否则配置会降级为「全部 `None`、禁止写 EC」的安全模式。

---

## 核心设计：三重交还机制

这是整个项目最重要的一条约束：**退出程序或卸载程序，不对现有操作系统及其他应用造成影响。**

| 层次 | 机制 | 覆盖场景 |
| --- | --- | --- |
| **进程内** | `panic` hook + `SafetyGuard` Drop + SIGTERM/SIGINT 处理 → `restore_once()`：先 `ChangeTracker::restore_all()` 逆序还原所有运行时写入，再 `restore_firmware_control()` 把风扇交还 EC | 崩溃、panic、信号、正常退出、UI 红色退出按钮、`gpdtool quit` |
| **进程外** | systemd `ExecStopPost` 直接把 `gpdfan`/`gpd_fan*` 的 `pwm*_enable` 写回 `2`（自动）并清理 `/run/gpdtool` 标记 | `SIGKILL`、OOM、服务被强制停止 —— 此时 Rust 侧代码根本没机会执行 |
| **安装层** | `install.sh` 把每一次文件更改的安装前 SHA256 / 权限 / 备份位置写进 `/var/lib/gpdtool/install-manifest.json`；`uninstall.sh` 只按清单精确回滚，只删 SHA256 一致的文件，恢复被覆盖的原文件，撤销组与组成员，恢复开机自启状态 | 卸载、回滚、`--rollback` |

补充的安全约定：

- 默认 `FanMode::Auto`，**不向 EC 写任何占空比**；切回自动/退出时向占空比寄存器写 `0` 交还 EC 自动温控。
- `ChangeTracker` 还原前会校验当前值是否被外部改动过，被改动则跳过还原，绝不覆盖别人的设置（例如 MangoHud 共享配置、被 `SIGSTOP` 冻结的进程会在退出时自动解冻）。
- 默认**不安装 udev 规则**：daemon 以 root 运行，无需改写 `/dev/uinput`、`/dev/uhid` 的全局属组，避免影响 ydotool / Steam Input / Handheld Daemon。
- 桌面用户通过 `gpdtool` 系统组获得 Unix socket（`0660 root:gpdtool`）访问权限，CLI/UI 不需要 root。
- 安装只写 `/usr/local/bin`、`/etc/systemd/system/gpdtool.service`、`/etc/gpdtool/`，不改其他服务或应用配置；`install.sh --dry-run` 可先列出全部更改，`--audit` 可校验漂移。
- `gpdtool-probe` 的全部模式（含 `--ec-diff`、`--ec-dump`）严格只读，用于在不写 EC 的前提下确认寄存器。

---

## 功能

| 分类 | 能力 | 后端 |
| --- | --- | --- |
| 功耗 | TDP/PL1 滑杆 15–110W、`PL2 = PL1 + 1W`、静音/均衡/狂暴档位、AC/电池联动、CPU Boost、CPU/GPU 频率上限 | `ryzenadj`、sysfs、SMU |
| 风扇 | 自动/静音/均衡/狂暴/自定义模式、温度→PWM 曲线（3s 延时防抖）、手动占空比 0–255、双风扇 RPM 回读 | EC `0x4E/0x4F`、hwmon（若存在） |
| 显示音频 | 亮度 0–100、音量 0–100、刷新率 165/144/120/60Hz | `amdgpu_bl1`、`wpctl`、`wlr-randr`/`kscreen-doctor` |
| 游戏 | 30/40/60/144 FPS 锁帧、MangoHud OSD、游戏冰箱（按 PID 冻结/解冻）、屏幕键盘、截图 | gamescope 标记、MangoHud、`wvkbd`、`grim` |
| 体感 | BMI260 IIO 100Hz → One Euro Filter → uinput/uhid 注入（鼠标 / 左摇杆 / 右摇杆 / PS4 原生）、灵敏度、激活键、三轴反转 | IIO + uinput/uhid |
| 系统 | 开机自启可设置、主题、语言、热键、`gpdtool changes` 运行时变更审计 | systemd、JSON-RPC |
| 图形界面 | GTK4 控制面板，2 秒刷新状态栏，含**红色「退出程序并交还控制权」按钮**与「仅隐藏面板」 | GTK4 + JSON-RPC |

CLI 完整命令表与 JSON-RPC 方法见 [`docs/使用帮助.md`](docs/使用帮助.md#7-功能介绍)。

---

## 架构

```
┌──────────────────┐  ┌──────────────────┐
│  gpdtool-ui      │  │  gpdtool (CLI)   │   普通桌面用户（gpdtool 组）
│  GTK4 控制面板    │  │  命令/JSON 输出   │
└────────┬─────────┘  └────────┬─────────┘
         │  Unix socket /run/gpdtool/daemon.sock (0660 root:gpdtool)
         │  按行 JSON-RPC 2.0
┌────────▼─────────────────────▼─────────┐
│  gpdtool-daemon (systemd, root)          │
│  ├ policy loop      TDP / 风扇曲线       │
│  ├ backends         EC / hwmon / sysfs   │
│  ├ input            BMI260 → uinput      │
│  ├ ChangeTracker    写前记录、退出还原    │
│  └ SafetyGuard      panic/SIGTERM fail-safe│
└────────┬────────────────────────────────┘
         │
   /dev/port (0x4E/0x4F) · /sys/class/… · ryzenadj · IIO
```

Rust workspace 含 5 个 crate：`core`（配置/EC/IPC/策略/陀螺仪）、`daemon`、`cli`、`ui`、`probe`（只读探测）。

---

## 快速开始

### 方式 A：Debian 包（推荐给终端用户）

```bash
sudo apt install ./gpdtool_0.1.0_amd64.deb
sudo systemctl daemon-reload
sudo systemctl enable --now gpdtool        # 开机自启（可随时 gpdtool autostart off 取消）
gpdtool-ui                                 # 图形界面
gpdtool status                             # 实时状态
gpdtool quit                               # 安全退出并交还控制权
sudo apt remove gpdtool                    # 卸载（保留配置）；purge 才删除配置
```

包的 maintainer scripts 会创建 `gpdtool` 系统组、把 `SUDO_USER` 加入该组、执行 `daemon-reload`，**不自动启用/启动服务**，把开机自启的决定权留给用户。

### 方式 B：从源码安装（可审计、可回滚）

```bash
./preflight.sh                       # 只读预检，确认真机条件
cargo build --offline --release --workspace
sudo ./install.sh --dry-run          # 先列出全部将更改的路径，不写入
sudo ./install.sh
sudo ./install.sh --audit            # 校验完整性 / 漂移
sudo systemctl enable --now gpdtool
sudo ./uninstall.sh                  # 按清单精确回滚
```

> **注意**：deb 包与 `install.sh` 是两套互斥的安装方式，不要在同一台机器上混用。deb 按 Debian 规范装到 `/usr/bin` 与 `/usr/lib/systemd/system`，源码安装装到 `/usr/local/bin` 与 `/etc/systemd/system`。

### 只读探测（可选，用于核对寄存器）

```bash
sudo gpdtool-probe > probe-report.json
sudo gpdtool-probe --ec-diff 5 | tee ec-diff-load.json
sudo gpdtool-probe --ec-dump ec-snapshot-load.bin
```

---

## 从源码构建

```bash
cargo build --release --workspace          # 需要 libgtk-4-dev（仅 UI crate）
cargo test --workspace                    # 当前 16/16 通过
```

完整离线构建说明、依赖固化（`cargo vendor`）、GTK4 开发库准备、deb 打包复现步骤见 [`docs/BUILD.md`](docs/BUILD.md)。

---

## 已确认的硬件寄存器

来源：LKML `[PATCH v2 2/2] hwmon: (gpd-fan) Register both fans on the GPD Win 5`（社区确认 win5 布局适用于 Win Max 3）+ 本机 `--ec-diff` / `--ec-dump` 空闲/高负载交叉验证。

| 通道 | RPM 读取（16 位大端） | 占空比写入 | `pwm_max` |
| --- | --- | --- | --- |
| fan1 内置 | `0x0478`–`0x0479` | `0x047A` | 244 |
| fan2 内置 | `0x0476`–`0x0477` | `0x047B` | 244 |
| 外置风扇模块 | 未确认（`None`） | 未确认（`None`） | — |

- 占空比寄存器写 `0` = 交还 EC 固件自动控制
- EC I/O 端口：addr `0x4E` / data `0x4F`
- TDP 范围：15W – 110W(AC) / 45W(电池)，Tctl 上限 95°C
- `0x034E` / `0x0399` / `0x034F` 等高幅动态地址是 EC 内部计数器，**不是**转速寄存器

> ⚠️ 配置编辑有个已踩过的坑：TOML 顶层字段（`tdp_min_mw` 等）必须写在所有 `[表]` / `[[数组表]]` 之前，否则会被归进最后一个表导致解析失败。daemon 遇到坏配置会降级为内置安全配置而非崩溃。

---

## 安全禁用与已知限制

以下功能在 `G1638-01` 上**寄存器未经实机确认，配置保持 `None`，程序拒绝写 EC**（刻意的安全设计，不是 bug）：

- 外置风扇模块
- 充电上限的 EC 寄存器（无 `charge_control_end_threshold` sysfs 时明确报错）
- L4/R4 背键寄存器

其他限制：SMU TDP 无精确回读（靠实测功率偏离 3W 重下发）；本机 `gpd-fan` 内核模块不带该 DMI 条目，**不要**用 `modprobe gpd_fan ...` 强开错板型；锁帧只写 `/run/gpdtool/fps-limit` 标记；刷新率/屏幕键盘/截图依赖外部程序，缺失时明确报错而不影响其余功能。

---

## 文档

| 文档 | 内容 |
| --- | --- |
| [`docs/使用帮助.md`](docs/使用帮助.md) | 完整使用帮助：部署、安装/卸载、启用/关闭、功能介绍、FAQ（9 章） |
| [`docs/BUILD.md`](docs/BUILD.md) | 构建、离线依赖、GTK4 开发库、测试与 deb 打包 |
| [`docs/HARDWARE.md`](docs/HARDWARE.md) | EC/ECRAM 调研结论与寄存器确认过程 |
| [`packaging/README.md`](packaging/README.md) | Debian 包的文件布局与 maintainer scripts 说明 |
| [`CHANGELOG.md`](CHANGELOG.md) | 版本记录 |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | 贡献指南（尤其是新增硬件寄存器的流程） |

---

## 贡献与许可证

欢迎贡献，但请先读 [`CONTRIBUTING.md`](CONTRIBUTING.md)：**任何新增 EC 写寄存器都必须先有实机只读探测证据**，这是不可协商的安全底线。

本项目以 [MIT](LICENSE) 许可证发布。依赖与调研参考致谢见 [`docs/HARDWARE.md`](docs/HARDWARE.md) 与 `Cargo.lock` 中各 crate 的许可证文件。

> 本项目与 GPD 官方无关联，为独立实现的社区项目。使用 EC 写操作存在硬件风险，请自行评估。
