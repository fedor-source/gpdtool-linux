# 硬件调研与寄存器确认记录

本文记录 `G1638-01`（GPD WIN Max 3 / AMD Ryzen AI Max+ 395 "Strix Halo"）上 EC 与各类 Linux 硬件接口的确认过程。结论直接决定 `config/hardware-g1638-01.toml`。

## 1. 调研起点：Windows 版 GPDTool

`GPDTool v1.70 / v1.72` 通过 Inno Setup 6.5+ 分发，UI 为 ImGui + DX11，硬件访问依赖 PawnIO / WinRing0（`0x4E/0x4F` EC I/O 端口 + ECRAM）、SMU 与 BMI260，OSD 走 RTSS。功能面包括 TDP/PL1-PL2（`PL2 = PL1 + 1W`）、AC/DC 联动档位、风扇与外置风扇、充电上限、游戏冰箱、虚拟手柄/陀螺仪、L4/R4 背键、主题与热键。

Windows 可执行文件本身不直接给出 Linux 可用的转速寄存器地址；`innoextract 1.9` / 7z 无法解开该 Inno Setup 6.5+ 安装包。真正有价值的两条线索是：

- EC I/O 端口 `0x4E`（addr）/ `0x4F`（data）与 ECRAM 布局
- LKML `gpd-fan` 驱动的板型参数（报告里 `gpd_fan_board=win5` 一线索）

## 2. Linux 侧只读探测方法

`gpdtool-probe` 的**全部模式严格只读，绝不向 EC 写入**：

```bash
sudo gpdtool-probe > probe-report.json                 # 硬件报告 + EC 单次扫描 + 已知布局地址读数
sudo gpdtool-probe --ec-diff 5 | tee ec-diff-idle.json  # 多轮 ECRAM 差分，找随风扇波动的地址
sudo gpdtool-probe --ec-dump ec-snapshot-idle.bin       # 导出 0x0000..=0x1FFF 完整 ECRAM 快照
```

典型流程：空闲时采基线 → 跑高负载让风扇变化 → 再采一次 → 对比 `known_registers_trace` 与 `dynamic_registers`。

**关键判据**：`0x034E` / `0x0399` / `0x034F` 等高幅动态地址是 EC 内部计数器，不是转速寄存器，不能据此填 `rpm_read`。

## 3. 双风扇寄存器确认

来源：LKML 2026-09 `[PATCH v2 2/2] hwmon: (gpd-fan) Register both fans on the GPD Win 5`，社区明确 win5 布局可用于 Win Max 3（该驱动尚无 `G1638-01` DMI 条目）。本机 `--ec-diff` / `--ec-dump` 空闲/高负载快照交叉验证：`0x047A`、`0x047B` 为 `0`（EC 自动模式），`0x0478`、`0x0476` 稳定在 2600–2700 RPM 区间。

| 通道 | RPM 读取（16 位大端） | 占空比写入 | `pwm_max` |
| --- | --- | --- | --- |
| fan1 内置 | `0x0478`–`0x0479` | `0x047A` | 244 |
| fan2 内置 | `0x0476`–`0x0477` | `0x047B` | 244 |
| 外置风扇模块 | 未确认（`None`） | 未确认（`None`） | — |

- 占空比寄存器写 `0` = 把该风扇交还 EC 固件自动控制
- RPM 为 16 位大端
- 默认 `FanMode::Auto` 不写 EC；切回自动/崩溃退出时写 `0` 交还

内核无 `fan*_input` / `pwm*` hwmon 节点时，`backends.rs` 只在配置显式给出 `rpm_read` 时才走 EC 只读回读；`set_fan_auto` 在无 `gpd-fan` hwmon 时对 `manual_control_enable` 写 `0` 交还固件。

**注意**：Linux 下高负载风扇狂转是 EC 固件的温控行为，不代表内核提供了可读的转速接口。不要用 `modprobe gpd_fan gpd_fan_board=win5` 之类方式强开错板型模块。

## 4. 其他已确认接口

| 接口 | 用途 |
| --- | --- |
| `/dev/port` + `0x4E/0x4F` | EC 读写（需 root 与 `CONFIG_DEVPORT=y`） |
| BMI260 IIO (`iio:device*`, `name=bmi260`) | 陀螺仪 100Hz 采样 |
| `amdgpu_bl1` | 背光亮度 |
| `k10temp` / `amdgpu` hwmon | CPU/GPU 温度、`apu_power_mw` |
| `ryzenadj` | TDP / PL1 / PL2 / Tctl 下发 |
| `charge_control_end_threshold` sysfs | 充电上限（该机无此节点，故安全禁用） |

TDP 范围：最小 15W，AC 最大 110W，电池最大 45W，Tctl 上限 95°C。SMU TDP 无精确回读，靠 `apu_power_mw` 实测功率偏离设定值 3W 时重新下发。

## 5. 刻意保持 `None` 的项

以下寄存器未经实机确认，配置保持 `None`，程序**拒绝写 EC**（安全设计，不是 bug）：

- 外置风扇模块（fan3 的 `pwm_write` / `rpm_read`）
- 充电上限的 EC 寄存器（`set_charge_limit` 会明确报「EC 充电上限寄存器尚未探测，拒绝写入」）
- L4/R4 背键寄存器（`[back_keys]` 为空）

若配置损坏或字段缺失，daemon 打印警告并**降级为内置安全配置**（所有 EC 寄存器为 `None`、写入被禁用），而不是崩溃退出；此时 `fan_rpm_source` 显示 `firmware`。

## 6. 配置项踩坑

TOML 顶层字段（`tdp_min_mw`、`tdp_max_mw_ac`、`tdp_max_mw_battery`、`tctl_max_c`）必须写在**所有 `[表]` / `[[数组表]]` 之前**，否则会被归进最后一个表，导致 `missing field tdp_min_mw`。`crates/core/src/hardware.rs` 有回归测试。

## 7. 致谢与参考

- Linux 内核 `gpd-fan` hwmon 驱动及 LKML 双风扇 patch
- `ryzenadj`、`MangoHud`、`gamescope`、GTK4 / gtk-rs、`tokio` 等上游项目
- GPD WIN Max 3 社区在 Windows GPDTool 行为上的公开讨论与逆向记录

各 Rust 依赖的许可证见 `Cargo.lock` 对应 crate 的 `LICENSE-*` 文件（离线 `vendor/` 中亦包含）。
