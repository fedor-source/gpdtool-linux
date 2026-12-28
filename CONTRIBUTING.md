# 贡献指南

感谢你愿意改进 GPDTool for Linux。这是一个直接操作 EC 与系统设置的程序，**安全约束优先于功能数量**，请先读完全文。

## 不可协商的安全底线

1. **任何新增 EC 写寄存器，必须先有实机只读探测证据**（`gpdtool-probe --ec-diff` / `--ec-dump` 的空闲/高负载对比，或上游内核 patch / 数据手册）。未经确认的地址在 `hardware.toml` 中必须保持 `None`，程序应明确报错而不是猜测。
2. **默认不写 EC**：`FanMode::Auto` 不写占空比；切回自动、退出、崩溃、卸载都必须把风扇/功耗控制权交还固件。
3. **每一次对系统或其他应用的写入都要进 `ChangeTracker`**，退出时逆序还原；还原前校验当前值是否被外部改动，被改动则跳过，绝不覆盖别人的设置（共享文件如 MangoHud 配置尤其重要）。
4. **不改全局权限**：默认不安装 udev 规则，不改写 `/dev/uinput`、`/dev/uhid` 的属组/模式，避免影响 ydotool / Steam Input / Handheld Daemon 等。
5. **安装层只按清单精确回滚**：`install.sh` 记录安装前 SHA256/权限/备份；`uninstall.sh` 只删 SHA256 一致的文件，用户配置默认保留，仅 `--purge` 删除。deb 的 maintainer scripts 同理，只撤销自己创建的组与组成员记录。

## 开发流程

```bash
cargo build --release --workspace
cargo test  --workspace              # 改核心逻辑请补单测
./preflight.sh                       # 真机只读预检
./install.sh --dry-run               # 确认安装更改面
sudo ./install.sh --audit            # 校验漂移
```

详见 [`docs/BUILD.md`](docs/BUILD.md)。提交前请确认：

- `cargo test --workspace` 全绿，release 构建无警告
- 新增 IPC 方法已加入 `crates/core/src/ipc.rs` 的 `METHODS` 并在帮助文档中登记
- 新增配置项不会破坏 `hardware.toml` 的 TOML 顶层字段顺序（有回归测试）
- 新功能有对应的「退出时如何还原」说明
- 不引入对现有系统/其他应用的全局副作用

## 代码结构

| 路径 | 职责 |
| --- | --- |
| `crates/core/` | `hardware`（配置与降级）、`ec`（I/O 端口）、`ipc`（socket/JSON-RPC/连接重试）、`policy`（TDP/风扇曲线）、`profile`、`gyro` |
| `crates/daemon/` | `main`（dispatch/状态）、`backends`（EC/hwmon/sysfs/外部程序）、`input`（uinput/uhid）、`tracker`（变更追踪）、`safety`（panic hook/SIGTERM/`SafetyGuard`） |
| `crates/cli/` | 命令行客户端 |
| `crates/ui/` | GTK4 控制面板（含红色退出按钮） |
| `crates/probe/` | 严格只读的硬件/EC 探测 |
| `install.sh` / `uninstall.sh` | 可审计、可回滚的安装层 |
| `packaging/` | deb 打包元数据与构建脚本 |

## 提交与 Issue

- 提交信息简要说明「改了什么、为什么」，涉及硬件寄存器时附上探测证据或上游链接
- Bug 报告请附 `gpdtool status`、`sudo ./install.sh --audit`、`journalctl -u gpdtool` 相关片段与机型/内核版本
- 新机型支持请附 `gpdtool-probe` 报告与 `preflight.sh` 输出；我们会先按「全部 `None`」的安全配置接入，再逐项确认寄存器

## 许可证

贡献即表示同意以 [MIT](LICENSE) 许可证发布。
