//! 硬件描述与 EC 寄存器表。
//!
//! 数据来源：Linux 主线 `drivers/hwmon/gpd-fan.c`（Cryolitia PukNgae，6.18+）
//! 以及 GPD WIN Max 3 (G1638-01) 实机探测结果。
//!
//! 注意：EC 寄存器因机型/BIOS/EC 固件而异，未知项用 `Option` 表示，
//! 在实机探测确认前守护进程不会向未知寄存器写入，避免损坏硬件。

use serde::{Deserialize, Serialize};
use std::path::Path;

/// GPD EC 通过 x86 I/O 端口访问 ECRAM：
/// - addr_port 通常 0x4E（新版）或 0x2E（老版）
/// - data_port 通常 0x4F 或 0x2F
/// - 索引寄存器 0x10(低字节) / 0x11(高字节) / 0x12(数据)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EcPorts {
    pub addr_port: u16,
    pub data_port: u16,
}

impl Default for EcPorts {
    fn default() -> Self {
        Self { addr_port: 0x4E, data_port: 0x4F }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FanChannel {
    pub name: String,
    /// 16 位 ECRAM 偏移量，读取 2 字节大端 RPM
    pub rpm_read: Option<u16>,
    /// PWM 写入寄存器
    pub pwm_write: Option<u16>,
    /// 手动模式使能寄存器（某些机型与 pwm_write 相同；写入 0 恢复自动）
    pub manual_control_enable: Option<u16>,
    /// EC 内 PWM 上限（写到 pwm_write 的范围是 1..=pwm_max）
    pub pwm_max: u16,
    /// 读 RPM 前需要预置的寄存器（如 wm2 的 0x1841 = 0xB8）
    pub rpm_prewrite: Vec<(u16, u8)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChargeLimit {
    pub register: Option<u16>,
    pub min_percent: u8,
    pub max_percent: u8,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BackKeyConfig {
    pub register_base: Option<u16>,
    pub left_trigger_scancode: Option<u32>,
    pub right_trigger_scancode: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImuConfig {
    pub iio_name: String,
    /// 轴映射：输出轴 [X,Y,Z] 对应的源轴与符号
    pub axis_source: [AxisSource; 3],
    pub default_scale: f32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct AxisSource {
    pub channel: usize, // 0=x 1=y 2=z
    pub invert: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareConfig {
    pub product_name: String,
    pub cpu: String,
    pub ec_ports: EcPorts,
    /// 风扇通道：WIN Max 3 有 2 内置 + 可选 1 外置风扇模块
    pub fans: Vec<FanChannel>,
    pub charge_limit: ChargeLimit,
    pub back_keys: BackKeyConfig,
    pub imu: ImuConfig,
    /// SMU TDP 安全范围（mW）
    pub tdp_min_mw: u32,
    pub tdp_max_mw_ac: u32,
    pub tdp_max_mw_battery: u32,
    pub tctl_max_c: u32,
}

impl HardwareConfig {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let s = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&s)?)
    }

    /// 根据 DMI product_name 选择配置，未知机型返回 None（安全降级）
    pub fn for_dmi(product: &str) -> Option<Self> {
        match product.trim() {
            "G1638-01" | "G1638-01-L" => Some(Self::win_max_3()),
            "G1619-04" | "G1619-05" => Some(Self::win_max_2()),
            _ => None,
        }
    }

    /// GPD WIN Max 3 (G1638-01) 配置。
    /// 已确认：BMI260 (iio:device0, ACPI BMI0160)、amdgpu_bl1 背光、k10temp/amdgpu 传感器。
    /// 待实机探测：双风扇 + 外置风扇寄存器、充电上限寄存器、背键寄存器。
    pub fn win_max_3() -> Self {
        Self {
            product_name: "G1638-01 (GPD WIN Max 3)".into(),
            cpu: "AMD Ryzen AI Max+ 395 / 388 (Strix Halo)".into(),
            ec_ports: EcPorts::default(),
            // 加载 /etc/gpdtool/hardware.toml 失败时的降级安全配置：
            // 即使社区已确认 win5 布局（0x0478/0x0476 RPM、0x047A/0x047B PWM），
            // 降级路径仍一律留空，绝不向 EC 写入，保证异常情况下只有固件自控。
            fans: vec![
                FanChannel {
                    name: "fan1-internal".into(),
                    rpm_read: None,
                    pwm_write: None,
                    manual_control_enable: None,
                    pwm_max: 244,
                    rpm_prewrite: vec![],
                },
                FanChannel {
                    name: "fan2-internal".into(),
                    rpm_read: None,
                    pwm_write: None,
                    manual_control_enable: None,
                    pwm_max: 244,
                    rpm_prewrite: vec![],
                },
                FanChannel {
                    name: "fan3-external-module".into(),
                    rpm_read: None,
                    pwm_write: None,
                    manual_control_enable: None,
                    pwm_max: 244,
                    rpm_prewrite: vec![],
                },
            ],
            charge_limit: ChargeLimit { register: None, min_percent: 50, max_percent: 100 },
            back_keys: BackKeyConfig::default(),
            imu: ImuConfig {
                iio_name: "bmi260".into(),
                axis_source: [
                    AxisSource { channel: 0, invert: false },
                    AxisSource { channel: 1, invert: false },
                    AxisSource { channel: 2, invert: false },
                ],
                default_scale: 1.0,
            },
            tdp_min_mw: 15_000,
            tdp_max_mw_ac: 110_000,
            tdp_max_mw_battery: 45_000,
            tctl_max_c: 95,
        }
    }

    /// 已知机型 WIN Max 2 的寄存器（来自主线 gpd-fan.c），用于回归测试与参考
    pub fn win_max_2() -> Self {
        Self {
            product_name: "G1619-04/05 (GPD WIN Max 2)".into(),
            cpu: "AMD Ryzen 7 7840U / AI 9 HX 370".into(),
            ec_ports: EcPorts { addr_port: 0x4E, data_port: 0x4F },
            fans: vec![FanChannel {
                name: "fan1".into(),
                rpm_read: Some(0x0218),
                pwm_write: Some(0x1809),
                manual_control_enable: Some(0x0275),
                pwm_max: 184,
                rpm_prewrite: vec![(0x1841, 0xB8), (0x1842, 0xB8), (0x1843, 0xB8)],
            }],
            charge_limit: ChargeLimit { register: None, min_percent: 50, max_percent: 100 },
            back_keys: BackKeyConfig::default(),
            imu: ImuConfig {
                iio_name: "bmi260".into(),
                axis_source: [
                    AxisSource { channel: 0, invert: false },
                    AxisSource { channel: 1, invert: false },
                    AxisSource { channel: 2, invert: false },
                ],
                default_scale: 1.0,
            },
            tdp_min_mw: 5_000,
            tdp_max_mw_ac: 40_000,
            tdp_max_mw_battery: 28_000,
            tctl_max_c: 95,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 防止 TOML 顶层字段被误写进 [[表]] 内导致 daemon 启动时解析失败。
    #[test]
    fn bundled_hardware_toml_parses() {
        let text = include_str!("../../../config/hardware-g1638-01.toml");
        let cfg: HardwareConfig = toml::from_str(text).expect("内置硬件模板必须能被解析");
        assert_eq!(cfg.tdp_min_mw, 15_000);
        assert_eq!(cfg.tdp_max_mw_ac, 110_000);
        assert_eq!(cfg.tdp_max_mw_battery, 45_000);
        assert_eq!(cfg.fans.len(), 3);
        // 双风扇寄存器已由 LKML win5 patch 确认并经本机 EC 快照交叉验证
        assert_eq!(cfg.fans[0].rpm_read, Some(0x0478));
        assert_eq!(cfg.fans[0].pwm_write, Some(0x047A));
        assert_eq!(cfg.fans[0].manual_control_enable, Some(0x047A));
        assert_eq!(cfg.fans[1].rpm_read, Some(0x0476));
        assert_eq!(cfg.fans[1].pwm_write, Some(0x047B));
        assert_eq!(cfg.fans[1].manual_control_enable, Some(0x047B));
        assert_eq!(cfg.fans[0].pwm_max, 244);
        // 外置风扇 / 充电上限 / 背键仍未确认，必须留空以禁止写 EC
        assert!(cfg.fans[2].rpm_read.is_none() && cfg.fans[2].pwm_write.is_none());
        assert!(cfg.charge_limit.register.is_none());
        assert!(cfg.back_keys.register_base.is_none());
    }
}
