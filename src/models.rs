//! UI 侧数据模型。
//!
//! 这些类型有意与 `lilac-vault` 的内部模型解耦：`backend` 模块负责与
//! `lilac-vault` 模型做双向转换并持久化到加密保险库。

use crate::theme::ThemeKind;
use lilac_sftp::{FileState, TransferDirection, TransferId, TransferView};
use serde::{Deserialize, Serialize};

/// 主机认证方式（UI 侧）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum HostAuthUi {
    Password,
    Credential { credential_id: String },
    None,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ProxyKindUi {
    Socks5,
    Http,
}

impl ProxyKindUi {
    pub fn label(self) -> &'static str {
        match self {
            ProxyKindUi::Socks5 => "SOCKS5",
            ProxyKindUi::Http => "HTTP CONNECT",
        }
    }
}

/// 单个传输文件的校验结果（传输完成后自动比对两端 SHA-256）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum VerifyState {
    /// 未启用校验（开关关闭）。
    #[default]
    Off,
    /// 已完成传输，等待校验开始。
    Pending,
    /// 正在计算两端摘要。
    Checking,
    /// 两端摘要一致（`digest` 为完整小写十六进制摘要）。
    Ok { digest: String },
    /// 两端摘要不一致。
    Mismatch { local: String, remote: String },
    /// 无法校验（本地或远端摘要不可用，附原因）。
    Unavailable(String),
    /// 跳过校验（如演示会话）。
    Skipped,
}

impl VerifyState {
    /// 是否已进入终态，不再变化（全局传输中心的自动清理条件用）。
    pub fn is_terminal(&self) -> bool {
        !matches!(self, VerifyState::Pending | VerifyState::Checking)
    }

    /// 简短徽标文案（`Off` 时界面不显示徽标）。
    pub fn label(&self) -> &'static str {
        match self {
            VerifyState::Off => "",
            VerifyState::Pending => "待校验",
            VerifyState::Checking => "校验中…",
            VerifyState::Ok { .. } => "已校验",
            VerifyState::Mismatch { .. } => "校验不一致",
            VerifyState::Unavailable(_) => "无法校验",
            VerifyState::Skipped => "未校验",
        }
    }
}

/// 全局传输中心里的单个文件镜像（由 `UiEvent::TransfersUpdated` 快照合并而来）。
#[derive(Clone, Debug)]
pub struct GlobalTransferFile {
    pub batch: TransferId,
    pub file_key: u64,
    pub upload: bool,
    pub name: String,
    pub source: String,
    pub target: String,
    pub state: FileState,
    pub transferred: u64,
    pub total: u64,
    pub speed_bps: f64,
    pub eta_secs: Option<u64>,
    pub error: Option<String>,
    pub verify: VerifyState,
}

impl GlobalTransferFile {
    pub fn is_running(&self) -> bool {
        matches!(self.state, FileState::Pending | FileState::Running)
    }

    pub fn is_finished(&self) -> bool {
        !self.is_running()
    }

    pub fn progress(&self) -> f32 {
        if self.total == 0 {
            if self.state == FileState::Completed {
                1.0
            } else {
                0.0
            }
        } else {
            (self.transferred as f64 / self.total as f64).clamp(0.0, 1.0) as f32
        }
    }
}

/// 全局传输中心里的一个 SFTP 会话（标签可已关闭，传输在后台继续）。
#[derive(Clone, Debug)]
pub struct GlobalTransferSession {
    pub session_id: u64,
    pub label: String,
    /// 标签页已关闭、会话与传输由全局中心托管。
    pub detached: bool,
    /// 工作器已退出（通道已释放）。
    pub ended: bool,
    pub files: Vec<GlobalTransferFile>,
}

impl GlobalTransferSession {
    pub fn running_count(&self) -> usize {
        self.files.iter().filter(|f| f.is_running()).count()
    }

    pub fn has_finished(&self) -> bool {
        self.files.iter().any(|f| f.is_finished())
    }
}

/// 把一份传输快照合并进上一份镜像：进度字段全量刷新，校验状态按
/// (批次, 文件) 沿用（校验结果走独立事件，不在快照里）。
pub fn merge_global_files(
    prev: &[GlobalTransferFile],
    snapshot: &[TransferView],
    verify_enabled: bool,
) -> Vec<GlobalTransferFile> {
    let mut out = Vec::new();
    for view in snapshot {
        let upload = view.direction == TransferDirection::Upload;
        for file in &view.files {
            let prev_file = prev
                .iter()
                .find(|f| f.batch == view.id && f.file_key == file.file_id.0);
            let verify = match prev_file {
                Some(f) => f.verify.clone(),
                None => {
                    if !verify_enabled {
                        VerifyState::Off
                    } else if file.state == FileState::Completed {
                        VerifyState::Checking
                    } else {
                        VerifyState::Pending
                    }
                }
            };
            out.push(GlobalTransferFile {
                batch: view.id,
                file_key: file.file_id.0,
                upload,
                name: file.name.clone(),
                source: file.source.clone(),
                target: file.target.clone(),
                state: file.state,
                transferred: file.transferred,
                total: file.total,
                speed_bps: file.speed_bps,
                eta_secs: file.eta_secs,
                error: file.error.clone(),
                verify,
            });
        }
    }
    out
}

/// 主机连接路线（UI 侧）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum HostRouteUi {
    Direct,
    Jump {
        host_ids: Vec<String>,
    },
    Proxy {
        kind: ProxyKindUi,
        host: String,
        port: u16,
        username: Option<String>,
        has_password: bool,
    },
    ProxyCommand(String),
}

impl Default for HostRouteUi {
    fn default() -> Self {
        HostRouteUi::Direct
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostOptionsUi {
    pub keepalive_secs: u32,
    pub legacy_algorithms: bool,
    pub charset: String,
    pub backspace: String,
    pub totp: bool,
    pub login_commands: Vec<String>,
}

impl Default for HostOptionsUi {
    fn default() -> Self {
        Self {
            keepalive_secs: 30,
            legacy_algorithms: false,
            charset: "UTF-8".into(),
            backspace: "DEL".into(),
            totp: false,
            login_commands: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostEntry {
    pub id: String,
    pub name: String,
    /// 分组名；空字符串表示未分组。
    #[serde(default)]
    pub group: String,
    pub address: String,
    pub port: u16,
    #[serde(default)]
    pub username: String,
    pub auth: HostAuthUi,
    #[serde(default)]
    pub route: HostRouteUi,
    #[serde(default)]
    pub options: HostOptionsUi,
    pub created_at: i64,
    pub updated_at: i64,
}

impl HostEntry {
    pub fn display_name(&self) -> String {
        if self.name.trim().is_empty() {
            self.address.clone()
        } else {
            self.name.clone()
        }
    }

    pub fn user_at_address(&self) -> String {
        if self.username.trim().is_empty() {
            format!("{}:{}", self.address, self.port)
        } else if self.port == 22 {
            format!("{}@{}", self.username, self.address)
        } else {
            format!("{}@{}:{}", self.username, self.address, self.port)
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum CredentialKindUi {
    Password,
    Key,
    Agent,
}

impl CredentialKindUi {
    pub fn label(self) -> &'static str {
        match self {
            CredentialKindUi::Password => "密码",
            CredentialKindUi::Key => "私钥",
            CredentialKindUi::Agent => "SSH Agent",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CredentialEntry {
    pub id: String,
    pub name: String,
    pub kind: CredentialKindUi,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub key_algorithm: Option<String>,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default)]
    pub has_passphrase: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ForwardKindUi {
    Local,
    Remote,
    Dynamic,
}

impl ForwardKindUi {
    pub fn label(self) -> &'static str {
        match self {
            ForwardKindUi::Local => "本地 -L",
            ForwardKindUi::Remote => "远程 -R",
            ForwardKindUi::Dynamic => "动态 -D",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            ForwardKindUi::Local => "L",
            ForwardKindUi::Remote => "R",
            ForwardKindUi::Dynamic => "D",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForwardRuleUi {
    pub id: String,
    pub name: String,
    pub kind: ForwardKindUi,
    #[serde(default)]
    pub host_id: Option<String>,
    pub bind_host: String,
    pub bind_port: u16,
    #[serde(default)]
    pub target_host: String,
    #[serde(default)]
    pub target_port: u16,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl ForwardRuleUi {
    pub fn summary(&self) -> String {
        match self.kind {
            ForwardKindUi::Local => format!(
                "{}:{} → {}:{}",
                self.bind_host, self.bind_port, self.target_host, self.target_port
            ),
            ForwardKindUi::Remote => format!(
                "远程 {}:{} → {}:{}",
                self.bind_host, self.bind_port, self.target_host, self.target_port
            ),
            ForwardKindUi::Dynamic => format!("SOCKS5 {}:{}", self.bind_host, self.bind_port),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnownHostUi {
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub public_key: String,
    pub fingerprint: String,
    pub added_at: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum AppProxyKind {
    #[default]
    Direct,
    System,
    Socks5,
    Http,
}

impl AppProxyKind {
    pub fn label(self) -> &'static str {
        match self {
            AppProxyKind::Direct => "直连",
            AppProxyKind::System => "跟随系统",
            AppProxyKind::Socks5 => "SOCKS5",
            AppProxyKind::Http => "HTTP CONNECT",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SettingsUi {
    #[serde(default)]
    pub theme: ThemeKind,
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: f32,
    #[serde(default = "default_mono_font_size")]
    pub terminal_font_size: f32,
    #[serde(default)]
    pub terminal_font_family: String,
    #[serde(default = "default_sftp_parallel")]
    pub sftp_parallel: u32,
    #[serde(default)]
    pub proxy_kind: AppProxyKind,
    #[serde(default)]
    pub proxy_host: String,
    #[serde(default = "default_proxy_port")]
    pub proxy_port: u16,
    #[serde(default)]
    pub proxy_username: String,
}

fn default_ui_font_size() -> f32 {
    14.0
}
fn default_mono_font_size() -> f32 {
    14.0
}
fn default_sftp_parallel() -> u32 {
    3
}
fn default_proxy_port() -> u16 {
    1080
}

impl Default for SettingsUi {
    fn default() -> Self {
        Self {
            theme: ThemeKind::LavenderLight,
            ui_font_size: default_ui_font_size(),
            terminal_font_size: default_mono_font_size(),
            terminal_font_family: String::new(),
            sftp_parallel: default_sftp_parallel(),
            proxy_kind: AppProxyKind::Direct,
            proxy_host: String::new(),
            proxy_port: default_proxy_port(),
            proxy_username: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecentEntry {
    /// 已保存主机时为其 id；快速连接的临时主机为 `None`。
    #[serde(default)]
    pub host_id: Option<String>,
    pub label: String,
    pub username: String,
    pub address: String,
    pub port: u16,
    pub last_connected_at: i64,
}

impl RecentEntry {
    pub fn target(&self) -> String {
        if self.username.is_empty() {
            if self.port == 22 {
                self.address.clone()
            } else {
                format!("{}:{}", self.address, self.port)
            }
        } else if self.port == 22 {
            format!("{}@{}", self.username, self.address)
        } else {
            format!("{}@{}:{}", self.username, self.address, self.port)
        }
    }
}

/// 解析 `user@host[:port]` 或 `host[:port]` 形式的快速连接地址。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTarget {
    pub username: String,
    pub host: String,
    pub port: u16,
}

pub fn parse_quick_target(input: &str) -> Result<ParsedTarget, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("请输入连接地址，例如 root@10.0.0.8:22".into());
    }
    if trimmed.contains(char::is_whitespace) {
        return Err("连接地址不能包含空格。".into());
    }
    let (username, host_port) = match trimmed.rsplit_once('@') {
        Some((user, rest)) => (user.trim().to_string(), rest),
        None => (String::new(), trimmed),
    };
    if host_port.is_empty() {
        return Err("缺少主机地址。".into());
    }
    // 支持 [IPv6]:port 与 [IPv6]
    let (host, port) = if let Some(rest) = host_port.strip_prefix('[') {
        match rest.split_once(']') {
            Some((h, tail)) => {
                let port = if let Some(p) = tail.strip_prefix(':') {
                    parse_port(p)?
                } else if tail.is_empty() {
                    22
                } else {
                    return Err("IPv6 地址格式应为 [地址]:端口".into());
                };
                (h.to_string(), port)
            }
            None => return Err("IPv6 地址缺少右括号 ]".into()),
        }
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        if h.contains(':') {
            // 裸 IPv6 没有方括号时无法区分端口，按纯地址处理。
            (host_port.to_string(), 22)
        } else {
            if h.is_empty() {
                return Err("缺少主机地址。".into());
            }
            (h.to_string(), parse_port(p)?)
        }
    } else {
        (host_port.to_string(), 22)
    };
    if host.is_empty() {
        return Err("缺少主机地址。".into());
    }
    if host.contains('@') {
        return Err("地址格式不正确。".into());
    }
    Ok(ParsedTarget {
        username,
        host,
        port,
    })
}

fn parse_port(text: &str) -> Result<u16, String> {
    let port: u32 = text
        .trim()
        .parse()
        .map_err(|_| "端口必须是数字。".to_string())?;
    if port == 0 || port > 65535 {
        return Err("端口必须在 1–65535 之间。".into());
    }
    Ok(port as u16)
}

/// 人类可读的大小。
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// 人类可读的速度。
pub fn format_speed(bytes_per_sec: f64) -> String {
    if bytes_per_sec <= 0.0 {
        "—".into()
    } else {
        format!("{}/s", format_size(bytes_per_sec as u64))
    }
}

/// 人类可读的剩余时间。
pub fn format_eta(secs: Option<u64>) -> String {
    match secs {
        None => "—".into(),
        Some(s) if s < 60 => format!("{s} 秒"),
        Some(s) if s < 3600 => format!("{} 分 {} 秒", s / 60, s % 60),
        Some(s) => format!("{} 小时 {} 分", s / 3600, (s % 3600) / 60),
    }
}

/// 格式化为**本地时间**字符串 `YYYY-MM-DD HH:MM`（入参为 epoch 毫秒或秒，沿用旧启发式）。
///
/// SFTP/本地文件时间戳都是绝对 epoch 秒，必须按本机时区换算后显示，
/// 直接按 UTC 排版会比本地时间慢一个时区偏移（例如 UTC+8 差 8 小时）。
/// 夏令时等规则由 `time` crate 的 `local_offset_at` 按该时刻判定；取不到偏移时回退 UTC。
pub fn format_timestamp(ms: i64) -> String {
    let secs = if ms > 10_000_000_000 { ms / 1000 } else { ms };
    format_timestamp_with_offset(secs, local_offset_secs(secs))
}

/// 某时刻的本地 UTC 偏移（秒）。失败回退 0（UTC）。
fn local_offset_secs(secs: i64) -> i64 {
    let odt = match time::OffsetDateTime::from_unix_timestamp(secs) {
        Ok(v) => v,
        Err(_) => return 0,
    };
    time::UtcOffset::local_offset_at(odt)
        .map(|o| i64::from(o.whole_seconds()))
        .unwrap_or(0)
}

/// 带显式时区偏移的格式化（纯函数，便于跨时区断言）。
fn format_timestamp_with_offset(secs: i64, offset_secs: i64) -> String {
    let total = secs + offset_secs;
    let days = total.div_euclid(86_400);
    let rem = total.rem_euclid(86_400);
    let (h, m) = (rem / 3600, (rem % 3600) / 60);
    // Civil from days (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{d:02} {h:02}:{m:02}")
}

/// 短时间格式 `MM-DD HH:MM`（文件列表等紧凑场景）。
pub fn format_timestamp_short(ms: i64) -> String {
    let full = format_timestamp(ms);
    if full.len() >= 16 && full.is_ascii() {
        full[5..16].to_string()
    } else {
        full
    }
}

/// 相对时间（用于最近连接卡片）。
pub fn relative_time(ms: i64, now_ms: i64) -> String {
    let secs = if ms > 10_000_000_000 { ms / 1000 } else { ms };
    let now_secs = if now_ms > 10_000_000_000 {
        now_ms / 1000
    } else {
        now_ms
    };
    let diff = (now_secs - secs).max(0);
    if diff < 60 {
        "刚刚".into()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86_400 {
        format!("{} 小时前", diff / 3600)
    } else if diff < 86_400 * 30 {
        format!("{} 天前", diff / 86_400)
    } else {
        format_timestamp(ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_target_parsing() {
        assert_eq!(
            parse_quick_target("root@10.0.0.8:2222").unwrap(),
            ParsedTarget {
                username: "root".into(),
                host: "10.0.0.8".into(),
                port: 2222
            }
        );
        assert_eq!(
            parse_quick_target("example.com").unwrap(),
            ParsedTarget {
                username: String::new(),
                host: "example.com".into(),
                port: 22
            }
        );
        assert_eq!(
            parse_quick_target("dev@[::1]:2200").unwrap(),
            ParsedTarget {
                username: "dev".into(),
                host: "::1".into(),
                port: 2200
            }
        );
        assert!(parse_quick_target("").is_err());
        assert!(parse_quick_target("root@host:0").is_err());
        assert!(parse_quick_target("root@host:abc").is_err());
        assert!(parse_quick_target("a b").is_err());
    }

    #[test]
    fn size_formatting() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn timestamp_formatting() {
        // 零偏移即旧的 UTC 结果（1700000000 = 2023-11-14 22:13:20 UTC）。
        assert_eq!(format_timestamp_with_offset(0, 0), "1970-01-01 00:00");
        assert_eq!(
            format_timestamp_with_offset(1_700_000_000, 0),
            "2023-11-14 22:13"
        );
        // UTC+8 显示为次日凌晨（此前 UTC 直排差 8 小时就是这个 bug）。
        assert_eq!(
            format_timestamp_with_offset(1_700_000_000, 8 * 3600),
            "2023-11-15 06:13"
        );
        // 负偏移跨日前界。
        assert_eq!(
            format_timestamp_with_offset(0, -5 * 3600),
            "1969-12-31 19:00"
        );
        // 本地时间入口在本机时区下不 panic 且非空（具体值取决于运行机时区）。
        assert_eq!(format_timestamp(0).len(), 16);
        assert_eq!(format_timestamp(1_700_000_000_000).len(), 16);
    }

    #[test]
    fn merge_global_files_preserves_verify_and_defaults() {
        use lilac_sftp::{FileId, FileTransferView, TransferState};
        let batch = TransferId::new();
        let file_view = |state: FileState, transferred: u64| FileTransferView {
            file_id: FileId(7),
            name: "a.bin".into(),
            source: "/local/a.bin".into(),
            target: "/remote/a.bin".into(),
            state,
            transferred,
            total: 100,
            speed_bps: 0.0,
            eta_secs: None,
            error: None,
        };
        let snapshot = |state: FileState, transferred: u64| {
            vec![TransferView {
                id: batch,
                direction: TransferDirection::Upload,
                state: TransferState::Running,
                total_files: 1,
                completed_files: 0,
                failed_files: 0,
                skipped_files: 0,
                total_bytes: 100,
                transferred_bytes: transferred,
                speed_bps: 0.0,
                eta_secs: None,
                files: vec![file_view(state, transferred)],
                error: None,
                result: None,
            }]
        };

        // 首次出现且运行中、校验开启 → Pending；完成后 → Checking（新条目）。
        let first = merge_global_files(&[], &snapshot(FileState::Running, 40), true);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].verify, VerifyState::Pending);
        assert!(first[0].upload && first[0].is_running());

        // 校验结果已由事件写入后，快照合并必须沿用（不被重置）。
        let mut prev = first;
        prev[0].verify = VerifyState::Ok {
            digest: "ab".into(),
        };
        let merged = merge_global_files(&prev, &snapshot(FileState::Completed, 100), true);
        assert_eq!(
            merged[0].verify,
            VerifyState::Ok {
                digest: "ab".into()
            }
        );
        assert!(merged[0].is_finished());
        assert_eq!(merged[0].progress(), 1.0);

        // 校验关闭时新条目为 Off；直接以完成态出现且校验开启 → Checking。
        let off = merge_global_files(&[], &snapshot(FileState::Completed, 100), false);
        assert_eq!(off[0].verify, VerifyState::Off);
        let checking = merge_global_files(&[], &snapshot(FileState::Completed, 100), true);
        assert_eq!(checking[0].verify, VerifyState::Checking);
    }
}
