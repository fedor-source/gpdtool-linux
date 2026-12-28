//! 固件控制权交还（fail-safe）机制。
//!
//! 设计目标：无论 daemon 以何种方式终止——
//!   - 正常退出（quit RPC / 关闭）
//!   - SIGTERM / SIGINT（systemctl stop、Ctrl+C）
//!   - panic（Rust 运行时崩溃）
//!   - 被 OOM killer 以外原因异常中止
//! 都必须在交还控制权前把风扇恢复为 EC 固件自动控制、TDP 恢复安全档、
//! 清理运行时标记，避免掌机因风扇停转或异常功耗而过热损坏。
//!
//! 三重防线：
//!   1. 本模块 panic hook + Drop 守卫（进程内，覆盖 panic 与正常/信号退出）
//!   2. systemd `ExecStopPost`（进程外，覆盖 SIGKILL / 进程彻底失联）
//!   3. `restore_firmware_control` 幂等，重复调用安全无副作用
//!
//! 退出时按两个阶段恢复，顺序不可颠倒：
//!   A. `tracker::restore_all()` —— 精确还原本程序对系统/其他应用状态的全部更改
//!      （亮度、音量、充电上限、CPU 频率/Boost、MangoHud 配置、刷新率、被冻结的进程）
//!   B. `restore_firmware_control()` —— 把风扇与 TDP 交还 EC/SMU 固件自动控制

use crate::{backends, tracker};
use gpdtool_core::hardware::HardwareConfig;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

static RESTORED: AtomicBool = AtomicBool::new(false);

/// 幂等恢复：无论被 panic hook、Drop、quit 处理函数调用多少次，只执行一次实际写操作。
pub fn restore_once(cfg: &HardwareConfig) {
    if RESTORED.swap(true, Ordering::SeqCst) {
        return;
    }
    eprintln!("[gpdtool] 正在还原系统状态并交还固件控制权…");
    // A. 还原对操作系统与其他应用的更改（含解冻进程、恢复用户配置文件）
    let (n, issues) = tracker::restore_all();
    if n > 0 { eprintln!("[gpdtool] 已还原 {n} 项系统状态"); }
    for i in &issues { eprintln!("[gpdtool] 还原跳过/失败: {i}"); }
    // B. 交还硬件控制权
    backends::restore_firmware_control(cfg);
}

/// 注册 panic hook：panic 时立即同步恢复固件控制权，然后保留默认回溯输出。
pub fn install_panic_hook(cfg: Arc<HardwareConfig>) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        eprintln!("[gpdtool] 检测到 panic，启动紧急恢复");
        restore_once(&cfg);
        prev(info);
    }));
}

/// RAII 守卫：持有硬件配置的引用，任何离开作用域（含信号退出与 unwind）都会触发恢复。
pub struct SafetyGuard {
    cfg: Arc<HardwareConfig>,
}

impl SafetyGuard {
    pub fn new(cfg: Arc<HardwareConfig>) -> Self {
        Self { cfg }
    }
}

impl Drop for SafetyGuard {
    fn drop(&mut self) {
        restore_once(&self.cfg);
    }
}
