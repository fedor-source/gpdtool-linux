//! 守护进程与 UI/CLI 之间的本地 JSON-RPC 2.0 协议（Unix socket）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

pub const SOCKET_PATH: &str = "/run/gpdtool/daemon.sock";

/// 运行时目录：默认 /run/gpdtool，可用 GPDTOOL_RUNTIME_DIR 覆盖（便于测试/无 systemd 环境）
pub fn runtime_dir() -> PathBuf {
    std::path::PathBuf::from(
        std::env::var("GPDTOOL_RUNTIME_DIR").unwrap_or_else(|_| "/run/gpdtool".into()),
    )
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join("daemon.sock")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

impl RpcRequest {
    pub fn new(id: u64, method: &str, params: Value) -> Self {
        Self { jsonrpc: "2.0".into(), id, method: method.into(), params }
    }
}

pub fn ok(id: u64, result: Value) -> RpcResponse {
    RpcResponse { jsonrpc: "2.0".into(), id, result: Some(result), error: None }
}

pub fn err(id: u64, code: i32, msg: impl Into<String>) -> RpcResponse {
    RpcResponse { jsonrpc: "2.0".into(), id, result: None, error: Some(RpcError { code, message: msg.into() }) }
}

/// 连接重试窗口：`systemctl restart` 对 Type=simple 在 exec 成功即返回，
/// 而 daemon 仍需几十~几百毫秒才 bind socket；开机自启同理。
/// 仅对「socket 尚未出现 / 连接被拒」重试，权限错误等其他故障立即返回。
const CONNECT_RETRIES: usize = 8;
const CONNECT_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(150);

async fn connect_with_retry(socket: &Path) -> std::io::Result<UnixStream> {
    let mut last: Option<std::io::Error> = None;
    for attempt in 0..CONNECT_RETRIES {
        match UnixStream::connect(socket).await {
            Ok(stream) => return Ok(stream),
            Err(e) if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) => {
                last = Some(e);
                if attempt + 1 < CONNECT_RETRIES {
                    tokio::time::sleep(CONNECT_RETRY_INTERVAL).await;
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "daemon socket 不存在")
    }))
}

/// 异步发送一条 JSON-RPC（按行 JSON）并读取响应
pub async fn call(socket: &Path, method: &str, params: Value) -> anyhow::Result<Value> {
    let stream = connect_with_retry(socket).await?;
    let (read, mut write) = stream.into_split();
    let req = RpcRequest::new(1, method, params);
    write.write_all(serde_json::to_string(&req)?.as_bytes()).await?;
    write.write_all(b"\n").await?;
    write.flush().await?;
    let mut reader = BufReader::new(read);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let resp: RpcResponse = serde_json::from_str(&line)?;
    match resp.error {
        Some(e) => anyhow::bail!("RPC error {}: {}", e.code, e.message),
        None => Ok(resp.result.unwrap_or_else(|| json!(null))),
    }
}

/// 支持的方法列表（对齐 GPDTool 1.72 全量能力）
pub const METHODS: &[&str] = &[
    "get_status",           // 实时状态：CPU/GPU/风扇/电池/温度/功率
    "get_config",           // 当前配置
    "set_config",           // 更新并持久化配置
    "set_tdp_pl1",          // 设置 PL1(mW)，自动推导 PL2=PL1+1
    "set_tdp_slot",         // low/mid/high/custom
    "set_cpu_boost",        // CPU Turbo 开关
    "set_cpu_freq_max",     // CPU 频率上限 / AC/DC 分档
    "set_gpu_freq_max",     // GPU 频率上限 / 浮动优化
    "set_fan_mode",         // auto/silent/balance/turbo/custom
    "set_fan_duty",         // 手动 PWM 0..=255
    "set_fan_curve",        // 自定义曲线与延时
    "set_external_fan",     // MAX3 外接风扇开关与转速
    "set_brightness",       // 0..=100
    "set_volume",           // 0..=100
    "set_refresh_rate",     // 165/144/120/60
    "set_charge_limit",     // 50..=100
    "set_fps_limit",        // 30/40/60/144/null（gamescope）
    "set_osd",              // MangoHud OSD 开关/布局
    "set_gyro",             // 陀螺仪模式/灵敏度/轴/LT 激活/虚拟手柄
    "set_vibration",        // 0/1/2
    "set_back_key",         // L4/R4 4 步序列
    "freeze_process",       // 游戏冰箱（cgroup freeze / SIGSTOP）
    "unfreeze_process",
    "launch_osk",           // 屏幕键盘 wvkbd / onboard
    "screenshot",           // grim / scrot
    "set_theme",            // fresh-blue / cyber-yellow / vibe-purple
    "set_language",         // zh-CN/en/ja/ko/ru/fr/es-419
    "get_probe_report",     // 实机探测结果
    "get_autostart",        // 查询开机自启状态
    "set_autostart",        // 设置开机自启（systemctl enable/disable）
    "get_changes",          // 运行时变更审计：列出本程序对系统/其他应用的全部更改
    "quit",                 // 安全退出 daemon 并交还固件控制权
];

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    /// 回归：restart 后 socket 延迟出现时，客户端必须在重试窗口内连上，
    /// 而不是立刻抛 "No such file or directory"。
    #[tokio::test]
    async fn connect_retries_until_listener_appears() {
        let dir = std::env::temp_dir()
            .join(format!("gpdtool-ipc-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("daemon.sock");
        let _ = std::fs::remove_file(&sock);

        let delayed = sock.clone();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let _listener = UnixListener::bind(&delayed).unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        });

        let stream = connect_with_retry(&sock).await
            .expect("应在重试窗口内连上延迟出现的 socket");
        drop(stream);
        handle.abort();
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir(&dir);
    }

    /// 权限/其他错误不重试，立即返回（UI 依赖它显示具体原因）。
    #[tokio::test]
    async fn connect_fails_fast_on_permission_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir()
            .join(format!("gpdtool-ipc-perm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("daemon.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let started = std::time::Instant::now();
        let err = connect_with_retry(&path).await.unwrap_err();
        assert!(started.elapsed() < CONNECT_RETRY_INTERVAL,
            "非重试类错误应立即返回，实际耗时 {:?}", started.elapsed());
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        drop(listener);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }
}
