# 更新日志

本项目遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/) 风格，版本号与 `Cargo.toml` 的 `workspace.package.version` 一致。

## [0.1.0] — 2026-12-28

首个公开版本，在 GPD WIN Max 3（`G1638-01`）真机完成部署与验证。

### 新增

- Rust workspace（5 个 crate）：`core` / `daemon` / `cli` / `ui` / `probe`
- root systemd daemon + Unix socket 上的按行 JSON-RPC 2.0（29 个方法）
- GTK4 控制面板，含开机自启开关与红色「退出程序并交还控制权」按钮
- TDP/PL1-PL2（`PL2 = PL1+1W`）、AC/DC 联动档位、CPU Boost、频率上限
- 双风扇曲线与手动占空比、EC 只读 RPM 回读（fan1 `0x0478`、fan2 `0x0476`）
- 亮度、音量、刷新率、帧率限制、MangoHud OSD、游戏冰箱、屏幕键盘、截图
- BMI260 陀螺仪 → One Euro Filter → uinput/uhid 虚拟手柄/鼠标注入
- 开机自启可设置、主题/语言、`gpdtool changes` 运行时变更审计
- 三重交还机制：进程内 `SafetyGuard`/`ChangeTracker`、systemd `ExecStopPost`、安装层清单回滚
- `install.sh --dry-run` / `--audit` / `--rollback`、`uninstall.sh --purge`
- `gpdtool-probe` 严格只读探测（`--ec-diff`、`--ec-dump`、`known_registers`）
- 可复现的 Debian 打包（`packaging/build-deb.sh`）

### 安全设计

- 未实机确认的 EC 寄存器一律保持 `None` 并拒绝写入（外置风扇、充电上限、L4/R4 背键）
- 配置损坏时降级为内置安全配置而非崩溃
- 默认不安装 udev 规则，不改变 `/dev` 节点全局权限

### 已知限制

- SMU TDP 无精确回读；锁帧只写 `/run/gpdtool/fps-limit` 标记
- 仅适配 `G1638-01`；其他机型需先探测寄存器
- 二进制依赖 `libc6 >= 2.39`（Ubuntu 24.04+ / Debian 13+），更老系统请从源码构建
