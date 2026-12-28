//! GPD WIN Max 3 Linux 守护进程（root systemd 服务）。
//!
//! 职责：
//! - 唯一硬件访问层（EC / SMU / IIO / sysfs / 外部工具）
//! - 策略循环：风扇曲线、AC/DC 联动、30s TDP 守护重应用、IMU 采样
//! - 本地 Unix socket JSON-RPC 2.0 服务（/run/gpdtool/daemon.sock, root:gpdtool 0660）
//!
//! 安全：退出时恢复风扇自动模式；未探测的 EC 寄存器绝不写入。

mod backends;
mod input;
mod safety;
mod tracker;

use anyhow::{bail, Result};
use gpdtool_core::hardware::HardwareConfig;
use gpdtool_core::ipc::{err, ok, runtime_dir, socket_path, RpcRequest, RpcResponse};
use gpdtool_core::policy::{clamp_tdp, fan_duty_for_temp, needs_tdp_reapply};
use gpdtool_core::profile::{FanMode, ProfileConfig, TdpSlot};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;

/// 进程退出信号：quit RPC / SIGTERM / SIGINT 任一触发即进入安全退出流程。
#[derive(Clone)]
struct Shutdown {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}
impl Shutdown {
    fn new() -> Self {
        Self { flag: Arc::new(AtomicBool::new(false)), notify: Arc::new(Notify::new()) }
    }
    fn trigger(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    fn is_set(&self) -> bool { self.flag.load(Ordering::SeqCst) }
    async fn wait(&self) {
        loop {
            if self.is_set() { return; }
            let notified = self.notify.notified();
            if self.is_set() { return; }
            notified.await;
        }
    }
}

struct State {
    hw: HardwareConfig,
    profile: ProfileConfig,
    tdp_setpoint_mw: u32,
    last_fan_duty: Option<u8>,
    config_path: String,
    _hw_config_path: String,
    gyro: Arc<Mutex<input::GyroController>>,
    shutdown: Shutdown,
}

impl State {
    fn init() -> Result<Self> {
        let product = backends::read_one("/sys/devices/virtual/dmi/id/product_name")
            .unwrap_or_default();
        let config_path = "/etc/gpdtool/profile.toml".to_string();
        let hw_config_path = "/etc/gpdtool/hardware.toml".to_string();
        // 配置缺字段/写坏时降级为内置安全配置（EC 寄存器全为 None，写入被禁用），
        // 而不是让 daemon 崩溃重启、导致所有 RPC 与 UI 一起失效。
        let p = std::path::Path::new(&hw_config_path);
        let custom = if p.exists() {
            match HardwareConfig::load(p) {
                Ok(c) => Some(c),
                Err(e) => {
                    eprintln!("[gpdtool] 警告: {hw_config_path} 加载失败({e})，降级为内置安全配置，EC 写入禁用");
                    None
                }
            }
        } else { None };
        let hw = custom.clone().unwrap_or_else(|| {
            HardwareConfig::for_dmi(&product).unwrap_or_else(HardwareConfig::win_max_3)
        });
        let profile = ProfileConfig::load(std::path::Path::new(&config_path))?;
        let source = backends::power_source();
        let setpoint = if custom.is_some() { 45_000 }
                       else { profile.resolve_tdp(source, None).stapm_mw };
        let gyro = Arc::new(Mutex::new(input::GyroController::new(hw.imu.clone(), profile.gyro.clone())));
        Ok(Self {
            hw, profile,
            tdp_setpoint_mw: setpoint,
            last_fan_duty: None,
            config_path,
            _hw_config_path: hw_config_path,
            gyro,
            shutdown: Shutdown::new(),
        })
    }

    fn save_profile(&self) -> Result<()> {
        self.profile.save(std::path::Path::new(&self.config_path))
    }

    fn apply_current_tdp(&mut self) -> Result<()> {
        let source = backends::power_source();
        let tdp = self.profile.resolve_tdp(source, Some(self.tdp_setpoint_mw));
        let safe = clamp_tdp(&tdp, source, self.hw.tdp_min_mw,
            self.hw.tdp_max_mw_ac, self.hw.tdp_max_mw_battery, self.hw.tctl_max_c);
        self.tdp_setpoint_mw = safe.stapm_mw;
        backends::apply_tdp(&safe)
    }
}

/// 查系统组 gid（用于把 RPC socket 属组设为 gpdtool）
#[cfg(unix)]
fn group_gid(name: &str) -> Option<u32> {
    let c = std::ffi::CString::new(name).ok()?;
    unsafe {
        let gr = libc::getgrnam(c.as_ptr());
        if gr.is_null() { None } else { Some((*gr).gr_gid) }
    }
}

fn status(state: &State) -> Value {
    json!({
        "product": state.hw.product_name,
        "power_source": format!("{:?}", backends::power_source()),
        "cpu_temp_c": backends::cpu_temp_c(),
        "apu_power_mw": backends::apu_power_mw(),
        "fan_rpm": backends::fan_rpm(&state.hw),
        "fan_rpm_source": backends::fan_rpm_source(&state.hw),
        "brightness": backends::get_brightness(),
        "volume": backends::get_volume(),
        "tdp_setpoint_mw": state.tdp_setpoint_mw,
        "fan_duty": state.last_fan_duty,
        "profile": state.profile,
    })
}

fn dispatch(req: &RpcRequest, state: &mut State) -> RpcResponse {
    let p = &req.params;
    let res: Result<Value> = (|| match req.method.as_str() {
        "get_status" => Ok(status(state)),
        "get_config" => Ok(json!({ "profile": state.profile, "hardware": state.hw })),
        "set_config" => {
            if let Some(v) = p.get("profile") {
                state.profile = serde_json::from_value(v.clone())?;
                state.save_profile()?;
                state.apply_current_tdp()?;
            }
            Ok(json!({ "ok": true }))
        }
        "set_tdp_pl1" => {
            let mw = p["pl1_mw"].as_u64().context_num()? as u32;
            state.tdp_setpoint_mw = mw;
            state.apply_current_tdp()?;
            Ok(json!({ "pl1_mw": state.tdp_setpoint_mw, "pl2_mw": state.tdp_setpoint_mw + 1000 }))
        }
        "set_tdp_slot" => {
            let slot = match p["slot"].as_str().unwrap_or("mid") {
                "low" => TdpSlot::Low, "mid" => TdpSlot::Mid,
                "high" => TdpSlot::High, "custom" => TdpSlot::Custom,
                _ => bail!("无效档位"),
            };
            state.profile.active_slot = slot;
            state.save_profile()?;
            let src = backends::power_source();
            state.tdp_setpoint_mw = state.profile.resolve_tdp(src, None).stapm_mw;
            state.apply_current_tdp()?;
            Ok(json!({ "slot": format!("{slot:?}"), "pl1_mw": state.tdp_setpoint_mw }))
        }
        "set_cpu_boost" => {
            let boost = p["enabled"].as_bool().unwrap_or(true);
            state.profile.cpu_boost = boost;
            state.save_profile()?;
            // amd_pstate 下通过 EPP / boost 开关控制
            let boost_path = "/sys/devices/system/cpu/cpufreq/boost";
            if std::path::Path::new(boost_path).exists() {
                tracker::tracked_sysfs_write(boost_path, if boost { "1" } else { "0" })?;
            }
            Ok(json!({ "enabled": boost }))
        }
        "set_cpu_freq_max" => {
            let mhz = p["mhz"].as_u64().context_num()? as u32;
            backends::set_cpu_freq_max(mhz)?;
            Ok(json!({ "mhz": mhz }))
        }
        "set_gpu_freq_max" => {
            let mhz = p["mhz"].as_u64().context_num()? as u32;
            // SMU 无标准回读接口，无法精确还原；记录审计说明，随 TDP 安全档一并交还固件
            tracker::note(format!("GPU 频率上限设为 {mhz} MHz（SMU 无回读接口，退出时随 TDP 交还固件默认）"));
            backends::run("ryzenadj", &[&format!("--max-gfxclk={mhz}")])?;
            Ok(json!({ "mhz": mhz }))
        }
        "set_fan_mode" => {
            let mode = match p["mode"].as_str().unwrap_or("auto") {
                "auto" => FanMode::Auto, "silent" => FanMode::Silent,
                "balance" => FanMode::Balance, "turbo" => FanMode::Turbo,
                "custom" => FanMode::Custom, _ => bail!("无效风扇模式"),
            };
            state.profile.fan.mode = mode;
            state.save_profile()?;
            if mode == FanMode::Auto { backends::set_fan_auto(&state.hw)?; }
            Ok(json!({ "mode": format!("{mode:?}") }))
        }
        "set_fan_duty" => {
            let duty = p["duty"].as_u64().context_num()? as u8;
            let ch = p["channel"].as_u64().unwrap_or(0) as usize;
            backends::set_fan_duty(&state.hw, ch, duty)?;
            state.last_fan_duty = Some(duty);
            Ok(json!({ "duty": duty }))
        }
        "set_fan_curve" => {
            if let Some(v) = p.get("curve") {
                state.profile.fan.custom_curve = serde_json::from_value(v.clone())?;
            }
            if let Some(d) = p["delay_s"].as_u64() { state.profile.fan.curve_delay_s = d as u32; }
            state.save_profile()?;
            Ok(json!({ "ok": true }))
        }
        "set_external_fan" => {
            let enabled = p["enabled"].as_bool().unwrap_or(false);
            state.profile.fan.external_fan_enabled = enabled;
            state.save_profile()?;
            if let Some(duty) = p["duty"].as_u64() {
                state.profile.fan.external_fan_duty = duty as u8;
                backends::set_fan_duty(&state.hw, 2, duty as u8)?;
            }
            Ok(json!({ "enabled": enabled, "note": "MAX3 外置风扇需最新 BIOS 与 EC 固件" }))
        }
        "set_brightness" => { backends::set_brightness(p["percent"].as_u64().context_num()? as u8)?; Ok(json!({"ok":true})) }
        "set_volume" => { backends::set_volume(p["percent"].as_u64().context_num()? as u8)?; Ok(json!({"ok":true})) }
        "set_refresh_rate" => { backends::set_refresh_rate(p["hz"].as_u64().context_num()? as u32)?; Ok(json!({"ok":true})) }
        "set_charge_limit" => { backends::set_charge_limit(&state.hw, p["percent"].as_u64().context_num()? as u8)?; Ok(json!({"ok":true})) }
        "set_fps_limit" => {
            let fps = p["fps"].as_u64().map(|v| v as u32);
            state.profile.fps_limit = fps;
            state.save_profile()?;
            backends::set_fps_limit(fps)?;
            Ok(json!({ "fps": fps }))
        }
        "set_osd" => { backends::set_osd(p["enabled"].as_bool().unwrap_or(true), p["horizontal"].as_bool().unwrap_or(false))?; Ok(json!({"ok":true})) }
        "set_gyro" => {
            if let Some(mode) = p["mode"].as_str() {
                state.profile.gyro.mode = match mode {
                    "mouse" => gpdtool_core::profile::GyroMode::Mouse,
                    "xbox_left" => gpdtool_core::profile::GyroMode::XboxLeftStick,
                    "xbox_right" => gpdtool_core::profile::GyroMode::XboxRightStick,
                    "ps4" => gpdtool_core::profile::GyroMode::Ps4Native,
                    _ => bail!("无效陀螺仪模式"),
                };
            }
            if let Some(e) = p["enabled"].as_bool() { state.profile.gyro.enabled = e; }
            if let Some(s) = p["sensitivity"].as_f64() { state.profile.gyro.sensitivity = s as f32; }
            if let Some(b) = p["activate_button"].as_str() { state.profile.gyro.activate_button = b.into(); }
            state.save_profile()?;
            state.gyro.lock().unwrap().update_settings(state.profile.gyro.clone());
            Ok(json!({ "gyro": state.profile.gyro }))
        }
        "set_vibration" => {
            state.profile.gyro.vibration_level = p["level"].as_u64().context_num()? as u8;
            state.save_profile()?;
            Ok(json!({ "level": state.profile.gyro.vibration_level }))
        }
        "set_back_key" => {
            let key = p["key"].as_str().unwrap_or("L4");
            let action: gpdtool_core::profile::BackKeyAction = serde_json::from_value(p["action"].clone())?;
            if action.steps.len() > 4 { bail!("背键最多 4 步序列"); }
            state.profile.quick_actions.back_keys.insert(key.into(), action);
            state.save_profile()?;
            Ok(json!({ "ok": true, "key": key }))
        }
        "freeze_process" => { backends::freeze_process(p["pid"].as_u64().context_num()? as u32, true)?; Ok(json!({"ok":true})) }
        "unfreeze_process" => { backends::freeze_process(p["pid"].as_u64().context_num()? as u32, false)?; Ok(json!({"ok":true})) }
        "launch_osk" => { backends::launch_osk()?; Ok(json!({"ok":true})) }
        "screenshot" => { backends::screenshot()?; Ok(json!({"ok":true})) }
        "set_theme" => { state.profile.theme = p["theme"].as_str().unwrap_or("fresh-blue").into(); state.save_profile()?; Ok(json!({"ok":true})) }
        "set_language" => { state.profile.language = p["language"].as_str().unwrap_or("zh-CN").into(); state.save_profile()?; Ok(json!({"ok":true})) }
        // 运行时变更审计：列出本程序当前对操作系统/其他应用造成的所有更改，
        // 这些项目都会在退出时精确还原；外部改动过的项目会被跳过以免覆盖。
        "get_changes" => Ok(json!({
            "count": tracker::changes().len(),
            "changes": tracker::changes(),
            "policy": "退出时按逆序还原到修改前原值；若当前值已被外部改动则跳过还原",
        })),
        "get_probe_report" => Ok(json!({ "hint": "请以 root 运行 gpdtool-probe > probe-report.json" })),
        "get_autostart" => {
            let enabled = backends::autostart_enabled();
            Ok(json!({ "enabled": enabled, "unit": "gpdtool.service" }))
        }
        "set_autostart" => {
            let enable = p["enabled"].as_bool()
                .ok_or_else(|| anyhow::anyhow!("缺少 bool 参数 enabled"))?;
            backends::set_autostart(enable)?;
            Ok(json!({ "enabled": backends::autostart_enabled(), "unit": "gpdtool.service" }))
        }
        "quit" => {
            // 回复先发出，随后主循环执行完整 fail-safe 恢复并退出
            state.shutdown.trigger();
            Ok(json!({ "ok": true, "message": "正在交还固件控制权并退出" }))
        }
        other => bail!("未知方法: {other}"),
    })();
    match res {
        Ok(v) => ok(req.id, v),
        Err(e) => err(req.id, -32000, format!("{e}")),
    }
}

trait ContextNum {
    fn context_num(&self) -> Result<u64>;
}
impl ContextNum for Option<u64> {
    fn context_num(&self) -> Result<u64> {
        self.ok_or_else(|| anyhow::anyhow!("缺少必需的数值参数"))
    }
}

async fn handle_client(stream: UnixStream, state: Arc<Mutex<State>>) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut line = String::new();
    while let Ok(n) = reader.read_line(&mut line).await {
        if n == 0 { break; }
        if let Ok(req) = serde_json::from_str::<RpcRequest>(&line) {
            let payload = {
                let mut st = state.lock().unwrap();
                serde_json::to_string(&dispatch(&req, &mut st)).unwrap()
            };
            let _ = write.write_all(payload.as_bytes()).await;
            let _ = write.write_all(b"\n").await;
            let _ = write.flush().await;
        }
        line.clear();
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let state = Arc::new(Mutex::new(State::init()?));
    // 固件控制权交还：panic hook + RAII Drop 守卫（覆盖 panic / 正常 / 信号退出）
    let hw_cfg = Arc::new(state.lock().unwrap().hw.clone());
    safety::install_panic_hook(hw_cfg.clone());
    let _guard = safety::SafetyGuard::new(hw_cfg);
    let shutdown = state.lock().unwrap().shutdown.clone();

    let rt_dir = runtime_dir();
    std::fs::create_dir_all(&rt_dir)?;
    let sock = socket_path();
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;
    // 权限 root:gpdtool 0660（需先创建 gpdtool 组）。
    // systemd 单元已设 Group=gpdtool，这里再做一次显式 chown，
    // 使手动以 root 启动 daemon 时同样可访问；非 root 场景静默跳过。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o660))?;
        if let (Some(gid), Some(cpath)) = (group_gid("gpdtool"), std::ffi::CString::new(sock.as_os_str().as_encoded_bytes()).ok()) {
            // chown 失败不应导致 daemon 退出（非 root 测试环境属组本就正确）
            unsafe { libc::chown(cpath.as_ptr(), 0, gid); }
        }
    }

    // IMU 采样循环：100Hz 读取 BMI260 → One Euro Filter → 注入虚拟手柄/鼠标
    let gyro_shared = { state.lock().unwrap().gyro.clone() };
    let imu_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(10));
        let mut pad: Option<input::UhidVirtualPad> = None;
        loop {
            if imu_shutdown.is_set() { break; }
            tick.tick().await;
            let mut gyro = gyro_shared.lock().unwrap();
            // LT 激活状态由 evdev 热键线程写入 /run/gpdtool/gyro-trigger
            let trigger = std::fs::read_to_string(rt_dir.join("gyro-trigger"))
                .map(|s| s.trim() == "1").unwrap_or(false);
            gyro.set_trigger(trigger);
            if let Some(out) = gyro.sample() {
                if out.active {
                    if pad.is_none() {
                        pad = input::UhidVirtualPad::create("GPDTool Virtual DualSense").ok();
                    }
                    if let Some(ref mut p) = pad {
                        let _ = p.send_gyro(&out);
                    }
                }
            }
        }
    });

    // 策略循环：1s 风扇曲线 + 30s TDP 守护
    let policy_state = state.clone();
    let policy_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        let mut tdp_tick = 0u32;
        loop {
            if policy_shutdown.is_set() { break; }
            tick.tick().await;
            let mut st = policy_state.lock().unwrap();
            if st.profile.fan.mode != FanMode::Auto {
                if let Some(temp) = backends::cpu_temp_c() {
                    if let Some(duty) = fan_duty_for_temp(&st.profile.fan, temp) {
                        if st.last_fan_duty != Some(duty) {
                            if backends::set_fan_duty(&st.hw, 0, duty).is_ok() {
                                st.last_fan_duty = Some(duty);
                            }
                        }
                    }
                }
            }
            tdp_tick += 1;
            if tdp_tick >= 30 {
                tdp_tick = 0;
                if let Some(measured) = backends::apu_power_mw() {
                    if needs_tdp_reapply(st.tdp_setpoint_mw, measured, 3_000) {
                        let _ = st.apply_current_tdp();
                    }
                }
            }
        }
    });

    // 信号处理：SIGTERM / SIGINT 触发与 quit RPC 相同的优雅退出
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sigint = signal(SignalKind::interrupt())?;
        let sh = shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = sigterm.recv() => eprintln!("[gpdtool] 收到 SIGTERM"),
                _ = sigint.recv() => eprintln!("[gpdtool] 收到 SIGINT"),
            }
            sh.trigger();
        });
    }

    eprintln!("gpdtool-daemon listening on {}", socket_path().display());
    loop {
        tokio::select! {
            _ = shutdown.wait() => {
                eprintln!("[gpdtool] 退出信号已触发，进入安全退出");
                break;
            }
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let st = state.clone();
                tokio::spawn(handle_client(stream, st));
            }
        }
    }
    // 给后台循环短暂时间观察到退出标志，避免恢复后竞态写硬件
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    // _guard 在此作用域结束时 Drop -> 恢复固件控制权（幂等）
    Ok(())
}
