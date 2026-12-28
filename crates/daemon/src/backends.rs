//! Linux 硬件后端：sysfs / 外部工具封装。
//!
//! 所有硬件写操作集中在此模块，UI 层不直接触碰硬件。

use anyhow::{bail, Context, Result};
use crate::tracker;
use gpdtool_core::ec::{DevPortEc, EcAccess};
use gpdtool_core::ipc::runtime_dir;
use gpdtool_core::hardware::{FanChannel, HardwareConfig};
use gpdtool_core::profile::{PowerSource, TdpProfile};
use std::fs;
use std::process::Command;

pub fn run(cmd: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(cmd).args(args).output()
        .with_context(|| format!("无法执行 {cmd}"))?;
    if !out.status.success() {
        bail!("{cmd} 失败: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn read_one(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn power_source() -> PowerSource {
    match read_one("/sys/class/power_supply/ACAD/online").as_deref() {
        Some("1") => PowerSource::Ac,
        _ => PowerSource::Battery,
    }
}

/// CPU 温度 (m°C -> °C)，来自 k10temp Tctl
pub fn cpu_temp_c() -> Option<u32> {
    for n in 0..32 {
        let base = format!("/sys/class/hwmon/hwmon{n}");
        if read_one(&format!("{base}/name")).as_deref() == Some("k10temp") {
            return read_one(&format!("{base}/temp1_input")).and_then(|s| s.parse().ok()).map(|v: u32| v / 1000);
        }
    }
    None
}

/// APU 功耗 (µW -> mW)，来自 amdgpu power1_average
pub fn apu_power_mw() -> Option<u32> {
    for n in 0..32 {
        let base = format!("/sys/class/hwmon/hwmon{n}");
        if read_one(&format!("{base}/name")).as_deref() == Some("amdgpu") {
            return read_one(&format!("{base}/power1_average"))
                .and_then(|s| s.parse().ok())
                .map(|v: u32| v / 1000);
        }
    }
    None
}

/// TDP：调用 ryzenadj 设置 STAPM / PPT FAST / PPT SLOW / Tctl（mW）
pub fn apply_tdp(tdp: &TdpProfile) -> Result<()> {
    let args = [
        format!("--stapm-limit={}", tdp.stapm_mw),
        format!("--fast-limit={}", tdp.fast_mw),
        format!("--slow-limit={}", tdp.slow_mw),
        format!("--tctl-temp={}", tdp.tctl_temp_c),
    ];
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run("ryzenadj", &refs)?;
    if let Some(mhz) = tdp.cpu_freq_max_mhz {
        // Linux 下通过 amd_pstate 或写入 /sys/devices/system/cpu/cpu*/cpufreq/scaling_max_freq
        set_cpu_freq_max(mhz)?;
    }
    Ok(())
}

pub fn set_cpu_freq_max(mhz: u32) -> Result<()> {
    let khz = mhz * 1000;
    let mut last_err = None;
    for entry in fs::read_dir("/sys/devices/system/cpu").into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("cpu") && name[3..].chars().all(|c| c.is_ascii_digit()) {
            let p = entry.path().join("cpufreq/scaling_max_freq");
            if p.exists() {
                // 经 tracker 记录原值，退出时逐个还原（读不到原值则拒绝写入）
                if let Err(e) = tracker::tracked_sysfs_write(&p.to_string_lossy(), &khz.to_string()) {
                    last_err = Some(e);
                }
            }
        }
    }
    if let Some(e) = last_err { return Err(e.into()); }
    Ok(())
}

/// 风扇：优先使用主线 gpd-fan hwmon；若寄存器已探测则走 EC 直写
pub fn set_fan_duty(cfg: &HardwareConfig, channel: usize, duty: u8) -> Result<()> {
    let fan: &FanChannel = cfg.fans.get(channel).context("风扇通道不存在")?;
    // 优先 hwmon（自动处理 EC 互斥与安全缩放）
    if let Some(hwmon) = gpd_fan_hwmon_path() {
        fs::write(format!("{hwmon}/pwm1_enable"), "1")?;
        fs::write(format!("{hwmon}/pwm1"), duty.to_string())?;
        return Ok(());
    }
    let pwm_reg = fan.pwm_write.context("EC PWM 寄存器尚未探测，拒绝写入")?;
    let ec = DevPortEc::open()?;
    ec.write_pwm(&cfg.ec_ports, pwm_reg, fan.pwm_max, duty)
}

pub fn set_fan_auto(cfg: &HardwareConfig) -> Result<()> {
    let mut touched = false;
    for hwmon in gpd_fan_hwmon_paths() {
        // pwm1_enable / pwm2_enable 写 2 = EC 固件自动控制
        for pwm in ["pwm1_enable", "pwm2_enable"] {
            let p = format!("{hwmon}/{pwm}");
            if path_exists(&p) {
                let _ = fs::write(&p, "2");
                touched = true;
            }
        }
    }
    if !touched {
        // 无 gpd-fan hwmon 时走 EC 直写路径：win5 / duo 布局中
        // duty 寄存器写 0 即把该风扇交还 EC 固件自动控制。
        // 仅对配置中已确认的 manual_control_enable 地址写入。
        let mut ec: Option<DevPortEc> = None;
        for fan in &cfg.fans {
            let Some(reg) = fan.manual_control_enable else { continue };
            if ec.is_none() { ec = DevPortEc::open().ok(); }
            if let Some(ref dev) = ec {
                let _ = dev.write_ram(&cfg.ec_ports, reg, 0);
            }
        }
    }
    Ok(())
}

/// 风扇转速：优先主线 gpd-fan hwmon；寄存器已实机确认后走 EC 只读。
///
/// 安全边界：只对配置中显式声明 `rpm_read` 的地址执行读取；
/// `rpm_prewrite` 也仅来自配置（某些机型读 RPM 前必须预置控制寄存器），
/// 绝不猜测或写入未知 EC 地址。
pub fn fan_rpm(cfg: &HardwareConfig) -> Option<u32> {
    if let Some(hwmon) = gpd_fan_hwmon_path() {
        if let Some(v) = read_one(&format!("{hwmon}/fan1_input")).and_then(|s| s.parse::<u32>().ok()) {
            return Some(v);
        }
    }
    // 未实机确认任何 rpm_read 时，连 /dev/port 都不打开（零 EC 访问）
    if !cfg.fans.iter().any(|f| f.rpm_read.is_some()) { return None; }
    let ec = DevPortEc::open().ok()?;
    read_ec_rpm(&ec, cfg)
}

/// 转速读数来源，供 UI 区分「接口未接通」与「读数为 0」。
pub fn fan_rpm_source(cfg: &HardwareConfig) -> &'static str {
    if gpd_fan_hwmon_path().is_some() { return "hwmon"; }
    if cfg.fans.iter().any(|f| f.rpm_read.is_some()) { return "ec"; }
    "firmware"
}

/// 可测试的 EC 转速读取实现（抽离以便用 MockEc 验证）。
fn read_ec_rpm(ec: &impl EcAccess, cfg: &HardwareConfig) -> Option<u32> {
    for fan in &cfg.fans {
        let Some(reg) = fan.rpm_read else { continue };
        let ready = fan.rpm_prewrite.iter()
            .all(|(off, val)| ec.write_ram(&cfg.ec_ports, *off, *val).is_ok());
        if !ready { continue; }
        if let Ok(rpm) = ec.read_rpm(&cfg.ec_ports, reg) {
            // 过滤掉静态数据/无效读数，避免把 ECRAM 里的普通数值误报成转速
            if (200..=12_000).contains(&rpm) { return Some(rpm as u32); }
        }
    }
    None
}

fn is_gpd_fan(name: &str) -> bool {
    matches!(name, "gpdfan" | "gpd_fan") || name.starts_with("gpd_fan")
}

fn gpd_fan_hwmon_path() -> Option<String> {
    gpd_fan_hwmon_paths().into_iter().next()
}

/// 返回所有 gpd-fan hwmon 路径（兼容 `gpdfan` 与 `gpd_fan` 命名）
fn gpd_fan_hwmon_paths() -> Vec<String> {
    let mut out = Vec::new();
    for n in 0..32 {
        let base = format!("/sys/class/hwmon/hwmon{n}");
        if let Some(name) = read_one(&format!("{base}/name")) {
            if is_gpd_fan(&name) {
                out.push(base);
            }
        }
    }
    out
}

/// 崩溃 / 退出时的固件控制权交还（幂等，见 safety 模块）。
/// 顺序：风扇 → EC 手动位 → TDP 安全档 → 运行时标记。
pub fn restore_firmware_control(cfg: &HardwareConfig) {
    // 1) 风扇：hwmon 恢复自动，或把已确认的 EC 手动使能寄存器写 0，
    //    绝不触碰未确认地址（见 set_fan_auto）。
    let _ = set_fan_auto(cfg);

    // 2) TDP 恢复到安全默认档，避免进程崩溃后 SMU 停留在异常高功耗
    let safe_tdp_mw = cfg.tdp_max_mw_battery.min(45_000);
    let args = [
        format!("--stapm-limit={safe_tdp_mw}"),
        format!("--fast-limit={}", safe_tdp_mw + 1000),
        format!("--slow-limit={safe_tdp_mw}"),
        format!("--tctl-temp={}", cfg.tctl_max_c),
    ];
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let _ = run("ryzenadj", &refs);

    // 4) 清理运行时标记，避免下次启动残留虚拟手柄/锁帧状态
    for f in ["daemon.sock", "controller-emulated", "gyro-trigger", "fps-limit"] {
        let _ = fs::remove_file(runtime_dir().join(f));
    }
}

/// 亮度 0..=100 -> /sys/class/backlight/amdgpu_bl1
pub fn set_brightness(percent: u8) -> Result<()> {
    let base = "/sys/class/backlight/amdgpu_bl1";
    let max: u32 = read_one(&format!("{base}/max_brightness")).context("无背光节点")?.parse()?;
    let val = (percent as u32 * max / 100).to_string();
    tracker::tracked_sysfs_write(&format!("{base}/brightness"), &val)?;
    Ok(())
}

pub fn get_brightness() -> Option<u8> {
    let base = "/sys/class/backlight/amdgpu_bl1";
    let max: u32 = read_one(&format!("{base}/max_brightness"))?.parse().ok()?;
    let cur: u32 = read_one(&format!("{base}/brightness"))?.parse().ok()?;
    Some((cur * 100 / max) as u8)
}

/// 音量：PipeWire / WirePlumber。写入前追踪原音量，退出时精确还原。
pub fn set_volume(percent: u8) -> Result<()> {
    match get_volume() {
        Some(original) => tracker::record_volume(original, percent),
        None => tracker::note("音量：无法读取修改前原值，退出时不自动还原（避免覆盖其他应用设置）"),
    }
    run("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", &format!("{percent}%")])?;
    Ok(())
}

pub fn get_volume() -> Option<u8> {
    let out = run("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]).ok()?;
    let pct = out.split_whitespace().find(|s| s.ends_with('%'))?.trim_end_matches('%');
    pct.parse().ok()
}

/// 刷新率：优先 DRM 模式设置，桌面环境可用 wlr-randr / kscreen-doctor。
/// 修改前尝试读取当前模式；读不到则只记录审计说明，不在退出时猜测还原。
pub fn set_refresh_rate(hz: u32) -> Result<()> {
    if path_exists("/usr/bin/wlr-randr") {
        let out = run("wlr-randr", &[])?;
        if let Some(line) = out.lines().find(|l| l.contains("eDP") || l.contains("DP-")) {
            let connector = line.split_whitespace().next().unwrap_or("").to_string();
            let mode = out.lines()
                .find(|l| l.contains(&format!("{hz}Hz")) || l.contains(&format!("{hz}.0Hz")))
                .and_then(|l| l.trim().split_whitespace().next())
                .unwrap_or("").to_string();
            if !connector.is_empty() && !mode.is_empty() {
                // 当前启用的模式在 wlr-randr 输出中以 '*' 标注
                let current = out.lines()
                    .find(|l| l.contains('*'))
                    .and_then(|l| l.trim().trim_start_matches('*').trim().split_whitespace().next())
                    .map(str::to_string);
                match current {
                    Some(original_mode) => tracker::record_once(
                        &format!("refresh:{connector}"),
                        tracker::RestoreAction::RefreshRate { connector: connector.clone(), original_mode },
                    ),
                    None => tracker::note(format!("刷新率：无法读取 {connector} 原模式，退出时不自动还原")),
                }
                run("wlr-randr", &["--output", &connector, "--mode", &mode])?;
                return Ok(());
            }
        }
    }
    bail!("未找到可用的刷新率设置方式（wlr-randr / kscreen-doctor）")
}

fn path_exists(p: &str) -> bool { std::path::Path::new(p).exists() }

/// 充电上限：优先内核 power_supply sysfs，否则走 EC（需探测寄存器）
pub fn set_charge_limit(cfg: &HardwareConfig, percent: u8) -> Result<()> {
    let pct = percent.clamp(cfg.charge_limit.min_percent, cfg.charge_limit.max_percent);
    for entry in fs::read_dir("/sys/class/power_supply").into_iter().flatten().flatten() {
        let p = entry.path().join("charge_control_end_threshold");
        if p.exists() {
            tracker::tracked_sysfs_write(&p.to_string_lossy(), &pct.to_string())?;
            return Ok(());
        }
    }
    let reg = cfg.charge_limit.register.context("EC 充电上限寄存器尚未探测，拒绝写入")?;
    let ec = DevPortEc::open()?;
    ec.write_ram(&cfg.ec_ports, reg, pct)
}

/// 锁帧：通过 gamescope 的 `--fps-limit` 或进程级配置实现。
/// 守护进程记录设定值并写入 `/run/gpdtool/fps-limit`，由会话启动器/Decky 在启动游戏时读取。
pub fn set_fps_limit(fps: Option<u32>) -> Result<()> {
    let dir = runtime_dir();
    fs::create_dir_all(&dir)?;
    match fps {
        Some(f) => fs::write(dir.join("fps-limit"), f.to_string())?,
        None => { let _ = fs::remove_file(dir.join("fps-limit")); }
    }
    Ok(())
}

/// OSD：MangoHud 配置文件（横/竖屏布局与显示项）。
///
/// 这是**用户/其他应用共用的配置文件**，因此：
/// - 开启时先备份原内容（或记录「原本不存在」），再覆盖；
/// - 关闭时立即还原到原值，绝不写入 "# disabled" 之类的占位内容；
/// - 进程退出时由 tracker 再次兜底还原（幂等）；
/// - 恢复前校验内容未被外部改动，避免覆盖其他应用的配置。
pub fn set_osd(enabled: bool, horizontal: bool) -> Result<()> {
    let path = dirs_home().join("config/MangoHud/MangoHud.conf");
    if !enabled {
        // 只撤销本程序做过的更改；从未改过则完全不碰该文件
        tracker::restore_file(&path);
        return Ok(());
    }
    if let Some(p) = path.parent() { fs::create_dir_all(p)?; }
    let layout = if horizontal { "horizontal\n" } else { "" };
    let content = format!("{layout}fps\ncpu_temp\ncpu_load\ncpu_mhz\ngpu_temp\ngpu_load\ngpu_mhz\nvram\nram\ngpu_power\n");
    tracker::tracked_file_write(&path, &content)?;
    Ok(())
}

/// 目标用户 home：守护进程以 root 运行，需通过 GPDTOOL_USER_HOME 指向实际桌面用户。
fn dirs_home() -> std::path::PathBuf {
    std::path::PathBuf::from(
        std::env::var("GPDTOOL_USER_HOME").unwrap_or_else(|_| {
            std::env::var("HOME").unwrap_or_else(|_| "/root".into())
        }),
    )
}

/// 游戏冰箱：冻结/解冻进程（SIGSTOP / SIGCONT）。
/// 冻结登记在 tracker 中，daemon 无论正常/异常退出都会自动解冻，
/// 绝不留下被 SIGSTOP 挂起的其他应用进程。
pub fn freeze_process(pid: u32, freeze: bool) -> Result<()> {
    let sig = if freeze { "STOP" } else { "CONT" };
    run("kill", &["-s", sig, &pid.to_string()])?;
    let key = format!("freeze:{pid}");
    if freeze {
        tracker::record_once(&key, tracker::RestoreAction::Unfreeze { pid });
    } else {
        tracker::forget(&key);
    }
    Ok(())
}

/// 屏幕键盘
pub fn launch_osk() -> Result<()> {
    if path_exists("/usr/bin/wvkbd") { run("wvkbd", &["-l", "mobile"])?; }
    else if path_exists("/usr/bin/onboard") { run("onboard", &[])?; }
    else { bail!("未安装 wvkbd / onboard"); }
    Ok(())
}

/// 截图
pub fn screenshot() -> Result<()> {
    if path_exists("/usr/bin/grim") { run("grim", &[])?; }
    else if path_exists("/usr/bin/scrot") { run("scrot", &[])?; }
    else { bail!("未安装 grim / scrot"); }
    Ok(())
}

/// 开机自启状态：检查 systemd `gpdtool.service` 的 enable 软链接
pub fn autostart_enabled() -> bool {
    for p in [
        "/etc/systemd/system/multi-user.target.wants/gpdtool.service",
        "/etc/systemd/system/default.target.wants/gpdtool.service",
    ] {
        if path_exists(p) { return true; }
    }
    run("systemctl", &["is-enabled", "gpdtool.service"])
        .map(|s| s == "enabled" || s == "static")
        .unwrap_or(false)
}

/// 设置开机自启（enable / disable gpdtool.service）
pub fn set_autostart(enable: bool) -> Result<()> {
    let action = if enable { "enable" } else { "disable" };
    run("systemctl", &[action, "gpdtool.service"])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpdtool_core::ec::MockEc;
    use gpdtool_core::hardware::EcPorts;

    fn cfg_with(reg: Option<u16>) -> HardwareConfig {
        let mut c = HardwareConfig::win_max_3();
        c.fans[0].rpm_read = reg;
        c
    }

    /// 未确认寄存器时，即使 EC 里有貌似转速的数据也绝不读取。
    #[test]
    fn ec_rpm_stays_disabled_without_confirmed_register() {
        let ec = MockEc::new();
        let p = EcPorts::default();
        ec.write_ram(&p, 0x0478, 9).unwrap();
        ec.write_ram(&p, 0x0479, 232).unwrap();
        assert_eq!(read_ec_rpm(&ec, &cfg_with(None)), None);
    }

    /// 配置确认后按 16 位大端读取，并过滤掉不合理的静态值。
    #[test]
    fn ec_rpm_reads_big_endian_when_configured() {
        let ec = MockEc::new();
        let p = EcPorts::default();
        ec.write_ram(&p, 0x0478, 9).unwrap();
        ec.write_ram(&p, 0x0479, 232).unwrap();
        assert_eq!(read_ec_rpm(&ec, &cfg_with(Some(0x0478))), Some(2536));
        ec.write_ram(&p, 0x0478, 0).unwrap();
        ec.write_ram(&p, 0x0479, 0).unwrap();
        assert_eq!(read_ec_rpm(&ec, &cfg_with(Some(0x0478))), None);
    }

    /// rpm_prewrite 只在配置显式声明时执行（如 wm2 需 0x1841=0xB8）。
    #[test]
    fn ec_rpm_prewrite_only_declared_registers() {
        let ec = MockEc::new();
        let p = EcPorts::default();
        ec.write_ram(&p, 0x0218, 0x12).unwrap();
        ec.write_ram(&p, 0x0219, 0x34).unwrap();
        let mut c = cfg_with(Some(0x0218));
        c.fans[0].rpm_prewrite = vec![(0x1841, 0xB8)];
        assert_eq!(read_ec_rpm(&ec, &c), Some(0x1234));
        assert_eq!(ec.read_ram(&p, 0x1841).unwrap(), 0xB8);
        // 未声明的地址保持原值
        assert_eq!(ec.read_ram(&p, 0x1842).unwrap(), 0);
    }
}
