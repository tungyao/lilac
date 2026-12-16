//! 后台运行时与通用工具。
//!
//! 所有网络/SSH/SFTP 阻塞或异步任务都跑在独立的 Tokio 多线程运行时上，
//! UI 线程只通过 channel / `AsyncApp::update` 接收状态更新，绝不阻塞。

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

static RUNTIME: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();

/// 初始化全局 Tokio 运行时（应用启动时调用一次）。
pub fn init() {
    let _ = RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("lilac-bg")
            .build()
            .ok()
    });
}

/// 获取 Tokio 运行时句柄；未初始化时返回 `None`。
pub fn handle() -> Option<tokio::runtime::Handle> {
    RUNTIME
        .get()
        .and_then(|rt| rt.as_ref())
        .map(|rt| rt.handle().clone())
}

/// 当前 Unix 毫秒时间戳。
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `~` 展开为用户主目录（用于导入对话框默认路径与私钥文件导入）。
pub fn expand_tilde(input: &str) -> std::path::PathBuf {
    let trimmed = input.trim();
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    if trimmed == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    std::path::PathBuf::from(trimmed)
}

/// 生成一个进程内唯一 id。
pub fn next_id(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}
