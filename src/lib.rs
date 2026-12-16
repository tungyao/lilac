//! Lilac — 现代、轻量的 GPUI + Rust SSH / SFTP 客户端（PuTTY + WinSCP 继任者）。
//!
//! 模块划分：
//! - [`theme`]：Lavender Light / Lavender Dark 白紫主题（写入 gpui-component 语义 token）
//! - [`app`]：应用状态、业务动作与快捷键
//! - [`workspace`]：主界面（侧栏、标签栏、欢迎页、设置、状态栏、浮层）
//! - [`dialogs`] / [`dialogs_extra`]：主机 / 凭据 / 转发 / 主机密钥 / 密码 / 导入等对话框
//! - [`sftp_view`]：WinSCP Commander 风格双栏 SFTP 视图（真实 `lilac-sftp` 会话与传输队列）
//! - [`terminal_pane`]：终端标签页（内嵌 `lilac-terminal-view::TerminalView` + `lilac-ssh` 会话）
//! - [`backend`]：本地加密保险库适配层（`lilac-vault`：SQLite + Argon2id/XChaCha20-Poly1305）
//! - [`unlock`]：解锁 / 主密码界面
//! - [`models`]、[`strings`]、[`widgets`]、[`toast`]、[`runtime`]：模型、中文文案、组件与工具

pub mod app;
pub mod assets;
pub mod backend;
pub mod dialogs;
pub mod dialogs_extra;
pub mod models;
pub mod runtime;
pub mod sftp_backend;
pub mod sftp_view;
pub mod ssh_backend;
pub mod strings;
pub mod terminal_pane;
pub mod theme;
pub mod toast;
pub mod unlock;
pub mod widgets;
pub mod workspace;
