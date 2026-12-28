//! 运行时系统状态变更追踪与精确恢复。
//!
//! 设计目标：**GPDTool 退出后，操作系统与其他应用的状态必须与启动前一致**。
//!
//! 原则：
//! 1. 任何对「非本程序私有路径」的写入，都必须在写入前记录修改前的原值；
//!    读不到原值时拒绝写入（宁可功能降级，也不做不可恢复的更改）。
//! 2. 退出时按逆序还原到原值，而不是还原到某个「默认值」——
//!    默认值可能正是其他应用或用户此前设定的值。
//! 3. **恢复前校验当前值是否仍等于本程序最后写入的值**；若已被用户或
//!    其他应用改动，则跳过恢复，绝不覆盖外部更改。
//! 4. 只处理本程序确实改过的目标；绝不扫描、批量重置或清理无关文件；
//!    只还原文件内容/值，不删除目录、不卸载软件、不停止其他服务。
//!
//! 硬件控制类写入（风扇 PWM、TDP/SMU、EC 手动位）不在此追踪，
//! 由 `safety::restore_once` 统一交还固件自动控制，语义不同。

use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// 单条可还原的变更
#[derive(Debug, Clone)]
pub enum RestoreAction {
    /// 记录过原值的一次文件写入（sysfs 或用户配置文件）
    TrackedWrite { path: String, original: String, written: String },
    /// 修改前该文件不存在，且是本程序创建的 → 退出时删除该文件（不删父目录）
    RemoveFile { path: String, written: String },
    /// 恢复音量到原值
    Volume { original: u8, written: u8 },
    /// 恢复刷新率到原模式（best-effort）
    RefreshRate { connector: String, original_mode: String },
    /// 解冻被本程序 SIGSTOP 的进程
    Unfreeze { pid: u32 },
    /// 仅供审计展示，不自动还原
    NoteOnly { what: String },
}

impl RestoreAction {
    pub fn describe(&self) -> String {
        match self {
            Self::TrackedWrite { path, original, .. } =>
                format!("系统设置 {path} 原值={original:?}"),
            Self::RemoveFile { path, .. } =>
                format!("程序创建的文件 {path}（退出时删除）"),
            Self::Volume { original, .. } => format!("系统音量 原值={original}%"),
            Self::RefreshRate { connector, original_mode } =>
                format!("显示器 {connector} 原模式={original_mode}"),
            Self::Unfreeze { pid } => format!("进程 {pid} 需在退出时解冻"),
            Self::NoteOnly { what } => format!("[仅审计] {what}"),
        }
    }
    fn key(&self) -> String {
        match self {
            Self::TrackedWrite { path, .. } | Self::RemoveFile { path, .. } => format!("path:{path}"),
            Self::Volume { .. } => "volume".into(),
            Self::RefreshRate { connector, .. } => format!("refresh:{connector}"),
            Self::Unfreeze { pid } => format!("freeze:{pid}"),
            Self::NoteOnly { what } => format!("note:{what}"),
        }
    }
}

#[derive(Debug, Default)]
pub struct ChangeTracker {
    actions: Vec<RestoreAction>,
}

static TRACKER: OnceLock<Mutex<ChangeTracker>> = OnceLock::new();

fn with<R>(f: impl FnOnce(&mut ChangeTracker) -> R) -> R {
    let m = TRACKER.get_or_init(|| Mutex::new(ChangeTracker::default()));
    // panic hook 中也可能调用；锁被污染时取回内部状态继续尽力恢复
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

/// 当前已记录的全部变更（供审计 / RPC 查询）
pub fn changes() -> Vec<String> {
    with(|t| t.actions.iter().map(RestoreAction::describe).collect())
}

/// 登记一条动作：同 key 仅在首次登记原值，之后只更新「最后写入值」
fn upsert(key: &str, make: impl FnOnce() -> RestoreAction, written: &str) {
    with(|t| {
        if let Some(a) = t.actions.iter_mut().find(|a| a.key() == key) {
            match a {
                RestoreAction::TrackedWrite { written: w, .. }
                | RestoreAction::RemoveFile { written: w, .. } => *w = written.to_string(),
                _ => {}
            }
        } else {
            t.actions.push(make());
        }
    });
}

/// 写入 sysfs/系统配置文件前记录原值。读不到原值则拒绝写入。
pub fn tracked_sysfs_write(path: &str, value: &str) -> io::Result<()> {
    let key = format!("path:{path}");
    let need = with(|t| !t.actions.iter().any(|a| a.key() == key));
    if need {
        let original = fs::read_to_string(path).map_err(|e| io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("拒绝写入 {path}：无法读取修改前原值（{e}），该更改将不可恢复"),
        ))?;
        upsert(&key, || RestoreAction::TrackedWrite {
            path: path.into(), original, written: value.into(),
        }, value);
    } else {
        upsert(&key, || unreachable!(), value);
    }
    fs::write(path, value)
}

/// 写入普通文件前记录原状态：存在则备份内容，不存在则标记退出时删除。
pub fn tracked_file_write(path: &Path, content: &str) -> io::Result<()> {
    let key = format!("path:{}", path.display());
    let need = with(|t| !t.actions.iter().any(|a| a.key() == key));
    if need {
        match fs::read_to_string(path) {
            Ok(original) => upsert(&key, || RestoreAction::TrackedWrite {
                path: path.display().to_string(), original, written: content.into(),
            }, content),
            Err(_) => upsert(&key, || RestoreAction::RemoveFile {
                path: path.display().to_string(), written: content.into(),
            }, content),
        }
    } else {
        upsert(&key, || unreachable!(), content);
    }
    fs::write(path, content)
}

/// 立即还原某个文件并移除其追踪记录（用于「关闭 OSD」等即时撤销场景）。
/// 返回是否已处理；若文件已被外部改动则不覆盖。
pub fn restore_file(path: &Path) -> bool {
    let key = format!("path:{}", path.display());
    let act = with(|t| {
        let idx = t.actions.iter().position(|a| a.key() == key);
        idx.map(|i| t.actions.remove(i))
    });
    let Some(act) = act else { return false; };
    let (good, _) = apply(&act);
    if !good { with(|t| t.actions.push(act)); }
    good
}

/// 记录一条自定义可还原动作（同 key 只记一次）
pub fn record_once(key: &str, action: RestoreAction) {
    with(|t| {
        if !t.actions.iter().any(|a| a.key() == key) {
            t.actions.push(action);
        }
    });
}

/// 记录/更新音量变更（保留首次原值，更新最后写入值）
pub fn record_volume(original: u8, written: u8) {
    with(|t| {
        if let Some(a) = t.actions.iter_mut().find(|a| a.key() == "volume") {
            if let RestoreAction::Volume { written: w, .. } = a { *w = written; }
        } else {
            t.actions.push(RestoreAction::Volume { original, written });
        }
    });
}

/// 移除一条自定义动作（例如进程已被手动解冻）
pub fn forget(key: &str) {
    with(|t| {
        if let Some(i) = t.actions.iter().position(|a| a.key() == key) {
            t.actions.remove(i);
        }
    });
}

/// 记录一条仅审计、不自动还原的说明
pub fn note(what: impl Into<String>) {
    with(|t| t.actions.push(RestoreAction::NoteOnly { what: what.into() }));
}

/// 逆序还原全部变更。可在 panic hook / Drop 中安全调用，不会 panic。
/// 返回 (成功数, 跳过或失败项描述列表)。
pub fn restore_all() -> (usize, Vec<String>) {
    let actions = with(|t| std::mem::take(&mut t.actions));
    let mut ok = 0usize;
    let mut issues = Vec::new();
    for act in actions.into_iter().rev() {
        match apply(&act) {
            (true, _) => ok += 1,
            (false, why) => issues.push(format!("{}（{}）", act.describe(), why)),
        }
    }
    (ok, issues)
}

fn apply(act: &RestoreAction) -> (bool, String) {
    // 恢复前校验：若当前值已不是本程序写入的值，说明被用户/其他应用改过，跳过
    if let RestoreAction::TrackedWrite { path, written, .. }
        | RestoreAction::RemoveFile { path, written, .. } = act
    {
        match fs::read_to_string(path) {
            Ok(cur) if cur == *written => {}
            Ok(_) => return (false, "文件已被外部改动，跳过还原以免覆盖".into()),
            Err(_) => {} // 文件已不存在，RemoveFile 场景正常
        }
    }
    match act {
        RestoreAction::TrackedWrite { path, original, .. } => match fs::write(path, original) {
            Ok(()) => (true, String::new()),
            Err(e) => (false, e.to_string()),
        },
        RestoreAction::RemoveFile { path, .. } => match fs::remove_file(path) {
            Ok(()) => (true, String::new()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (true, String::new()),
            Err(e) => (false, e.to_string()),
        },
        RestoreAction::Volume { original, written } => {
            // 仅当当前音量仍等于程序设定值时才还原
            if let Some(cur) = current_volume() {
                if cur != *written {
                    return (false, "音量已被外部改动，跳过还原以免覆盖".into());
                }
            }
            match std::process::Command::new("wpctl")
                .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &format!("{original}%")])
                .output()
            {
                Ok(o) if o.status.success() => (true, String::new()),
                Ok(o) => (false, String::from_utf8_lossy(&o.stderr).trim().to_string()),
                Err(e) => (false, e.to_string()),
            }
        }
        RestoreAction::RefreshRate { connector, original_mode } => {
            match std::process::Command::new("wlr-randr")
                .args(["--output", connector, "--mode", original_mode]).output()
            {
                Ok(o) if o.status.success() => (true, String::new()),
                Ok(o) => (false, String::from_utf8_lossy(&o.stderr).trim().to_string()),
                Err(e) => (false, e.to_string()),
            }
        }
        RestoreAction::Unfreeze { pid } => {
            match std::process::Command::new("kill")
                .args(["-s", "CONT", &pid.to_string()]).output()
            {
                Ok(o) if o.status.success() => (true, String::new()),
                Ok(_) => (true, String::new()), // 进程已退出，无需解冻
                Err(e) => (false, e.to_string()),
            }
        }
        RestoreAction::NoteOnly { .. } => (true, String::new()),
    }
}

fn current_volume() -> Option<u8> {
    let out = std::process::Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"]).output().ok()?;
    if !out.status.success() { return None; }
    let s = String::from_utf8_lossy(&out.stdout);
    s.split_whitespace().find(|x| x.ends_with('%'))?
        .trim_end_matches('%').parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    // 全局单例，故用单个测试函数串行覆盖全部语义
    #[test]
    fn tracked_writes_restore_only_when_not_touched_externally() {
        let dir = std::env::temp_dir().join(format!("gpdtool-tracker-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);

        // 1) 已存在的用户/其他应用文件：记录原值后覆盖
        let user_file: PathBuf = dir.join("existing.conf");
        fs::write(&user_file, "user-original").unwrap();
        tracked_file_write(&user_file, "gpdtool-value").unwrap();
        assert_eq!(fs::read_to_string(&user_file).unwrap(), "gpdtool-value");
        assert_eq!(changes().len(), 1);

        // 2) 外部改动后，恢复必须跳过，绝不覆盖
        fs::write(&user_file, "other-app-value").unwrap();
        let (ok, issues) = restore_all();
        assert_eq!(ok, 0);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].contains("外部改动"));
        assert_eq!(fs::read_to_string(&user_file).unwrap(), "other-app-value");

        // 3) 未被外部改动时，精确还原到最初原值
        fs::write(&user_file, "user-original").unwrap();
        tracked_file_write(&user_file, "gpdtool-value").unwrap();
        tracked_file_write(&user_file, "gpdtool-value-2").unwrap();
        let (ok, issues) = restore_all();
        assert_eq!(ok, 1, "issues={issues:?}");
        assert_eq!(fs::read_to_string(&user_file).unwrap(), "user-original");

        // 4) 本程序新建的文件，退出时删除（不删父目录）
        let new_file: PathBuf = dir.join("created.conf");
        tracked_file_write(&new_file, "created-by-gpdtool").unwrap();
        assert!(new_file.exists());
        let (ok, issues) = restore_all();
        assert_eq!(ok, 1, "issues={issues:?}");
        assert!(!new_file.exists());
        assert!(dir.exists(), "父目录不应被删除");

        // 5) sysfs 写入读不到原值时必须拒绝
        let missing = dir.join("missing-sysfs-file");
        assert!(tracked_sysfs_write(&missing.to_string_lossy(), "1").is_err());
        assert!(!missing.exists());
        let _ = restore_all();

        // 6) 立即还原单个文件并移除追踪记录
        fs::write(&user_file, "user-original").unwrap();
        tracked_file_write(&user_file, "gpdtool-value").unwrap();
        assert!(restore_file(&user_file));
        assert_eq!(fs::read_to_string(&user_file).unwrap(), "user-original");
        assert!(changes().is_empty());
        assert!(!restore_file(&user_file), "未追踪的文件不应被触碰");

        let _ = fs::remove_dir_all(&dir);
    }
}
