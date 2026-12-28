//! GPD WIN Max 3 实机探测工具（只读，绝不写 EC）。
//!
//! 运行：sudo ./gpdtool-probe > probe-report.json
//! 输出硬件能力、传感器、IIO、背光、电源、输入设备、SMU 状态，以及 EC 候选寄存器只读扫描。
//! 将报告中的 ec_candidates 交回开发侧，即可填全 hardware-g1638-01.toml。

use anyhow::Result;
use gpdtool_core::ec::{DevPortEc, EcAccess};
use gpdtool_core::hardware::EcPorts;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

/// 主线 gpd-fan.c / 社区数据表中已知机型的 EC 布局地址。
/// 用途：判断 G1638-01 是否沿用了相同布局（只读比对，不写入）。
const KNOWN_REGISTERS: &[(u16, &str)] = &[
    (0x0218, "wm2 / win4-7840U: rpm_read (16-bit BE)"),
    (0x0275, "wm2: manual_control_enable"),
    (0x1809, "wm2: pwm_write"),
    (0x1841, "GPD_PWM_CTR_OFFSET (读 RPM 前预置 0xB8)"),
    (0x0476, "mpc2: rpm_read"),
    (0x0478, "win_mini / pocket4: rpm_read"),
    (0x047A, "win_mini / pocket4 / mpc2: pwm_write"),
    (0x047B, "duo: pwm_write"),
    (0xC880, "win4-6800U: rpm_read (端口 0x2E/0x2F)"),
    (0xC311, "win4-6800U: pwm_write (端口 0x2E/0x2F)"),
];

fn read_trim(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn list_dir(path: &str) -> Vec<String> {
    fs::read_dir(path).ok().map(|it| {
        it.filter_map(|e| e.ok())
          .map(|e| e.file_name().to_string_lossy().to_string())
          .collect()
    }).unwrap_or_default()
}

fn hwmon_info() -> Vec<Value> {
    let mut out = Vec::new();
    for name in list_dir("/sys/class/hwmon") {
        let base = format!("/sys/class/hwmon/{name}");
        let mut obj = json!({ "name": name, "chip": read_trim(&format!("{base}/name")) });
        if let Ok(entries) = fs::read_dir(&base) {
            let mut attrs = serde_json::Map::new();
            for e in entries.flatten() {
                let fname = e.file_name().to_string_lossy().to_string();
                if fname.ends_with("_input") || fname.ends_with("_label") || fname.starts_with("pwm") || fname.starts_with("fan") {
                    if let Ok(v) = fs::read_to_string(e.path()) {
                        attrs.insert(fname, json!(v.trim()));
                    }
                }
            }
            obj["attributes"] = Value::Object(attrs);
        }
        out.push(obj);
    }
    out
}

fn iio_info() -> Vec<Value> {
    let mut out = Vec::new();
    for name in list_dir("/sys/bus/iio/devices") {
        let base = format!("/sys/bus/iio/devices/{name}");
        let mut obj = json!({ "device": name, "name": read_trim(&format!("{base}/name")) });
        let mut channels = serde_json::Map::new();
        if let Ok(entries) = fs::read_dir(&base) {
            for e in entries.flatten() {
                let fname = e.file_name().to_string_lossy().to_string();
                if fname.starts_with("in_") && (fname.ends_with("_raw") || fname.ends_with("_scale") || fname.ends_with("_sampling_frequency")) {
                    if let Ok(v) = fs::read_to_string(e.path()) {
                        channels.insert(fname, json!(v.trim()));
                    }
                }
            }
        }
        obj["channels"] = Value::Object(channels);
        out.push(obj);
    }
    out
}

fn power_info() -> Vec<Value> {
    let mut out = Vec::new();
    for name in list_dir("/sys/class/power_supply") {
        let base = format!("/sys/class/power_supply/{name}");
        let mut obj = json!({ "name": name });
        for key in ["type", "status", "capacity", "energy_now", "energy_full", "power_now", "online", "charge_control_end_threshold"] {
            if let Some(v) = read_trim(&format!("{base}/{key}")) {
                obj[key] = json!(v);
            }
        }
        out.push(obj);
    }
    out
}

/// 只读扫描 EC RAM 候选地址：寻找随风扇/温度变化的 16 位 RPM 寄存器与 PWM 寄存器。
/// 严格只读，且仅在有 /dev/port 权限时运行。
fn ec_scan() -> Value {
    let ec = match DevPortEc::open() {
        Ok(ec) => ec,
        Err(e) => return json!({ "available": false, "reason": format!("{e}") }),
    };
    let ports = EcPorts::default();
    let mut samples: Vec<(u16, u8)> = Vec::new();
    // 扫描 0x0000..=0x1FFF 的 ECRAM（常见 GPD 地址区间），耗时约 1~2s
    for off in 0..=0x1FFFu16 {
        if let Ok(v) = ec.read_ram(&ports, off) {
            samples.push((off, v));
        }
    }
    // RPM 候选：相邻两字节组成 100..=10000 的合理转速
    let mut rpm_candidates = Vec::new();
    for w in samples.windows(2) {
        if w[0].0 + 1 != w[1].0 { continue; }
        let rpm = ((w[0].1 as u16) << 8) | w[1].1 as u16;
        if (200..=12000).contains(&rpm) {
            rpm_candidates.push(json!({ "offset": w[0].0, "rpm": rpm, "hi": w[0].1, "lo": w[1].1 }));
        }
    }
    // PWM 候选：1..=244 且相邻值可能相关
    let pwm_candidates: Vec<_> = samples.iter()
        .filter(|(_, v)| (1..=244).contains(v))
        .map(|(off, v)| json!({ "offset": off, "value": v }))
        .take(200)
        .collect();

    json!({
        "available": true,
        "ports": { "addr": ports.addr_port, "data": ports.data_port },
        "scanned_range": [0, 0x1FFF],
        "rpm_candidates_count": rpm_candidates.len(),
        "rpm_candidates": rpm_candidates.iter().take(40).collect::<Vec<_>>(),
        "pwm_candidates_sample": pwm_candidates,
        "known_registers": known_registers(&ec, &ports),
    })
}

/// 读取主线 gpd-fan.c 已知布局地址的当前值（只读）。
fn known_registers(ec: &DevPortEc, ports: &EcPorts) -> Vec<Value> {
    KNOWN_REGISTERS.iter().filter_map(|(off, desc)| {
        let lo = ec.read_ram(ports, *off).ok()?;
        let hi = ec.read_ram(ports, off.wrapping_add(1)).ok()?;
        Some(json!({
            "offset": format!("0x{off:04X}"),
            "desc": desc,
            "value": lo,
            "rpm16_be": ((lo as u16) << 8) | hi as u16,
        }))
    }).collect()
}

/// 一次完整 ECRAM 快照（0x0000..=0x1FFF），严格只读。
fn ec_snapshot(ec: &DevPortEc, ports: &EcPorts) -> Vec<u8> {
    (0..=0x1FFFu16).map(|off| ec.read_ram(ports, off).unwrap_or(0)).collect()
}

/// 多轮快照差分：真正的 RPM 寄存器会随风扇转动持续小幅波动，
/// 静态配置/随机数据则不会。用于把数百个启发式候选收敛到少数可信地址。
/// 全程只读；配合 CPU 压力测试（风扇加速）效果最好。
fn ec_diff(rounds: usize) -> Value {
    let ec = match DevPortEc::open() {
        Ok(ec) => ec,
        Err(e) => return json!({ "available": false, "reason": format!("{e}") }),
    };
    let ports = EcPorts::default();
    let rounds = rounds.clamp(2, 12);
    let started = Instant::now();
    let mut snaps: Vec<Vec<u8>> = Vec::new();
    for _ in 0..rounds {
        snaps.push(ec_snapshot(&ec, &ports));
        std::thread::sleep(Duration::from_millis(350));
    }
    let mut dynamic: Vec<Value> = Vec::new();
    for off in 0..0x1FFFusize {
        let vals: Vec<u16> = snaps.iter()
            .map(|s| ((s[off] as u16) << 8) | s[off + 1] as u16)
            .collect();
        let min = *vals.iter().min().unwrap();
        let max = *vals.iter().max().unwrap();
        if min == max { continue; }
        if !(200..=12_000).contains(&min) && !(200..=12_000).contains(&max) { continue; }
        let changes = vals.windows(2).filter(|w| w[0] != w[1]).count();
        dynamic.push(json!({
            "offset": format!("0x{off:04X}"),
            "min_rpm": min, "max_rpm": max, "span": max - min,
            "changes": changes, "samples": vals,
        }));
    }
    dynamic.sort_by(|a, b| {
        b["changes"].as_u64().cmp(&a["changes"].as_u64())
            .then(b["span"].as_u64().cmp(&a["span"].as_u64()))
    });
    let total = dynamic.len();
    json!({
        "available": true,
        "rounds": rounds,
        "elapsed_ms": started.elapsed().as_millis(),
        "dynamic_registers_count": total,
        "dynamic_registers": dynamic.iter().take(40).collect::<Vec<_>>(),
        "known_registers_trace": KNOWN_REGISTERS.iter().map(|(off, desc)| {
            let vals: Vec<u16> = snaps.iter().map(|s| {
                if (*off as usize) < 0x1FFF {
                    ((s[*off as usize] as u16) << 8) | s[*off as usize + 1] as u16
                } else {
                    ec.read_rpm(&ports, *off).unwrap_or(0)
                }
            }).collect();
            json!({ "offset": format!("0x{off:04X}"), "desc": desc, "rpm16_be": vals })
        }).collect::<Vec<_>>(),
        "hint": "让 CPU 负载/风扇转速变化后再跑一次；持续波动且数值在 1000-8000 的 16 位地址最可能是 rpm_read。本模式严格只读。",
    })
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("gpdtool-probe —— 只读实机探测\n\n  (无参数)            完整硬件报告（含 EC 单次扫描与已知布局地址读数）\n  --ec-diff [轮数]     多轮 EC 快照差分，找出随风扇波动的 RPM 寄存器（默认 5 轮）\n  --ec-dump <路径>     把 0x0000..=0x1FFF 完整 ECRAM 快照写成二进制文件\n\n所有模式均为只读，不会向 EC 写入任何值。EC 相关模式需要 root + /dev/port。");
        return Ok(());
    }
    if let Some(pos) = args.iter().position(|a| a == "--ec-diff") {
        let rounds = args.get(pos + 1).and_then(|s| s.parse::<usize>().ok()).unwrap_or(5);
        println!("{}", serde_json::to_string_pretty(&ec_diff(rounds))?);
        return Ok(());
    }
    if let Some(pos) = args.iter().position(|a| a == "--ec-dump") {
        let path = match args.get(pos + 1) {
            Some(p) => p,
            None => { eprintln!("--ec-dump 需要指定输出路径"); std::process::exit(2); }
        };
        let ec = DevPortEc::open()?;
        let snap = ec_snapshot(&ec, &EcPorts::default());
        fs::write(path, &snap)?;
        println!("已写入只读 ECRAM 快照: {path} ({} bytes)", snap.len());
        return Ok(());
    }
    let dmi_base = "/sys/devices/virtual/dmi/id";
    let report = json!({
        "dmi": {
            "sys_vendor": read_trim(&format!("{dmi_base}/sys_vendor")),
            "product_name": read_trim(&format!("{dmi_base}/product_name")),
            "product_version": read_trim(&format!("{dmi_base}/product_version")),
            "board_name": read_trim(&format!("{dmi_base}/board_name")),
            "bios_version": read_trim(&format!("{dmi_base}/bios_version")),
        },
        "kernel": read_trim("/proc/sys/kernel/osrelease"),
        "cpuinfo_model": fs::read_to_string("/proc/cpuinfo").ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("model name")).map(|l| l.to_string())),
        "modules": list_dir("/sys/module").into_iter()
            .filter(|m| ["gpd_fan", "bmi270_core", "bmi270_i2c", "ryzen_smu", "acpi_call", "uhid", "uinput"]
                .contains(&m.as_str())).collect::<Vec<_>>(),
        "hwmon": hwmon_info(),
        "iio": iio_info(),
        "backlight": list_dir("/sys/class/backlight").into_iter().map(|n| {
            let b = format!("/sys/class/backlight/{n}");
            json!({ "name": n, "brightness": read_trim(&format!("{b}/brightness")),
                    "max_brightness": read_trim(&format!("{b}/max_brightness")) })
        }).collect::<Vec<_>>(),
        "power_supply": power_info(),
        "dev_input": list_dir("/dev/input"),
        "dev_port": Path::new("/dev/port").exists(),
        "ec_scan": ec_scan(),
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
