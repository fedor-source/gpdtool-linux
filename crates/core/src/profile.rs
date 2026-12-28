//! 用户配置与档位模型，对齐 GPDTool v1.72 全量功能。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerSource { Ac, Battery }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TdpSlot { Low, Mid, High, Custom }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FanMode { Auto, Silent, Balance, Turbo, Custom }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GyroMode { Mouse, XboxLeftStick, XboxRightStick, Ps4Native }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TdpProfile {
    /// PL1 / STAPM 持续功耗 (mW)
    pub stapm_mw: u32,
    /// PPT FAST (mW)；GPDTool 规则 PL2 = PL1 + 1000mW
    pub fast_mw: u32,
    /// PPT SLOW (mW)
    pub slow_mw: u32,
    pub tctl_temp_c: u32,
    pub cpu_boost: bool,
    /// CPU 频率上限 (MHz)，None 为不限制
    pub cpu_freq_max_mhz: Option<u32>,
    /// GPU 频率浮动优化
    pub gpu_float: bool,
    pub gpu_freq_max_mhz: Option<u32>,
}

impl TdpProfile {
    /// 按 GPDTool v1.60 规则由 PL1 推导 PL2 = PL1 + 1W
    pub fn from_pl1(pl1_mw: u32, tctl_temp_c: u32, boost: bool) -> Self {
        Self {
            stapm_mw: pl1_mw,
            fast_mw: pl1_mw + 1000,
            slow_mw: pl1_mw,
            tctl_temp_c,
            cpu_boost: boost,
            cpu_freq_max_mhz: None,
            gpu_float: false,
            gpu_freq_max_mhz: None,
        }
    }
}

/// 风扇温度-占空比曲线点 (温度 °C, PWM 0..=255)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FanCurvePoint {
    pub temp_c: u32,
    pub duty: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FanSettings {
    pub mode: FanMode,
    /// 静音/均衡曲线（对应 gpd-advanced 插件的 fan-custom-curve）
    pub silent_curve: Vec<FanCurvePoint>,
    pub balance_curve: Vec<FanCurvePoint>,
    pub custom_curve: Vec<FanCurvePoint>,
    /// 曲线延时参数（秒），防止风扇频繁抖动
    pub curve_delay_s: u32,
    /// MAX3 外接风扇模块开关
    pub external_fan_enabled: bool,
    pub external_fan_duty: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GyroSettings {
    pub enabled: bool,
    pub mode: GyroMode,
    pub virtual_controller: bool,
    /// 按住 LT 开镜激活陀螺仪；可切换为 LB / RT
    pub activate_button: String,
    pub sensitivity: f32,
    /// One Euro Filter 参数
    pub min_cutoff: f32,
    pub beta: f32,
    pub axis_invert: [bool; 3],
    /// 手柄震动强度：0=关 1=弱 2=强
    pub vibration_level: u8,
}

impl Default for GyroSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: GyroMode::XboxRightStick,
            virtual_controller: true,
            activate_button: "LT".into(),
            sensitivity: 1.0,
            min_cutoff: 1.0,
            beta: 0.05,
            axis_invert: [false; 3],
            vibration_level: 1,
        }
    }
}

/// 背键 4 步按键序列，每步含触发与延迟 (ms)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackKeyStep {
    pub button: String,
    pub press_ms: u32,
    pub delay_after_ms: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackKeyAction {
    pub trigger_mode: String, // "short" | "long" | "sequence"
    pub steps: Vec<BackKeyStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickActions {
    pub overlay_hotkey: String,        // 默认 Ctrl+Shift+F3
    pub volume_up: String,
    pub volume_down: String,
    pub brightness_up: String,
    pub brightness_down: String,
    pub tdp_up_1w: String,
    pub tdp_down_1w: String,
    pub tdp_up_5w: String,
    pub tdp_down_5w: String,
    pub fps_limit_delta_5: String,
    pub back_keys: BTreeMap<String, BackKeyAction>,
}

impl Default for QuickActions {
    fn default() -> Self {
        Self {
            overlay_hotkey: "KEY_F3+LCONTROL+LSHIFT".into(),
            volume_up: "KEY_VOLUMEUP".into(),
            volume_down: "KEY_VOLUMEDOWN".into(),
            brightness_up: "KEY_BRIGHTNESSUP".into(),
            brightness_down: "KEY_BRIGHTNESSDOWN".into(),
            tdp_up_1w: "".into(),
            tdp_down_1w: "".into(),
            tdp_up_5w: "".into(),
            tdp_down_5w: "".into(),
            fps_limit_delta_5: "".into(),
            back_keys: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileConfig {
    pub language: String,
    pub theme: String,
    pub autostart: bool,
    pub auto_update: bool,
    pub power_linkage: bool,
    /// CPU Turbo Boost 开关
    #[serde(default = "default_true")]
    pub cpu_boost: bool,
    /// 低/中/高档 PL1(mW)，按 AC/DC 区分
    pub tdp_slots_ac: TdpSlots,
    pub tdp_slots_battery: TdpSlots,
    pub active_slot: TdpSlot,
    pub fan: FanSettings,
    pub gyro: GyroSettings,
    pub quick_actions: QuickActions,
    pub fps_limit: Option<u32>,
    pub refresh_rate_hz: Option<u32>,
    pub charge_limit_percent: Option<u8>,
    pub game_freezer_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TdpSlots {
    pub low_mw: u32,
    pub mid_mw: u32,
    pub high_mw: u32,
}

impl Default for TdpSlots {
    fn default() -> Self {
        // WIN Max 3 参考档位：低 25W / 中 45W / 高 80W（电池档自动收敛）
        Self { low_mw: 25_000, mid_mw: 45_000, high_mw: 80_000 }
    }
}

fn default_true() -> bool { true }

impl Default for ProfileConfig {
    fn default() -> Self {
        let curve = vec![
            FanCurvePoint { temp_c: 40, duty: 0 },
            FanCurvePoint { temp_c: 55, duty: 70 },
            FanCurvePoint { temp_c: 70, duty: 130 },
            FanCurvePoint { temp_c: 85, duty: 210 },
            FanCurvePoint { temp_c: 95, duty: 255 },
        ];
        Self {
            language: "zh-CN".into(),
            theme: "fresh-blue".into(),
            autostart: true,
            auto_update: true,
            power_linkage: true,
            cpu_boost: true,
            tdp_slots_ac: TdpSlots::default(),
            tdp_slots_battery: TdpSlots { low_mw: 15_000, mid_mw: 25_000, high_mw: 35_000 },
            active_slot: TdpSlot::Mid,
            fan: FanSettings {
                mode: FanMode::Auto,
                silent_curve: curve.iter().map(|p| FanCurvePoint {
                    temp_c: p.temp_c,
                    duty: (p.duty as u32 * 70 / 100) as u8,
                }).collect(),
                balance_curve: curve.clone(),
                custom_curve: curve,
                curve_delay_s: 3,
                external_fan_enabled: false,
                external_fan_duty: 180,
            },
            gyro: GyroSettings::default(),
            quick_actions: QuickActions::default(),
            fps_limit: None,
            refresh_rate_hz: None,
            charge_limit_percent: None,
            game_freezer_enabled: true,
        }
    }
}

impl ProfileConfig {
    pub fn load(path: &Path) -> Result<Self, toml::de::Error> {
        match std::fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s),
            Err(_) => Ok(Self::default()),
        }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
        std::fs::write(path, toml::to_string_pretty(self)?)?;
        Ok(())
    }

    /// 解析当前电源与档位下的 TDP 档配置
    pub fn resolve_tdp(&self, source: PowerSource, pl1_override: Option<u32>) -> TdpProfile {
        let slots = match source { PowerSource::Ac => &self.tdp_slots_ac, PowerSource::Battery => &self.tdp_slots_battery };
        let pl1 = pl1_override.unwrap_or(match self.active_slot {
            TdpSlot::Low => slots.low_mw,
            TdpSlot::Mid => slots.mid_mw,
            TdpSlot::High => slots.high_mw,
            TdpSlot::Custom => slots.mid_mw,
        });
        TdpProfile::from_pl1(pl1, 90, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pl2_is_pl1_plus_one() {
        let p = TdpProfile::from_pl1(45_000, 90, true);
        assert_eq!(p.stapm_mw, 45_000);
        assert_eq!(p.fast_mw, 46_000);
    }
    #[test]
    fn ac_dc_linkage_differs() {
        let c = ProfileConfig::default();
        assert!(c.resolve_tdp(PowerSource::Ac, None).stapm_mw > c.resolve_tdp(PowerSource::Battery, None).stapm_mw);
    }
}
