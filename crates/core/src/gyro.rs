//! 陀螺仪信号滤波与模拟输出（对齐 MotionAssistant / GPDTool v1.70）。
//!
//! 数据源：BMI260 IIO (`/sys/bus/iio/devices/iio:device0/in_anglvel_{x,y,z}_raw`)
//! 滤波：One Euro Filter（自适应低通，静止更稳、快速转向更灵敏）
//! 输出：鼠标相对位移 / Xbox 左摇杆 / Xbox 右摇杆 / PS4 原生陀螺仪

use crate::hardware::ImuConfig;
use crate::profile::GyroMode;
use serde::{Deserialize, Serialize};

/// 1€ 滤波器的低通环节
#[derive(Debug, Clone, Default)]
pub struct LowPass {
    prev: Option<f64>,
}

impl LowPass {
    pub fn filter(&mut self, value: f64, alpha: f64) -> f64 {
        let out = match self.prev {
            None => value,
            Some(p) => alpha * value + (1.0 - alpha) * p,
        };
        self.prev = Some(out);
        out
    }
    pub fn reset(&mut self) { self.prev = None; }
}

#[derive(Debug, Clone)]
pub struct OneEuroFilter {
    min_cutoff: f64,
    beta: f64,
    d_cutoff: f64,
    x: LowPass,
    dx: LowPass,
    last_time: Option<f64>,
}

impl OneEuroFilter {
    pub fn new(min_cutoff: f32, beta: f32) -> Self {
        Self {
            min_cutoff: min_cutoff as f64,
            beta: beta as f64,
            d_cutoff: 1.0,
            x: LowPass::default(),
            dx: LowPass::default(),
            last_time: None,
        }
    }

    pub fn filter(&mut self, value: f64, timestamp_s: f64) -> f64 {
        let dt = match self.last_time {
            Some(t) => (timestamp_s - t).max(1e-4).min(0.1),
            None => 1.0 / 100.0,
        };
        self.last_time = Some(timestamp_s);
        let alpha_d = alpha(dt, self.d_cutoff);
        let edx = self.dx.filter((value - self.x.prev.unwrap_or(value)) / dt, alpha_d);
        let cutoff = self.min_cutoff + self.beta * edx.abs();
        self.x.filter(value, alpha(dt, cutoff))
    }

    pub fn reset(&mut self) {
        self.x.reset();
        self.dx.reset();
        self.last_time = None;
    }
}

fn alpha(dt: f64, cutoff: f64) -> f64 {
    let tau = 1.0 / (2.0 * std::f64::consts::PI * cutoff);
    1.0 / (1.0 + tau / dt)
}

/// 三轴滤波与坐标映射
#[derive(Debug, Clone)]
pub struct GyroPipeline {
    filters: [OneEuroFilter; 3],
    config: ImuConfig,
    invert: [bool; 3],
    sensitivity: f32,
    mode: GyroMode,
    active: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct GyroOutput {
    /// 鼠标相对位移 (counts) 或摇杆值 (-32768..=32767)
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub active: bool,
    pub mode: GyroMode,
}

impl GyroPipeline {
    pub fn new(config: ImuConfig, min_cutoff: f32, beta: f32, sensitivity: f32,
               invert: [bool; 3], mode: GyroMode) -> Self {
        Self {
            filters: [
                OneEuroFilter::new(min_cutoff, beta),
                OneEuroFilter::new(min_cutoff, beta),
                OneEuroFilter::new(min_cutoff, beta),
            ],
            config,
            invert,
            sensitivity,
            mode,
            active: false,
        }
    }

    pub fn set_active(&mut self, active: bool) {
        if active != self.active {
            for f in &mut self.filters { f.reset(); }
            self.active = active;
        }
    }

    /// 输入为 BMI260 三轴角速度原始值（rad/s 或 IIO 缩放后的值），输出映射后的模拟量
    pub fn process(&mut self, raw: [f64; 3], timestamp_s: f64) -> GyroOutput {
        if !self.active {
            return GyroOutput { x: 0.0, y: 0.0, z: 0.0, active: false, mode: self.mode };
        }
        let mut mapped = [0.0f64; 3];
        for out_axis in 0..3 {
            let src = self.config.axis_source[out_axis];
            let v = raw[src.channel] * self.config.default_scale as f64;
            let filtered = self.filters[out_axis].filter(v, timestamp_s);
            let sign = if src.invert ^ self.invert[out_axis] { -1.0 } else { 1.0 };
            mapped[out_axis] = filtered * sign * self.sensitivity as f64;
        }
        let (x, y, z) = match self.mode {
            // 鼠标：绕 Y 轴转 → 水平移动，绕 X 轴转 → 垂直移动
            GyroMode::Mouse => (mapped[1] * 2.0, -mapped[0] * 2.0, 0.0),
            // 右摇杆默认 Yaw（FPS）：绕 Z 轴 → 水平，绕 X 轴 → 垂直
            GyroMode::XboxRightStick => (mapped[2] * 1200.0, mapped[0] * 1200.0, 0.0),
            // 左摇杆默认 Roll（赛车）：绕 X 轴 → 转向
            GyroMode::XboxLeftStick => (mapped[0] * 1200.0, mapped[1] * 1200.0, 0.0),
            // PS4 原生：直接输出三轴角速度（uhid 报告）
            GyroMode::Ps4Native => (mapped[0], mapped[1], mapped[2]),
        };
        GyroOutput { x, y, z, active: true, mode: self.mode }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filter_converges_on_static_input() {
        let mut f = OneEuroFilter::new(1.0, 0.05);
        let mut last = 0.0;
        for i in 1..=100 {
            last = f.filter(3.0, i as f64 * 0.01);
        }
        assert!((last - 3.0).abs() < 0.05);
    }
    #[test]
    fn inactive_pipeline_returns_zero() {
        let cfg = ImuConfig {
            iio_name: "bmi260".into(),
            axis_source: [
                crate::hardware::AxisSource { channel: 0, invert: false },
                crate::hardware::AxisSource { channel: 1, invert: false },
                crate::hardware::AxisSource { channel: 2, invert: false },
            ],
            default_scale: 1.0,
        };
        let mut p = GyroPipeline::new(cfg, 1.0, 0.05, 1.0, [false; 3], GyroMode::Mouse);
        let o = p.process([1.0, 2.0, 3.0], 1.0);
        assert_eq!(o.x, 0.0);
        assert!(!o.active);
    }
}
