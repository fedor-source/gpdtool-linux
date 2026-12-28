//! GPDTool Linux 图形控制面板（GTK4），对标 Windows 版 GPDTool 覆盖层。
//!
//! 分区：实时监控 / 功耗 TDP / 风扇 / 显示与音频 / 帧率与监控 / 体感与工具 /
//!       系统设置（开机自启、主题、语言）/ 中途安全退出。
//! 仅通过本地 Unix socket JSON-RPC 与 root daemon 通信，不直接触碰硬件。

use anyhow::Result;
use gpdtool_core::ipc::{call, socket_path};
use gtk4::glib::{timeout_add_local, ControlFlow, Propagation};
use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, Box, Button, Frame, Grid, Label, Orientation, Scale,
    Switch,
};
use serde_json::{json, Value};
use std::time::Duration;

const CSS: &str = r#"
.gpdtool-overlay { background-color: #121826; color: #e8eef7; }
.gpdtool-overlay label { color: #e8eef7; }
.gpdtool-overlay frame { border: 1px solid #2b3b55; border-radius: 8px; }
.gpdtool-overlay frame > label { color: #7dd3fc; font-weight: bold; }
/* GTK4/Adwaita 主题用 background-image 渐变绘制按钮，仅设置 background-color
   会被渐变盖住，导致浅色文字落在白底上不可读。必须同时清掉 background-image。 */
.gpdtool-overlay button,
.gpdtool-overlay button.text-button,
.gpdtool-overlay button.image-button {
    background-color: #1e2b40;
    background-image: none;
    color: #e8eef7;
    border: 1px solid #334966;
    border-radius: 6px;
    padding: 6px 10px;
    box-shadow: none;
}
.gpdtool-overlay button label { color: #e8eef7; }
.gpdtool-overlay button:hover { background-color: #2b3e5c; background-image: none; }
.gpdtool-overlay button:active,
.gpdtool-overlay button:checked { background-color: #1d4ed8; background-image: none; color: #ffffff; }
.gpdtool-overlay button:active label,
.gpdtool-overlay button:checked label { color: #ffffff; }
.gpdtool-overlay button:disabled { background-color: #161e2d; background-image: none; color: #8494ad; }
.gpdtool-overlay button:disabled label { color: #8494ad; }
.gpdtool-overlay scale { margin: 2px 4px; }
.gpdtool-overlay headerbar { background-color: #0b101b; background-image: none; }
.gpdtool-overlay headerbar label,
.gpdtool-overlay headerbar .title { color: #7dd3fc; }
.status-bar { background-color: #0b101b; border-radius: 6px; padding: 8px 12px; font-family: monospace; }
.gpdtool-overlay button.quit-btn { background-color: #7f1d1d; background-image: none; border-color: #b91c1c; color: #ffffff; font-weight: bold; }
.gpdtool-overlay button.quit-btn label { color: #ffffff; }
.gpdtool-overlay button.quit-btn:hover { background-color: #991b1b; background-image: none; }
.title { font-size: 18px; font-weight: bold; color: #7dd3fc; }
.section-title { font-weight: bold; color: #93c5fd; }
.accent { color: #facc15; }
"#;

fn rpc(method: &str, params: Value) -> Value {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(_) => return json!({ "error": "runtime" }),
    };
    rt.block_on(call(&socket_path(), method, params))
        .unwrap_or_else(|e| json!({ "error": format!("{e}") }))
}

fn titled_frame(title: &str, child: &impl IsA<gtk4::Widget>) -> Frame {
    let f = Frame::new(Some(title));
    f.set_child(Some(child));
    f.set_margin_top(6);
    f.set_margin_bottom(6);
    f.set_margin_start(6);
    f.set_margin_end(6);
    f
}

fn show_toast(win: &ApplicationWindow, msg: &str) {
    let dlg = gtk4::MessageDialog::builder()
        .transient_for(win)
        .modal(true)
        .message_type(gtk4::MessageType::Info)
        .buttons(gtk4::ButtonsType::Ok)
        .text(msg)
        .build();
    dlg.present();
    dlg.connect_response(|d, _| d.close());
}

fn main() -> Result<()> {
    let app = Application::builder()
        .application_id("dev.gpdtool.linux.ui")
        .build();

    // 加载内置样式（GTK 初始化后、在 activate 回调内执行）
    app.connect_activate(|app| {
        let provider = gtk4::CssProvider::new();
        provider.load_from_data(CSS);
        gtk4::style_context_add_provider_for_display(
            &gtk4::gdk::Display::default().expect("无显示"),
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        let win = ApplicationWindow::builder()
            .application(app)
            .title("GPDTool · WIN Max 3")
            .default_width(840)
            .default_height(600)
            .decorated(true)
            .build();
        win.add_css_class("gpdtool-overlay");

        let root = Box::new(Orientation::Vertical, 8);
        root.set_margin_top(10);
        root.set_margin_bottom(10);
        root.set_margin_start(10);
        root.set_margin_end(10);

        // 标题栏
        let header = Box::new(Orientation::Horizontal, 8);
        let title = Label::new(Some("GPDTool · GPD WIN Max 3"));
        title.add_css_class("title");
        title.set_xalign(0.0);
        header.append(&title);
        let spacer = Label::new(None);
        header.append(&spacer);
        root.append(&header);

        // 实时监控状态栏
        let status = Label::new(Some("正在读取硬件状态…"));
        status.set_xalign(0.0);
        status.add_css_class("status-bar");
        let status_rc = status.clone();
        root.append(&status);

        let grid = Grid::new();
        grid.set_column_spacing(8);
        grid.set_row_spacing(8);
        grid.set_column_homogeneous(true);

        // ---- 功耗 TDP ----
        let tdp_box = Box::new(Orientation::Vertical, 6);
        let tdp_label = Label::new(Some("PL1 功耗 (15–110W) · PL2 自动 = PL1+1"));
        tdp_label.set_xalign(0.0);
        let tdp_scale = Scale::with_range(Orientation::Horizontal, 15.0, 110.0, 1.0);
        tdp_scale.set_value(45.0);
        let tdp_info = Label::new(Some("当前: 45W"));
        let tdp_info_rc = tdp_info.clone();
        let tdp_scale_rc = tdp_scale.clone();
        tdp_scale.connect_value_changed(move |s| {
            let w = s.value() as u32;
            tdp_info_rc.set_text(&format!("当前: {w}W"));
            rpc("set_tdp_pl1", json!({ "pl1_mw": w * 1000 }));
        });
        let slots = Box::new(Orientation::Horizontal, 6);
        for (name, slot) in [("静音", "low"), ("均衡", "mid"), ("狂暴", "high")] {
            let b = Button::with_label(name);
            let sl = slot.to_string();
            let sc = tdp_scale_rc.clone();
            b.connect_clicked(move |_| {
                let r = rpc("set_tdp_slot", json!({ "slot": sl }));
                if let Some(mw) = r["pl1_mw"].as_u64() { sc.set_value((mw / 1000) as f64); }
            });
            slots.append(&b);
        }
        tdp_box.append(&tdp_label);
        tdp_box.append(&tdp_scale);
        tdp_box.append(&tdp_info);
        tdp_box.append(&slots);
        grid.attach(&titled_frame("功耗 / TDP", &tdp_box), 0, 0, 1, 1);

        // ---- 风扇 ----
        let fan_box = Box::new(Orientation::Vertical, 6);
        let fan_modes = Box::new(Orientation::Horizontal, 6);
        for (name, mode) in [("自动", "auto"), ("静音", "silent"), ("均衡", "balance"), ("狂暴", "turbo")] {
            let b = Button::with_label(name);
            let m = mode.to_string();
            b.connect_clicked(move |_| { rpc("set_fan_mode", json!({ "mode": m })); });
            fan_modes.append(&b);
        }
        let fan_duty = Scale::with_range(Orientation::Horizontal, 0.0, 255.0, 1.0);
        fan_duty.set_value(120.0);
        let fan_duty_label = Label::new(Some("手动转速 0–255（切到手动模式生效）"));
        fan_duty_label.set_xalign(0.0);
        fan_duty.connect_value_changed(|s| {
            rpc("set_fan_duty", json!({ "duty": s.value() as u8 }));
        });
        fan_box.append(&fan_modes);
        fan_box.append(&fan_duty_label);
        fan_box.append(&fan_duty);
        grid.attach(&titled_frame("风扇", &fan_box), 1, 0, 1, 1);

        // ---- 显示与音频 ----
        let av_box = Box::new(Orientation::Vertical, 6);
        let bri = Scale::with_range(Orientation::Horizontal, 0.0, 100.0, 1.0);
        bri.set_value(80.0);
        bri.connect_value_changed(|s| { rpc("set_brightness", json!({ "percent": s.value() as u8 })); });
        let vol = Scale::with_range(Orientation::Horizontal, 0.0, 100.0, 1.0);
        vol.set_value(60.0);
        vol.connect_value_changed(|s| { rpc("set_volume", json!({ "percent": s.value() as u8 })); });
        let hz_row = Box::new(Orientation::Horizontal, 6);
        for hz in [165, 144, 120, 60] {
            let b = Button::with_label(&format!("{hz}Hz"));
            let h = hz;
            b.connect_clicked(move |_| { rpc("set_refresh_rate", json!({ "hz": h })); });
            hz_row.append(&b);
        }
        av_box.append(&Label::new(Some("亮度")));
        av_box.append(&bri);
        av_box.append(&Label::new(Some("音量")));
        av_box.append(&vol);
        av_box.append(&Label::new(Some("刷新率")));
        av_box.append(&hz_row);
        grid.attach(&titled_frame("显示与音频", &av_box), 0, 1, 1, 1);

        // ---- 帧率与监控 ----
        let fps_box = Box::new(Orientation::Vertical, 6);
        let fps_row = Box::new(Orientation::Horizontal, 6);
        for fps in [30, 40, 60, 144] {
            let b = Button::with_label(&format!("{fps} FPS"));
            let f = fps;
            b.connect_clicked(move |_| { rpc("set_fps_limit", json!({ "fps": f })); });
            fps_row.append(&b);
        }
        let off = Button::with_label("不限帧");
        off.connect_clicked(|_| { rpc("set_fps_limit", json!({ "fps": Value::Null })); });
        fps_row.append(&off);
        let osd_on = Button::with_label("OSD 开");
        osd_on.connect_clicked(|_| { rpc("set_osd", json!({ "enabled": true })); });
        let osd_off = Button::with_label("OSD 关");
        osd_off.connect_clicked(|_| { rpc("set_osd", json!({ "enabled": false })); });
        let osd_row = Box::new(Orientation::Horizontal, 6);
        osd_row.append(&osd_on);
        osd_row.append(&osd_off);
        fps_box.append(&fps_row);
        fps_box.append(&osd_row);
        grid.attach(&titled_frame("帧率与 OSD", &fps_box), 1, 1, 1, 1);

        // ---- 体感陀螺仪 ----
        let gyro_box = Box::new(Orientation::Vertical, 6);
        let gyro_row = Box::new(Orientation::Horizontal, 6);
        for (name, mode) in [("关", "off"), ("鼠标", "mouse"), ("左摇杆", "xbox_left"),
                             ("右摇杆", "xbox_right"), ("PS4 原生", "ps4")] {
            let b = Button::with_label(name);
            let m = mode.to_string();
            b.connect_clicked(move |_| {
                let params = if m == "off" {
                    json!({ "enabled": false })
                } else { json!({ "enabled": true, "mode": m }) };
                rpc("set_gyro", params);
            });
            gyro_row.append(&b);
        }
        let gyro_sens = Scale::with_range(Orientation::Horizontal, 0.2, 3.0, 0.1);
        gyro_sens.set_value(1.0);
        gyro_sens.connect_value_changed(|s| {
            rpc("set_gyro", json!({ "sensitivity": s.value() }));
        });
        gyro_box.append(&gyro_row);
        gyro_box.append(&Label::new(Some("灵敏度")));
        gyro_box.append(&gyro_sens);
        grid.attach(&titled_frame("体感陀螺仪", &gyro_box), 0, 2, 1, 1);

        // ---- 工具 ----
        let tools = Box::new(Orientation::Vertical, 6);
        let tools_row = Box::new(Orientation::Horizontal, 6);
        for (label, method) in [
            ("屏幕键盘", "launch_osk"),
            ("截图", "screenshot"),
            ("充电上限 80%", "set_charge_limit"),
            ("充电上限 100%", "set_charge_limit"),
        ] {
            let b = Button::with_label(label);
            let m = method.to_string();
            let pct = if label.contains("80") { 80 } else { 100 };
            b.connect_clicked(move |_| {
                let params = if m == "set_charge_limit" { json!({ "percent": pct }) } else { json!({}) };
                rpc(&m, params);
            });
            tools_row.append(&b);
        }
        tools.append(&tools_row);
        grid.attach(&titled_frame("快捷工具", &tools), 1, 2, 1, 1);

        // ---- 系统设置：开机自启 / 主题 / 语言 ----
        let sys_box = Box::new(Orientation::Vertical, 6);
        let auto_row = Box::new(Orientation::Horizontal, 6);
        let auto_label = Label::new(Some("开机自启（systemd gpdtool.service）"));
        auto_label.set_xalign(0.0);
        let auto_switch = Switch::new();
        auto_switch.set_active(rpc("get_autostart", json!({}))["enabled"].as_bool().unwrap_or(false));
        auto_switch.set_sensitive(true);
        let auto_state = Label::new(Some(if auto_switch.is_active() { "已启用" } else { "已关闭" }));
        let auto_state_rc = auto_state.clone();
        auto_switch.connect_state_set(move |sw, on| {
            let r = rpc("set_autostart", json!({ "enabled": on }));
            let ok = r["enabled"].as_bool().unwrap_or(false) == on;
            if ok {
                auto_state_rc.set_text(if on { "已启用" } else { "已关闭" });
            } else {
                auto_state_rc.set_text("设置失败");
                sw.set_active(!on);
            }
            Propagation::Proceed
        });
        auto_row.append(&auto_label);
        auto_row.append(&auto_state);
        auto_row.append(&auto_switch);
        sys_box.append(&auto_row);

        let theme_row = Box::new(Orientation::Horizontal, 6);
        for (name, theme) in [("清新蓝", "fresh-blue"), ("赛博黄", "cyber-yellow"), ("氛围紫", "vibe-purple")] {
            let b = Button::with_label(name);
            let t = theme.to_string();
            b.connect_clicked(move |_| { rpc("set_theme", json!({ "theme": t })); });
            theme_row.append(&b);
        }
        sys_box.append(&Label::new(Some("主题")));
        sys_box.append(&theme_row);
        grid.attach(&titled_frame("系统设置", &sys_box), 0, 3, 2, 1);

        root.append(&grid);

        // ---- 底部：中途安全退出按钮 ----
        let footer = Box::new(Orientation::Horizontal, 8);
        let hint = Label::new(Some("退出将把风扇/功耗交还硬件固件自动控制"));
        hint.set_xalign(0.0);
        footer.append(&hint);
        let hide_btn = Button::with_label("仅隐藏面板");
        let app_hide = app.clone();
        hide_btn.connect_clicked(move |_| app_hide.quit());
        footer.append(&hide_btn);
        let quit_btn = Button::with_label("退出程序并交还控制权");
        quit_btn.add_css_class("quit-btn");
        let win_rc = win.clone();
        let app_rc = app.clone();
        quit_btn.connect_clicked(move |_| {
            // 先请求 daemon 执行完整 fail-safe 恢复并退出，再关闭界面
            rpc("quit", json!({}));
            show_toast(&win_rc, "已请求安全退出：风扇恢复固件自动控制，守护进程即将停止。");
            app_rc.quit();
        });
        footer.append(&quit_btn);
        root.append(&footer);

        // 2s 定时刷新实时监控
        let st = status_rc.clone();
        timeout_add_local(Duration::from_secs(2), move || {
            let s = rpc("get_status", json!({}));
            // 连不上 daemon 时明确显示原因，避免只显示一排 "--" 难以诊断
            if let Some(e) = s["error"].as_str() {
                st.set_text(&format!("daemon 未连接：{e}"));
                return ControlFlow::Continue;
            }
            let temp = s["cpu_temp_c"].as_u64().map(|v| format!("{v}°C")).unwrap_or("--".into());
            let power = s["apu_power_mw"].as_u64().map(|v| format!("{}W", v / 1000)).unwrap_or("--".into());
            let rpm = match s["fan_rpm"].as_u64() {
                Some(v) => format!("{v} RPM"),
                // 该机型内核驱动不支持、EC 寄存器未确认时，风扇由固件自动控制，
                // 明确标注原因，避免 "--" 被误认为程序故障。
                None if s["fan_rpm_source"].as_str() == Some("firmware") => "固件自动".into(),
                None => "--".into(),
            };
            let tdp = s["tdp_setpoint_mw"].as_u64().map(|v| format!("{}W", v / 1000)).unwrap_or("--".into());
            let src = s["power_source"].as_str().unwrap_or("-");
            st.set_text(&format!("CPU {temp}  ·  APU {power}  ·  TDP {tdp}  ·  风扇 {rpm}  ·  供电 {src}"));
            ControlFlow::Continue
        });

        win.set_child(Some(&root));
        win.present();
    });
    app.run();
    Ok(())
}
