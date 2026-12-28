//! GPDTool Linux 命令行客户端。
//!
//! 用法示例：
//!   gpdtool status
//!   gpdtool tdp 45          # 设置 PL1=45W，PL2 自动=46W
//!   gpdtool slot low|mid|high
//!   gpdtool fan auto|silent|balance|turbo|<0-255>
//!   gpdtool brightness 80
//!   gpdtool volume 60
//!   gpdtool fps 60|off
//!   gpdtool charge 80
//!   gpdtool call <method> '<json-params>'

use anyhow::Result;
use gpdtool_core::ipc::{call, socket_path};
use serde_json::{json, Value};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("status");
    let val = args.get(2).map(String::as_str).unwrap_or("");
    let (method, params): (&str, Value) = match cmd {
        "status" | "stat" => ("get_status", json!({})),
        "config" => ("get_config", json!({})),
        "tdp" => ("set_tdp_pl1", json!({ "pl1_mw": val.parse::<u32>()? * 1000 })),
        "slot" => ("set_tdp_slot", json!({ "slot": val })),
        "boost" => ("set_cpu_boost", json!({ "enabled": val == "on" })),
        "cpu-max" => ("set_cpu_freq_max", json!({ "mhz": val.parse::<u32>()? })),
        "gpu-max" => ("set_gpu_freq_max", json!({ "mhz": val.parse::<u32>()? })),
        "fan" => match val {
            "auto" | "silent" | "balance" | "turbo" | "custom" => ("set_fan_mode", json!({ "mode": val })),
            duty => ("set_fan_duty", json!({ "duty": duty.parse::<u8>()? })),
        },
        "extfan" => ("set_external_fan", json!({
            "enabled": val != "off",
            "duty": args.get(3).and_then(|s| s.parse::<u8>().ok())
        })),
        "brightness" | "bri" => ("set_brightness", json!({ "percent": val.parse::<u8>()? })),
        "volume" | "vol" => ("set_volume", json!({ "percent": val.parse::<u8>()? })),
        "refresh" | "hz" => ("set_refresh_rate", json!({ "hz": val.parse::<u32>()? })),
        "charge" => ("set_charge_limit", json!({ "percent": val.parse::<u8>()? })),
        "fps" => ("set_fps_limit", json!({
            "fps": if val == "off" { None } else { Some(val.parse::<u32>()?) }
        })),
        "osd" => ("set_osd", json!({ "enabled": val != "off", "horizontal": true })),
        "gyro" => ("set_gyro", json!({ "enabled": val == "on" })),
        "vibration" => ("set_vibration", json!({ "level": val.parse::<u8>()? })),
        "freeze" => ("freeze_process", json!({ "pid": val.parse::<u32>()? })),
        "unfreeze" => ("unfreeze_process", json!({ "pid": val.parse::<u32>()? })),
        "osk" => ("launch_osk", json!({})),
        "screenshot" => ("screenshot", json!({})),
        "theme" => ("set_theme", json!({ "theme": val })),
        "lang" => ("set_language", json!({ "language": val })),
        "autostart" => match val {
            "on" | "enable" => ("set_autostart", json!({ "enabled": true })),
            "off" | "disable" => ("set_autostart", json!({ "enabled": false })),
            _ => ("get_autostart", json!({})),
        },
        "quit" | "exit" => ("quit", json!({})),
        "changes" | "audit" => ("get_changes", json!({})),
        "call" => (args.get(2).map(String::as_str).unwrap_or("get_status"),
                   args.get(3).map(|s| serde_json::from_str(s)).transpose()?.unwrap_or(json!({}))),
        _ => anyhow::bail!("未知命令: {cmd}（可用: status config tdp slot boost cpu-max gpu-max fan extfan brightness volume refresh charge fps osd gyro vibration freeze unfreeze osk screenshot theme lang autostart changes quit call）"),
    };
    let result = call(&socket_path(), method, params).await?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
