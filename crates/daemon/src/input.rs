//! 输入模拟：BMI260 IIO 采样 + 激活判定 + uhid 虚拟手柄传输。
//!
//! 参照 GPDTool v1.70 / MotionAssistant：
//! - 数据源：BMI260 (`/sys/bus/iio/devices/iio:device0`)
//! - 滤波：One Euro Filter（见 gpdtool-core::gyro）
//! - 激活：按住 LT（开镜激活）/ 常开
//! - 输出：鼠标相对位移（uinput）/ Xbox 左右摇杆 / PS4 原生陀螺仪（uhid）
//!

#![allow(dead_code)] // 预留的虚拟手柄管理接口（destroy/fd/output_for_mode 等）

//! 注意：uhid 的 HID 描述符需与 DualSense / Switch Pro 严格一致，
//! 生产环境建议复用 Handheld Daemon (hhd) 已验证的报告描述符；
//! 本模块提供传输层与报告组装框架，描述符以常量形式集中定义便于校准。

use anyhow::{Context, Result};
use gpdtool_core::gyro::{GyroOutput, GyroPipeline};
use gpdtool_core::hardware::ImuConfig;
use gpdtool_core::profile::{GyroMode, GyroSettings};
use std::fs;
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::time::{SystemTime, UNIX_EPOCH};

const IIO_BASE: &str = "/sys/bus/iio/devices/iio:device0";

fn iio_read(name: &str) -> Option<f64> {
    fs::read_to_string(format!("{IIO_BASE}/{name}")).ok()?.trim().parse().ok()
}

/// 从 BMI260 读取三轴角速度（已乘 IIO scale，单位 rad/s）
pub fn read_anglvel() -> Option<[f64; 3]> {
    let scale = iio_read("in_anglvel_scale").unwrap_or(1.0);
    Some([
        iio_read("in_anglvel_x_raw")? * scale,
        iio_read("in_anglvel_y_raw")? * scale,
        iio_read("in_anglvel_z_raw")? * scale,
    ])
}

fn now_s() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}

pub struct GyroController {
    pipeline: GyroPipeline,
    settings: GyroSettings,
    activated: bool,
}

impl GyroController {
    pub fn new(imu: ImuConfig, settings: GyroSettings) -> Self {
        let pipeline = GyroPipeline::new(
            imu, settings.min_cutoff, settings.beta, settings.sensitivity,
            settings.axis_invert, settings.mode,
        );
        Self { pipeline, settings, activated: false }
    }

    /// 根据 LT 激活状态与总开关更新管线
    pub fn set_trigger(&mut self, trigger_pressed: bool) {
        let active = self.settings.enabled && trigger_pressed;
        self.pipeline.set_active(active);
        self.activated = active;
    }

    pub fn update_settings(&mut self, settings: GyroSettings) {
        self.settings = settings;
    }

    pub fn sample(&mut self) -> Option<GyroOutput> {
        let raw = read_anglvel()?;
        Some(self.pipeline.process(raw, now_s()))
    }

    pub fn activated(&self) -> bool { self.activated }
}

/// uhid 常量（linux/uhid.h）
const UHID_CREATE2: u8 = 0x10;
const UHID_INPUT2: u8 = 0x11;
const UHID_DESTROY: u8 = 0x09;

#[repr(C)]
#[derive(Clone, Copy)]
struct UhidCreate2 {
    name: [u8; 128],
    phys: [u8; 128],
    uniq: [u8; 128],
    bus: u16,
    vendor: u32,
    product: u32,
    version: u32,
    country: u32,
    rd_size: u32,
    rd_data: [u8; 4096],
}

/// 虚拟 DualSense HID 描述符占位（USB 报告，需按 hhd 已验证版本校准）。
/// 真实部署时请替换为完整的 DualSense 报告描述符。
const DUALSENSE_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x01,
    0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xFF, 0x00,
    0x75, 0x08, 0x95, 0x02, 0x81, 0x02, 0xC0,
];

pub struct UhidVirtualPad {
    file: fs::File,
}

impl UhidVirtualPad {
    pub fn create(name: &str) -> Result<Self> {
        let mut file = fs::OpenOptions::new()
            .read(true).write(true)
            .open("/dev/uhid")
            .context("无法打开 /dev/uhid（需要内核 uhid 模块与 root 权限）")?;
        let mut create = UhidCreate2 {
            name: [0; 128], phys: [0; 128], uniq: [0; 128],
            bus: 0x03, // BUS_USB
            vendor: 0x054C, product: 0x0CE6, version: 0x0100,
            country: 0, rd_size: DUALSENSE_REPORT_DESCRIPTOR.len() as u32,
            rd_data: [0; 4096],
        };
        create.name[..name.len().min(128)].copy_from_slice(&name.as_bytes()[..name.len().min(128)]);
        create.rd_data[..DUALSENSE_REPORT_DESCRIPTOR.len()].copy_from_slice(DUALSENSE_REPORT_DESCRIPTOR);
        let bytes = unsafe {
            std::slice::from_raw_parts(&create as *const _ as *const u8, std::mem::size_of::<UhidCreate2>())
        };
        let mut packet = Vec::with_capacity(bytes.len() + 1);
        packet.push(UHID_CREATE2);
        packet.extend_from_slice(bytes);
        file.write_all(&packet)?;
        Ok(Self { file })
    }

    /// 发送输入报告（report_id + payload）
    pub fn send_report(&mut self, report: &[u8]) -> Result<()> {
        let mut packet = Vec::with_capacity(report.len() + 3);
        packet.push(UHID_INPUT2);
        packet.extend_from_slice(&(report.len() as u16).to_le_bytes());
        packet.extend_from_slice(report);
        self.file.write_all(&packet)?;
        Ok(())
    }

    /// 将陀螺仪三轴数据编码为 DualSense 输入报告片段（待与完整报告布局对齐）
    pub fn send_gyro(&mut self, out: &GyroOutput) -> Result<()> {
        let x = (out.x.clamp(-32768.0, 32767.0) as i16).to_le_bytes();
        let y = (out.y.clamp(-32768.0, 32767.0) as i16).to_le_bytes();
        let z = (out.z.clamp(-32768.0, 32767.0) as i16).to_le_bytes();
        let report = [0x01, x[0], x[1], y[0], y[1], z[0], z[1]];
        self.send_report(&report)
    }

    pub fn destroy(&mut self) -> Result<()> {
        self.file.write_all(&[UHID_DESTROY])?;
        Ok(())
    }

    pub fn fd(&self) -> i32 { self.file.as_raw_fd() }
}

/// 根据模式输出模拟量：鼠标模式走 uinput 相对移动，摇杆/PS4 走 uhid
pub fn output_for_mode(out: &GyroOutput) -> Option<(i32, i32)> {
    match out.mode {
        GyroMode::Mouse => Some((out.x.round() as i32, out.y.round() as i32)),
        GyroMode::XboxLeftStick | GyroMode::XboxRightStick | GyroMode::Ps4Native => None,
    }
}
