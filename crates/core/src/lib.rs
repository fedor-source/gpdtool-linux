//! GPDTool Linux · 核心库
//! 硬件抽象、用户档位、策略引擎、陀螺仪滤波与 IPC 协议。

pub mod ec;
pub mod gyro;
pub mod hardware;
pub mod ipc;
pub mod policy;
pub mod profile;

pub use hardware::HardwareConfig;
pub use profile::ProfileConfig;
