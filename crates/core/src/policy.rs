//! 策略引擎：风扇曲线插值、TDP 守护重应用、安全边界。

use crate::profile::{FanCurvePoint, FanSettings, PowerSource, TdpProfile};

/// 在温度-占空比曲线上线性插值
pub fn interpolate_curve(curve: &[FanCurvePoint], temp_c: u32) -> u8 {
    if curve.is_empty() { return 255; } // 安全默认：全速
    if temp_c <= curve[0].temp_c { return curve[0].duty; }
    for w in curve.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if temp_c <= b.temp_c {
            let span = b.temp_c.saturating_sub(a.temp_c).max(1) as f64;
            let t = (temp_c.saturating_sub(a.temp_c) as f64) / span;
            return (a.duty as f64 + t * (b.duty as f64 - a.duty as f64)).round() as u8;
        }
    }
    curve.last().unwrap().duty
}

pub fn fan_duty_for_temp(settings: &FanSettings, temp_c: u32) -> Option<u8> {
    match settings.mode {
        crate::profile::FanMode::Auto => None, // 交给 EC 固件自动控制
        crate::profile::FanMode::Silent => Some(interpolate_curve(&settings.silent_curve, temp_c)),
        crate::profile::FanMode::Balance => Some(interpolate_curve(&settings.balance_curve, temp_c)),
        crate::profile::FanMode::Custom => Some(interpolate_curve(&settings.custom_curve, temp_c)),
        crate::profile::FanMode::Turbo => Some(255),
    }
}

/// 将 TDP 限制到硬件与电源允许的安全范围
pub fn clamp_tdp(tdp: &TdpProfile, source: PowerSource, min_mw: u32, max_ac_mw: u32, max_bat_mw: u32, tctl_max: u32) -> TdpProfile {
    let max_mw = match source { PowerSource::Ac => max_ac_mw, PowerSource::Battery => max_bat_mw };
    let stapm = tdp.stapm_mw.clamp(min_mw, max_mw);
    let fast = (stapm + 1000).clamp(min_mw, max_mw + 1000);
    TdpProfile {
        stapm_mw: stapm,
        fast_mw: fast,
        slow_mw: stapm,
        tctl_temp_c: tdp.tctl_temp_c.min(tctl_max),
        ..tdp.clone()
    }
}

/// 30 秒守护：若当前 STAPM 明显低于设定值（异常衰减），返回需要重应用的 TDP
pub fn needs_tdp_reapply(setpoint_mw: u32, measured_mw: u32, tolerance_mw: u32) -> bool {
    measured_mw + tolerance_mw < setpoint_mw
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::FanMode;
    #[test]
    fn curve_interpolates() {
        let c = vec![FanCurvePoint{temp_c:40,duty:0}, FanCurvePoint{temp_c:80,duty:200}];
        assert_eq!(interpolate_curve(&c, 40), 0);
        assert_eq!(interpolate_curve(&c, 60), 100);
        assert_eq!(interpolate_curve(&c, 90), 200);
    }
    #[test]
    fn auto_mode_returns_none() {
        let s = FanSettings { mode: FanMode::Auto, silent_curve: vec![], balance_curve: vec![],
            custom_curve: vec![], curve_delay_s: 3, external_fan_enabled: false, external_fan_duty: 180 };
        assert_eq!(fan_duty_for_temp(&s, 70), None);
    }
    #[test]
    fn tdp_clamped_by_power_source() {
        let p = TdpProfile::from_pl1(100_000, 100, true);
        let c = clamp_tdp(&p, PowerSource::Battery, 15_000, 110_000, 45_000, 95);
        assert_eq!(c.stapm_mw, 45_000);
        assert_eq!(c.tctl_temp_c, 95);
    }
}
