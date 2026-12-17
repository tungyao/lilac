# Lilac 架构与并行开发契约

> 产品代号 **Lilac**（白紫主题的 PuTTY + WinSCP 融合客户端）。
> 技术基线（最新，固定大版本）：`gpui-kit 1.0.0`（GPUI 0.3.0）、`russh 0.66.2`（ring 后端）、`russh-sftp 4.0.0`、`alacritty_terminal 0.26`、`rusqlite 0.44`、`keyring 4.2`、`argon2 0.6`、`chacha20poly1305 0.11`。
> **Windows（x64）是首要平台**，Linux 为开发/验证平台，macOS 后续兼容。核心 crate 不得依赖 GPUI，不得使用未 `cfg` 的 Unix-only API。

## 1. 工作区与归属（避免并行写冲突）

```
Cargo.toml                         # workspace + 根包 lilac（依赖由 lead/app-shell 维护）
docs/research.md                   # 只读
docs/architecture.md               # 只读（本文件）
crates/lilac-ssh/                  # Agent ssh-core
crates/lilac-sftp/                 # Agent sftp-core
crates/lilac-vault/                # Agent vault-core
crates/lilac-term/                 # Agent term-core
crates/lilac-import/               # Agent import-core
crates/lilac-terminal-view/        # Agent terminal-view（GPUI 终端视图）
src/                               # Agent app-shell（根包：主题/主界面/对话框）
.cargo/ build.rs scripts/ packaging/ .github/  # Agent windows-build
```

规则：
- 只修改自己拥有的目录/文件。需要新依赖时直接写进**自己 crate 的 Cargo.toml**（用具体版本；已有 workspace 依赖优先用 `workspace = true`）。不要改根 `Cargo.toml` 的 `[workspace]` / `[workspace.dependencies]`。
- 不要修改别人的 crate；需要跨 crate 接口变更时在最终汇报里说明，或写入 `docs/notes-<agent>.md`。
- 构建/测试用独立 `CARGO_TARGET_DIR` 防止 cargo 锁竞争：
  - 核心 crate：`CARGO_TARGET_DIR=/tmp/opencode/target-<agent名>`
  - UI（terminal-view / app-shell）：`CARGO_TARGET_DIR=/tmp/opencode/target-ui`（共享缓存）
  - windows-build：`CARGO_TARGET_DIR=/tmp/opencode/target-win`
- 只格式化自己的包：`cargo fmt -p <crate>`；不要全仓库 `cargo fmt`。
- 所有对外类型写 `pub`，附简短 rustdoc；库代码避免 `unwrap()`（测试除外）；秘密用 `Zeroizing<String>`/`zeroize`，不进入 `Debug`/日志。
- 每个核心 crate 必须有可在当前 Linux 主机跑的单元测试（`cargo test -p <crate>`），并尽量 `cargo check -p <crate> --target x86_64-pc-windows-gnu` 通过（Windows 条件依赖放 `[target.'cfg(windows)'.dependencies]`）。
- 本机 Linux 已装：`sshd`、`/usr/lib/openssh/sftp-server`、mingw-w64（`x86_64-w64-mingw32-gcc`）、clang/lld、GPUI Linux 构建依赖（vulkan/x11/wayland/xkbcommon/fontconfig/freetype/dbus/openssl）。

## 2. `lilac-ssh`（Agent: ssh-core）

职责：连接路线、代理握手、跳板、russh 连接与认证、known_hosts、PTY shell 会话、exec、打开 SFTP 通道。使用**最新 `russh 0.66.2`**（workspace 已配置 `ring` + 现代算法 features）。

必须提供的公开能力（命名可微调，保持清晰）：

```rust
pub struct Endpoint { pub host: String, pub port: u16 }
pub enum ProxyKind { Socks5, HttpConnect }
pub struct ProxyConfig { pub kind: ProxyKind, pub host: String, pub port: u16,
                         pub username: Option<String>, pub password: Option<Zeroizing<String>> }
pub struct JumpHop { pub endpoint: Endpoint, pub username: String, pub auth: Vec<AuthMethod> }
pub struct Route { pub target: Endpoint, pub jumps: Vec<JumpHop>,
                   pub proxy: Option<ProxyConfig>, pub proxy_command: Option<String> }
pub struct ConnectOptions { /* keepalive, timeout, legacy_algorithms, nodelay ... */ }

pub enum AuthMethod {
    None,
    Password(Zeroizing<String>),
    PrivateKey { key: russh::keys::PrivateKey, passphrase: Option<Zeroizing<String>> },
    Agent,                                  // SSH_AUTH_SOCK / Pageant（由 russh/平台实现）
    KeyboardInteractive { password: Option<Zeroizing<String>>, totp: Option<TotpConfig> },
}
pub struct TotpConfig { pub secret: Zeroizing<String>, pub digits: u32, pub period: u64, pub algorithm: TotpAlgorithm }

pub enum HostKeyStatus { Match { fingerprint: String }, Mismatch { expected: String, actual: String }, Unknown { fingerprint: String, key_type: String } }
pub struct KnownHosts { /* load/save OpenSSH known_hosts 格式（自有文件，不写 ~/.ssh） */ }
impl KnownHosts {
    pub fn load(path: &Path) -> Result<Self>;
    pub fn save(&self, path: &Path) -> Result<()>;
    pub fn verify(&self, host: &str, port: u16, key: &russh::keys::PublicKey) -> HostKeyStatus;
    pub fn learn(&mut self, host: &str, port: u16, key: &russh::keys::PublicKey) -> Result<()>;
}

/// 交互回调：缺密码/口令/主机密钥确认/kbd-interactive 问题/TOTP 等，由 UI 实现（异步）。
#[async_trait::async_trait] // 或用返回 BoxFuture 的 trait，避免额外依赖也可直接加 async-trait 到自己 Cargo.toml
pub trait Prompts: Send + Sync {
    async fn confirm_host_key(&self, host: &str, port: u16, status: &HostKeyStatus) -> Result<bool>;
    async fn password(&self, prompt: &PasswordPrompt) -> Result<Option<Zeroizing<String>>>;
    async fn keyboard_interactive(&self, prompt: &KeyboardInteractivePrompt) -> Result<Vec<String>>;
    // ...
}

pub struct Connection { /* 包装 russh Handle，持有路线/日志/target */ }
impl Connection {
    pub async fn connect(route: Route, opts: ConnectOptions, prompts: Arc<dyn Prompts>) -> Result<Self>;
    pub async fn authenticate(&mut self, username: &str, methods: &[AuthMethod], prompts: Arc<dyn Prompts>) -> Result<AuthOutcome>;
    pub async fn open_shell(&self, cols: u16, rows: u16, pixel: Option<(u16,u16)>) -> Result<ShellSession>;
    pub async fn execute(&self, command: &str) -> Result<ExecOutput>;
    /// 打开 session 通道并请求 sftp 子系统，返回可交给 lilac-sftp 的流/通道
    pub async fn open_sftp(&self) -> Result<russh::Channel<russh::client::Msg>>;
    pub fn is_closed(&self) -> bool;
    pub async fn disconnect(&self) -> Result<()>;
}

pub struct ShellSession { /* 读写流、resize、close、等待退出；tokio AsyncRead/AsyncWrite 或 read/write 方法 */ }
impl ShellSession {
    pub async fn write(&mut self, data: &[u8]) -> Result<()>;
    pub async fn read(&mut self) -> Result<Option<Vec<u8>>>; // 或实现 AsyncRead
    pub async fn resize(&mut self, cols: u16, rows: u16, pixel: Option<(u16,u16)>) -> Result<()>;
    pub async fn close(&mut self) -> Result<()>;
    pub fn is_closed(&self) -> bool;
}
```

要求：
- **代理**：`socks5`（no-auth / 用户名密码 RFC 1929；域名用 ATYP=0x03 让代理解析；正确解析各应答码为清晰错误）与 `http_connect`（Basic 认证，逐字节读头不吞后续数据），函数独立可测（`tokio::io::duplex` 测试）。代理/ProxyCommand 只作用于第一跳；跳板链逐跳 `channel_open_direct_tcpip` + `client::connect_stream`（通过 `russh::client::connect_stream` 或等价 API）。
- **认证**：密码 → 优先尝试 `keyboard-interactive` 再 `password`（由 `authenticate` 的 methods 顺序/逻辑决定）；公钥（`russh::keys::PrivateKey`，支持 OpenSSH/PEM/PPK 读取与口令解密；`PrivateKey::from_ppk` 可用）；none；Agent（Unix socket / Windows Pageant+OpenSSH agent，russh 支持的部分用起来，不支持的平台给出明确错误）；TOTP（HMAC-SHA1/SHA256/SHA512，RFC 6238，匹配 kbd-interactive 问题）；
- **主机密钥**：`Handler::check_server_key` 中调用 `KnownHosts::verify`，未知/变更通过 `Prompts::confirm_host_key` 处理，接受后 `learn`；变更默认拒绝。
- **算法**：默认使用 russh 0.66 现代算法（含后量子混合）；`legacy_algorithms` 选项决定是否附加 CBC/SHA-1 类旧算法（不要默认启用）。`algorithms` 相关可在 `ConnectOptions` 暴露自定义偏好（可选）。
- **连接日志**：记录步骤（代理/跳板/地址/服务器版本/算法/主机密钥/认证方式与结果，绝不记录密码/口令/答案）；提供 `Vec<LogEvent>` 或回调。
- **测试**：代理握手（SOCKS5 域名/认证/错误码、HTTP 200/407/非 200/多字节响应）；known_hosts 读写与匹配（含端口非 22、哈希主机可选）；TOTP 已知向量；可选 in-process russh server 做认证/PTY/SFTP 通道集成测试。`sshd` 可用于手工/集成测试（如可行）。

## 3. `lilac-sftp`（Agent: sftp-core）

职责：SFTP 文件操作与传输引擎（基于 `russh-sftp 4.0.0`），不依赖 `lilac-ssh`；会话接受任意 `AsyncRead + AsyncWrite + Unpin + Send + 'static`（SSH channel stream / duplex）。

```rust
pub struct SftpConfig { pub chunk_size: usize /*32KiB*/, pub max_in_flight: usize /*16*/,
                        pub parallel_files: usize /*3*/, pub resume_threshold: u64 /*100KiB*/,
                        pub journal_dir: PathBuf, pub retries: Vec<Duration> /*1s,3s,10s*/ }
pub struct SftpClient { /* 包装 russh_sftp::client::SftpSession */ }
impl SftpClient {
    pub async fn new<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(stream: S, config: SftpConfig) -> Result<Self>;
    pub async fn list_dir(&self, path: &str) -> Result<Vec<SftpEntry>>;
    pub async fn metadata(&self, path: &str) -> Result<FileMeta>;
    pub async fn realpath(&self, path: &str) -> Result<String>;
    pub async fn mkdir(&self, path: &str) -> Result<()>;
    pub async fn mkdir_all(&self, path: &str) -> Result<()>;
    pub async fn remove_file(&self, path: &str) -> Result<()>;
    pub async fn remove_dir(&self, path: &str) -> Result<()>;
    pub async fn rename(&self, from: &str, to: &str) -> Result<()>;
    pub async fn set_permissions(&self, path: &str, mode: u32) -> Result<()>;
    pub async fn read_file(&self, path: &str, max_len: usize) -> Result<Vec<u8>>;
    pub async fn write_file(&self, path: &str, data: &[u8], mode: Option<u32>) -> Result<()>;
    pub async fn checksum_file(&self, path: &str, algorithm: ChecksumAlgorithm) -> Result<String>;
}
pub enum ChecksumAlgorithm { Md5, Sha1, Sha256 }
pub struct ChecksumHasher { /* streaming lowercase hex MD5 / SHA-1 / SHA-256 */ }
pub struct SftpEntry { pub name: String, pub path: String, pub kind: EntryKind /*File, Dir, Symlink, Other*/,
                       pub size: u64, pub modified: Option<SystemTime>, pub mode: Option<u32>, pub is_symlink: bool }
```

**传输引擎**（核心）：
```rust
pub enum TransferDirection { Upload, Download }
pub struct TransferRequest { pub id: TransferId, pub direction: TransferDirection,
    pub sources: Vec<PathBuf>, pub destination: String /*remote dir for upload; local dir for download*/, ... }
// 或针对远程源提供 RemoteSource { path, name }；由 agent 设计合理 API，但必须支持：
// 上传（本地文件/目录 -> 远端）与下载（远端文件/目录 -> 本地）
pub struct TransferManager { /* 队列：批次 FIFO；批内多文件并行；进度事件广播 */ }
impl TransferManager {
    pub fn new(client: Arc<SftpClient>); // 或持有/打开自己的 session（用工厂闭包重连）
    pub fn enqueue(&self, request: TransferRequest) -> Result<TransferId>;
    pub fn cancel(&self, id: &TransferId);
    pub fn cancel_all(&self);
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<TransferEvent>; // 或 mpsc
    pub fn snapshot(&self) -> Vec<TransferView>; // 当前队列状态
}
pub enum TransferEvent {
    BatchStarted { id, total_files, total_bytes },
    FileStarted { id, file_id, name, size },
    Progress { id, file_id, transferred, total, speed_bps, eta_secs: Option<u64> },
    FileFinished { id, file_id, name },
    FileFailed { id, file_id, name, error: String },
    BatchFinished { id, result: BatchResult },
}
```

硬性要求：
- **分块流水线**：上传/下载按 `chunk_size`（默认 32 KiB）用 `FuturesUnordered`/并发任务保持 `max_in_flight`（默认 16）个在途 `write/read(offset)` 请求；`TCP_NODELAY` 由连接层设置（`SftpConfig` 可带 `nodelay` 提示）。正确处理短读、乱序完成、EOF、空文件。
- **多文件并行**：同一批内最多 `parallel_files` 个文件并发；目录先创建再传内容；递归目录；符号链接不跟随（作为链接/跳过，至少不跟随目录递归）。
- **断点续传**：`size >= resume_threshold` 的文件写 `<name>.filepart`，恢复记录（JSON，fsync）存 `journal_dir`（含源/目标、大小、mtime、fingerprint、offset）；中断/重启后可 `resume`（默认询问策略回调，或 `ConflictPolicy::{Ask,Overwrite,Skip,Rename,Resume}`）；完成后原子改名（优先 `posix-rename`）；源文件变化/记录不匹配则重新开始；取消/失败要清理或保留正确状态。
- **重试**：网络类错误按 `retries` 退避重试（可配置为 `[1s,3s,10s]`），续传偏移以服务端/本地 `.filepart` 实际大小为准。
- **冲突策略**：目标存在时按策略处理（覆盖/跳过/重命名/询问回调）；保留权限位（可选）。
- **进度/速度/ETA**：按批与按文件统计；速度用滑动窗口/EWMA；`TransferManager` 不阻塞 UI。
- `SftpClient::new` 需调用 `SftpSession::new(stream)` 并处理 `limits@openssh.com`（若可用）调整块大小/并发上限。
- **测试**：本机 `/usr/lib/openssh/sftp-server` 存在，可用进程内 SFTP server（russh::server + russh_sftp::server）或直接 `sftp-server` 经 `tokio::process` + pipe 适配成 AsyncRead/AsyncWrite（Unix 下；Windows 测试条件跳过或 mock）。至少覆盖：分块上传下载字节一致（含大文件 > 1 MiB、空文件、乱序/短读模拟）、断点续传（中断后恢复字节一致、源变化重启）、并行多文件与目录递归、错误/取消、冲突策略、进度事件。`#[cfg(windows)]` 相关测试不能依赖 Unix 工具。

## 4. `lilac-term`（Agent: term-core）

职责：基于 `alacritty_terminal 0.26` 的终端核心（无 GPUI）。

```rust
pub struct TerminalConfig { pub cols: usize, pub rows: usize, pub scrollback: usize, pub osc52: Osc52Policy /* OnlyCopy 默认 */ }
pub struct TerminalEngine { /* 拥有 Term<Listener> + vte Processor */ }
impl TerminalEngine {
    pub fn new(config: TerminalConfig) -> Self;
    pub fn feed(&mut self, bytes: &[u8]);
    pub fn resize(&mut self, cols: usize, rows: usize);
    pub fn snapshot(&mut self) -> TerminalSnapshot;
    pub fn drain_events(&mut self) -> Vec<TerminalEvent>;
    pub fn scroll(&mut self, lines: i32);           // 回滚
    pub fn scroll_to_bottom(&mut self);
    pub fn start_selection(&mut self, row: usize, col: usize, kind: SelectionKind);
    pub fn update_selection(&mut self, row: usize, col: usize);
    pub fn clear_selection(&mut self);
    pub fn select_all(&mut self);
    pub fn selection_text(&self) -> Option<String>;
    pub fn search(&mut self, query: &str, direction: SearchDirection, case_sensitive: bool) -> Option<(usize, usize)>;
    pub fn clear_search(&mut self);
    // 输入编码
    pub fn encode_key(&self, key: &KeyInput) -> Option<Vec<u8>>;
    pub fn encode_paste(&self, text: &str) -> Vec<u8>;
    pub fn encode_mouse(&self, mouse: &MouseInput) -> Option<Vec<u8>>;
    pub fn modes(&self) -> TermModes;
}
pub struct KeyInput { pub key: String, pub text: Option<String>,
    pub ctrl: bool, pub alt: bool, pub shift: bool, pub meta: bool, pub platform: Platform /* Mac/Other */ }
pub enum MouseInput { Down { row, col, button, modifiers }, Up { .. }, Move { .. }, Wheel { row, col, up: bool, modifiers } }
pub enum SelectionKind { Simple, Word, Line, Block }
pub enum TerminalEvent { ClipboardStore(String), Title(String), ResetTitle, Bell, Notification { title: Option<String>, body: String },
                         Wakeup, CursorBlink(bool), PtyWrite(Vec<u8>) /* 对终端查询的应答，如 DA/DSR */ }
pub struct TerminalSnapshot {
    pub cols: usize, pub rows: usize, pub cells: Vec<SnapshotCell>, // row-major
    pub cursor: CursorState, pub display_offset: usize, pub history_size: usize,
    pub modes: TermModes, pub colors: [Option<Rgb>; 256+], pub selection: Option<(usize, usize)>,
    pub title: Option<String>, pub default_fg: Rgb, pub default_bg: Rgb,
}
pub struct SnapshotCell { pub ch: String, pub fg: CellColor, pub bg: CellColor, /* 或已解析 Rgb+flags */
    pub flags: CellFlags /* bold, italic, underline, dim, inverse, strikeout, wide, wide_spacer, selected ... */ }
```

要求：
- `alacritty_terminal::Term` 的 `EventListener` 实现收集事件（`ClipboardStore(text)`、`Title`、`ResetTitle`、`Bell`、`PtyWrite`、`ColorRequest`、`Wakeup`、`CursorBlinkingChange` 等）；`Config { osc52: Osc52::OnlyCopy, scrolling_history_size, ... }` 默认拒绝 OSC 52 读取（只写剪贴板）。
- **OSC 52**：`ClipboardStore(text)` 事件经 `drain_events()` 交给 UI 写系统剪贴板（opencode 复制依赖它）；超大内容可选上限但默认不截断（或给合理上限并文档说明）。
- **Kitty 键盘协议**：读取 `TermMode::KITTY_KEYBOARD_PROTOCOL`（或 alacritty_terminal 0.26 对应 flag），按 flag 1（disambiguate escape codes）编码：Esc/Enter/Tab/Backspace/Space/带修饰字符输出 `CSI code ; modifier u`（无修饰 Esc 可为 `CSI 27 u`；参考 ShellRS 的 `encode_kitty_key` 语义）；至少正确支持 Shift+Enter、Ctrl+Enter、Ctrl+字母、Esc、Alt+字母等，opencode/Claude Code 依赖。未启用时走传统 xterm 序列（方向键应用光标模式、F1-F12、Home/End/PgUp/PgDn/Insert/Delete、Ctrl 组合、Alt 前缀 ESC 等）。
- **括号粘贴**：`encode_paste` 在 `BRACKETED_PASTE` 模式下包 `ESC[200~ ... ESC[201~`，把 `\r\n`/`\n` 归一为 `\r`（按终端惯例），过滤 NUL；非括号模式直接发送。
- **鼠标**：SGR 1006（`ESC[<b;x;yM/m`）优先，兼容普通/UTF-8 模式；应用开启鼠标追踪时上报按下/释放/拖动/滚轮，否则 `encode_mouse` 返回 `None` 由 UI 做本地选择/回滚；支持 `MOUSE_REPORT_CLICK`、`MOUSE_DRAG`、`MOUSE_MOTION`、`SGR_MOUSE`、`FOCUS_IN_OUT`（编码 focus 事件）。
- **选择与文字提取**：字符/词/行/块（矩形）选择；宽字符与换行处理正确（CJK/Emoji）；`selection_text()` 返回无多余空格的文本。
- **搜索**：大小写智能匹配（或简单匹配），返回可见/回滚行位置；支持 `RegexSearch` 或自己遍历网格（避免 DFA 编译失败时 panic）。
- **快照**：包含可见区所有单元格（含宽字符 spacer 标记）、颜色已解析（默认前景/背景色/ANSI 256/真彩/反显），光标位置/形状/可见性，`display_offset`/`history_size`，模式集合（BRACKETED_PASTE、APP_CURSOR、ALTERNATE_SCREEN、MOUSE_*、KITTY_*、FOCUS_IN_OUT、SYNCHRONIZED_OUTPUT 等），选区范围，窗口标题。
- **测试**：VT 基础（文本/换行/滚动/清屏/光标/颜色/宽字符）、alt screen、resize、括号粘贴、Kitty 键编码表、传统键编码、SGR 鼠标编码、选择与文字提取（含 CJK）、搜索、OSC 52 store 事件（`\x1b]52;c;base64\x07` 与 ST 结尾）、OSC 0/2 标题、OSC 9/777 通知（若 alacritty_terminal 解析 OSC 777 需自定义扩展则实现）、同步输出不 panic。
- 性能：`snapshot()` 每次克隆可见区（避免克隆全部回滚）；`feed` O(n)。

## 5. `lilac-vault`（Agent: vault-core）

职责：本地加密保险库 + SQLite 模型 + CRUD + 钥匙串/主密码解锁。

```rust
// 模型（serde Serialize/Deserialize；字段可按需扩展）
pub struct Host { pub id: String, pub name: String, pub group_id: Option<String>,
    pub address: String, pub port: u16, pub username: Option<String>,
    pub auth: HostAuth, pub route: HostRoute, pub options: HostOptions,
    pub created_at: i64, pub updated_at: i64 }
pub enum HostAuth { Password, Credential { credential_id: String }, None } // Password 时密码存 secrets: owner=host字段 "password"
pub enum HostRoute { Direct, Jump { host_ids: Vec<String> }, Proxy { kind: ProxyKind, host: String, port: u16, username: Option<String>, password: bool /*secret 有无*/ }, ProxyCommand(String) }
pub struct HostOptions { pub keepalive_secs: u32, pub legacy_algorithms: bool, pub charset: String, pub backspace: String, pub totp: bool, pub login_commands: Vec<String>, ... }
pub struct Group { pub id: String, pub parent_id: Option<String>, pub name: String, pub sort: i64 }
pub struct Credential { pub id: String, pub name: String, pub kind: CredentialKind /*Password, Key, Agent*/, pub username: Option<String>,
    pub key_algorithm: Option<String>, pub public_key: Option<String>, pub has_passphrase: bool, ... }
pub struct ForwardRule { ... } // 可选：端口转发规则表，先留模型/CRUD
pub struct KnownHostRecord { pub host: String, pub port: u16, pub key_type: String, pub public_key: String, pub fingerprint: String, pub added_at: i64 }
pub struct ProxySettings { ... } // 可选（应用级代理）
```

Vault API：
```rust
pub struct Vault { /* Connection/Store + 加密密钥状态 */ }
impl Vault {
    pub fn open(data_dir: &Path) -> Result<Self>;                     // 打开/建库；若已存在钥匙串包裹则尝试自动解锁
    pub fn open_in_memory_for_tests() -> Result<Self>;                // 可选
    pub fn is_locked(&self) -> bool;
    pub fn unlock_with_password(&mut self, password: &str) -> Result<()>;
    pub fn unlock_with_keychain(&mut self) -> Result<()>;
    pub fn enable_master_password(&mut self, password: &str) -> Result<()>;   // 已解锁状态下
    pub fn change_master_password(&mut self, old: &str, new: &str) -> Result<()>;
    pub fn disable_master_password(&mut self, password: &str) -> Result<()>;
    pub fn lock(&mut self);                                           // zeroize DEK/缓存
    pub fn keychain_available(&self) -> bool;
    // CRUD（未解锁时对 secret 操作返回 VaultLocked；元数据读写可按设计允许/要求解锁）
    pub fn list_hosts(&self) -> Result<Vec<Host>>;
    pub fn get_host(&self, id: &str) -> Result<Option<Host>>;
    pub fn upsert_host(&mut self, host: &Host) -> Result<()>;
    pub fn delete_host(&mut self, id: &str) -> Result<()>;
    // groups / credentials / known_hosts / forwards / settings 同理
    pub fn set_secret(&mut self, owner_kind: &str, owner_id: &str, field: &str, value: &str) -> Result<()>;
    pub fn get_secret(&self, owner_kind: &str, owner_id: &str, field: &str) -> Result<Option<Zeroizing<String>>>;
    pub fn delete_secret(&mut self, owner_kind: &str, owner_id: &str, field: &str) -> Result<()>;
    pub fn has_secret(&self, owner_kind: &str, owner_id: &str, field: &str) -> Result<bool>;
    pub fn import_credential_key(&mut self, id: &str, key_text: &str, passphrase: Option<&str>) -> Result<()>; // 可选：私钥也加密存入 secrets（field="private_key"）
}
```

加密要求：
- **信封加密**：解锁时生成/解包 32 字节随机 DEK；DEK 的包裹存 `vault_meta` 表：
  - `keychain_wrap`：用 OS 钥匙串中的 32 字节随机 KEK（base64 存 keyring，service `"lilac"`，account `"vault-dek"` 或每个 vault 唯一）通过 XChaCha20-Poly1305 包裹 DEK；
  - `password_wrap`：Argon2id(主密码, 16B salt, m=64MiB, t=3, p=1) → KEK → XChaCha20-Poly1305 包裹 DEK；保存 KDF 参数/版本以便未来升级。
  - 两条包裹可并存；`unlock_with_keychain` 无钥匙串/无包裹时返回清晰错误；`unlock_with_password` 密码错误返回错误；主密码首次设置时若钥匙串可用则同时写入钥匙串包裹；无钥匙串环境（Linux 无 Secret Service）自动以主密码模式工作。
- **逐字段加密**：`secrets(owner_kind, owner_id, field, nonce BLOB(24), ciphertext BLOB, key_version, updated_at, PRIMARY KEY(owner_kind, owner_id, field))`；XChaCha20-Poly1305，随机 24B nonce，AAD = `format!("lilac-v1|{owner_kind}|{owner_id}|{field}")`；密文包含 tag（crate 的 encrypt 输出）。
- **SQLite**：WAL 模式、`PRAGMA foreign_keys=ON`、`user_version` 迁移；`hosts/groups/credentials/known_hosts/forwards/settings/vault_meta/secrets` 表；`STRICT` 可选；元数据 Upsert 事务。数据库文件 `vault.db`（数据目录由调用方传入；默认 `%APPDATA%/lilac` 或 `~/.local/share/lilac` 由 UI 决定）。
- **KeyStore 抽象**：`trait KeyStore: Send + Sync { fn get(&self, account: &str) -> Result<Option<Vec<u8>>>; fn set(...); fn delete(...); fn available(&self) -> bool; }`；`SystemKeyStore` 用 `keyring::Entry`（注意 keyring 4.x API：`Entry::new(service, user)` 等，先看文档/源码）；`MemoryKeyStore` 给测试。若 `keyring` API 在本机 Linux 无 D-Bus 时返回错误，`available()` 返回 false 并优雅回退，不 panic。
- **安全细节**：DEK/明文用 `Zeroizing`；`lock()` 清零并丢弃 DEK，之后 secret 操作返回 `VaultError::Locked`；错误信息不含秘密；`Debug` 不打印秘密；测试扫描 `vault.db` 字节确认明文秘密不存在（含 WAL 文件 checkpoint 后；可用 `PRAGMA wal_checkpoint(TRUNCATE)` 或在测试中检查主 db 文件）。
- **测试**：建库/重开持久化；主密码设置/解锁/错误密码/修改密码（旧密码失效、新密码可解、秘密仍可读）；钥匙串包裹（MemoryKeyStore）；锁定/解锁；secret 往返/CJK/空值/删除/has；篡改密文或 nonce 导致解密失败；AAD 绑定（把密文移到别的字段失败）；主机/分组/凭据 CRUD；并发/事务基本；Windows 条件编译（keyring 默认在 Windows 使用 Credential Manager，Linux 用 Secret Service，由 keyring crate feature 处理）。

## 6. `lilac-import`（Agent: import-core）

职责：从 PuTTY / WinSCP / OpenSSH 导入会话、主机密钥与私钥；输出独立数据结构（不依赖 vault）。

```rust
pub struct ImportedHost { pub name: String, pub protocol: ImportedProtocol, pub address: String, pub port: u16,
    pub username: Option<String>, pub group_path: Vec<String>,
    pub key_path: Option<PathBuf>, pub proxy: Option<ImportedProxy>, pub jump_host: Option<String>,
    pub source: ImportSource, pub warnings: Vec<String> }
pub enum ImportedProtocol { Ssh, Telnet, Serial, Other }
pub enum ImportSource { Putty, WinScp, OpenSsh, ... }
pub struct ImportedProxy { pub kind: ProxyKind /*Socks5,Http,Other*/, pub host: String, pub port: u16, pub username: Option<String> }
pub struct ImportedKey { pub name: String, pub openssh_private_key: Zeroizing<String>, pub public_key: Option<String>, pub comment: Option<String>, pub was_passphrase_protected: bool }
pub struct ImportedKnownHost { pub host: String, pub port: u16, pub key_type: String, pub public_key: String }

pub fn parse_putty_reg(reg_text: &str) -> Result<Vec<ImportedHost>>;           // .reg 导出（UTF-16LE/UTF-8）
pub fn parse_putty_session_file(text: &str, name: &str) -> Result<Option<ImportedHost>>; // ~/.putty/sessions/*
pub fn parse_winscp_ini(text: &str) -> Result<Vec<ImportedHost>>;              // [Sessions\...] sections
pub fn parse_openssh_config(text: &str) -> Vec<ImportedHost>;                  // Host blocks, 常用字段
pub fn parse_known_hosts(text: &str) -> Vec<ImportedKnownHost>;                // 明文主机（哈希主机可选跳过/警告）
pub fn import_private_key(text: &str, passphrase: Option<&str>) -> Result<ImportedKey>; // 支持 OpenSSH/PEM/PPK(v2,v3)，输出 OpenSSH 格式（PPK 通过 russh::keys::PrivateKey::from_ppk 转换）
#[cfg(windows)] pub fn read_putty_sessions_from_registry() -> Result<Vec<ImportedHost>>;
#[cfg(windows)] pub fn read_winscp_ini_from_appdata() -> Result<Option<String>>;
```
- 解析要健壮：PuTTY `.reg` 是 UTF-16LE（含 BOM）或 UTF-8，键名大小写、转义（`\\`、`\"`、十六进制 `hex(7):` 等值类型可忽略非字符串）；PuTTY 字段：`HostName`（可能含 `user@host`）、`PortNumber`、`UserName`、`PublicKeyFile`、`Protocol`、`ProxyHost/ProxyPort/ProxyUsername/ProxyMethod`（0 none/1 socks4/2 socks5/3 http/4 telnet/5 local）、`ProxyTelnetCommand`、`PortForwardings`（可保留为 warning 或字符串）、`TerminalType` 等；跳过 `Default Settings` 与非 SSH/Telnet。
- WinSCP ini：段名 `[Sessions\<name>]` 或 `[Sessions/<name>]`；字段 `HostName`、`PortNumber`、`UserName`、`FSProtocol`（0 SCP/1 SFTP? 以实际为准，仅导入 SFTP/SCP 即可）、`PublicKeyFile`、`ProxyMethod`（0 none/1 socks4/2 socks5/3 http）、`ProxyHost/ProxyPort/ProxyUsername`、`Tunnel`（跳板 `user@host:port`）、`HostKey`（known_hosts 行可解析）；**不读取/不解密保存的密码**，在 warnings 里提示。
- OpenSSH config：支持 `Host` 多个别名/通配符跳过、`HostName`、`User`、`Port`、`IdentityFile`（展开 `~`）、`ProxyJump`（单跳/多跳取首跳字符串）、`ProxyCommand` 可忽略并 warning、`Include` 不支持；`Host *` 跳过或作为默认不生成主机。
- `.ppk` 导入：调用 `russh::keys::PrivateKey::from_ppk(text, passphrase)` 得到私钥再 `to_openssh(LineEnding::LF)` 输出；OpenSSH 私钥用 `PrivateKey::from_openssh` 验证并标准化；加密密钥无口令时返回 `PassphraseRequired` 错误类别；RSA/Ed25519/ECDSA 都要支持，测试用 `russh::keys::PrivateKey::random`（或 `ssh_key::PrivateKey::random`）生成并编码为 OpenSSH/PPK（若 russh 提供 PPK 编码则用，否则 fixture 字符串）。
- 测试：为每类格式写 fixtures + 单元测试；含 `user@host` 拆分、端口默认 22、分组路径、代理映射、跳过不支持协议、`.reg` UTF-16LE 解码测试。

## 7. `lilac-terminal-view`（Agent: terminal-view，GPUI 组件 crate）

- 依赖 `gpui-kit` + `lilac-term`。实现 `TerminalView`（GPUI `Entity`/`Render`）：
  - 输入：`Arc<Mutex<TerminalEngine>>` 或通过 trait/channel 持有引擎；`TerminalView::new(engine: SharedEngine, callbacks, cx)`。`SharedEngine` 建议用 `Arc<std::sync::Mutex<TerminalEngine>>`（UI 线程内锁，feed 由后台线程调用后可 `cx.notify()`/`emit` 唤醒重绘；同时提供 `notify` 回调或 `Entity` 更新机制，避免死锁）。
  - 渲染：按等宽字体测量（`gpui_kit::font`/text system；字体族、字号、行高可配置），绘制单元格背景（默认/ANSI/真彩/反显/选区/搜索高亮）、文字（粗体/斜体/下划线/删除线/暗淡）、光标（块/竖线/下划线、闪烁可选简单实现）、宽字符占位不重复绘制、滚动偏移；仅重绘可见区；DPI 缩放正确；窗口大小变化时计算 cols/rows 并调用 `engine.resize`（通过回调通知 SSH 层）。
  - 键盘：拦截按键 → 构造 `lilac_term::KeyInput`（映射 GPUI `Keystroke` key 名：enter/escape/tab/backspace/space/up/down/left/right/home/end/pageup/pagedown/insert/delete/f1..f12/单个字符）→ `engine.encode_key` → 输出字节回调；快捷键处理（`⌘C/⌘V` 或 `Ctrl+Shift+C/V` 复制粘贴、`Shift+Insert` 粘贴、`⌘/Ctrl +/-/0` 字号、`Ctrl+Shift+F` 搜索）不应发送给远端；其他按键交给引擎；GPUI 文本输入/IME（`EntityInputHandler` trait；尽量实现，至少普通 Latin 输入 + 粘贴可用，IME 若 API 复杂可留 TODO 并文档说明）。
  - 剪贴板：`cx.read_from_clipboard()/write_to_clipboard(ClipboardItem::new_string(...))`；粘贴文本经 `engine.encode_paste` 发送；仅图片剪贴板时（`ClipboardItem` entries 含 Image 且无文本）按引擎当前模式发 Ctrl+V（`KeyInput { key: "v", ctrl: true,.. }` 经 `encode_key`）——供本地/远端编码代理读取图片；处理 `TerminalEvent::ClipboardStore` → 写系统剪贴板（OSC 52 复制）。
  - 鼠标：左键拖选（字符/词/双击/三击/块选择可后续）、Shift+点击扩展、滚轮回滚（应用未捕获鼠标时）或经 `encode_mouse` 上报、右键菜单（复制/粘贴/全选/清除/搜索）、中键粘贴可选；应用开启鼠标追踪时左键/右键/滚轮上报，Shift+右键弹本地菜单。
  - 搜索条（可选基础实现：输入查询 + 上/下跳转 + 高亮通过 `snapshot` 选区/搜索标记）；字号缩放；焦点/失焦（focus 事件上报）。
  - 性能：本地 GPUI `canvas`/自绘 `Element` 或 `div` 固定尺寸布局，避免每帧分配大量字符串；快照不可变；不做每键全量 re-layout。
- 编译：`CARGO_TARGET_DIR=/tmp/opencode/target-ui cargo check -p lilac-terminal-view`（Linux 有 X11/Wayland 头但无显示，仅编译检查）。可写不依赖窗口的纯逻辑测试（键映射/颜色映射）。API 需在 crate 根导出清晰，app-shell 会对接。

## 8. 根应用 `src/`（Agent: app-shell）与主题

- 拥有 `src/`（`main.rs`、`theme.rs`、`app.rs`、`workspace.rs`、`hosts.rs`、`sftp_view.rs`、`dialogs.rs` 等），可修改根 `Cargo.toml` 的 `[dependencies]`（不要动 `[workspace]`/`[workspace.dependencies]`/profile）。
- **白紫主题**（默认 Lavender Light，另做 Lavender Dark）：见 `docs/research.md` §5.6 色板：background `#FAF8FF`、surface `#FFFFFF`、muted/secondary `#F3EFFF`、foreground `#1E1A2E`、muted_foreground `#6B6580`、primary `#6D4AFF`（hover `#5B38EB`、active `#4C2CD6`）、accent `#EDE7FF`、accent_foreground `#4B2FC8`、border `#E6DFF7`、input `#DDD4F2`、ring `#8B6CFF`、selection `#DCD1FF`、success `#22A06B`、warning `#E08A1E`、danger `#DC4C64`。用 gpui-kit 的 `Theme::update` / `ThemeConfig`/语义 token 设置并确保组件一致（先读 `~/.cargo/registry/src/*/gpui-component-1.0.0/src/theme/` 源码确认 API；不要凭空猜 API）。
- 主界面（先静态/内存 mock 可运行，再逐步接真实 crate；其他 crate 由 agent 并行实现，接口见本文件；如接口不一致由 lead 最终集成）：
  - 左侧栏：顶部 logo「Lilac」+ 分段图标（主机 / 凭据 / 代理或设置）；主机树（分组、搜索框、新建按钮、右键菜单）；底部当前用户/锁定按钮。
  - 标签栏：终端标签、SFTP 标签、设置/欢迎页；关闭按钮；标签切换；可先单标签工作区。
  - 欢迎/空状态：最近连接、快速连接输入框（`user@host:port`）、新建连接按钮。
  - 新建/编辑主机对话框：名称、地址、端口（默认 22）、用户名、认证（密码 / 使用凭据 / 无密码）、连接方式（直连 / SSH 跳板 / SOCKS5 或 HTTP 代理 / 代理命令）、高级折叠（保活、旧算法、编码、退格、TOTP）。保存到 `lilac_vault::Vault`（未解锁/无钥匙串时的解锁页）。
  - 解锁页：主密码输入（若启用/无钥匙串）、创建主密码提示、错误提示。
  - 首次连接主机密钥确认对话框（展示 SHA256 指纹/密钥类型，允许/拒绝）。
  - SFTP 双栏视图：左侧本地目录（路径栏、列表：名称/大小/修改时间/类型、刷新/上级/新建目录/重命名/删除），右侧远端（同上，经 SFTP 列目录），中间上传/下载按钮或拖放，底部传输队列（进度条/速度/ETA/取消）。先实现列表与队列 UI，真实 I/O 由 `lilac-sftp` 提供；无法连接时展示清晰错误。
  - 终端页：使用 `lilac_term_view::TerminalView` 嵌入（其 API 见 §7；若尚未 ready，先留接口占位），连接状态栏（主机、延迟、编码、终端尺寸）。
  - 设置页：主题（浅/深/跟随系统）、字体与终端字号、SFTP 并行数等（写入 vault settings 或本地设置）。
- 交互真实优先：能跑通“新建主机（密码）→ 双击连接 → 自动登录 → 终端可交互”“打开 SFTP 浏览/传输”最小闭环（接入 lilac-ssh / lilac-sftp / lilac-vault / lilac-term-view 后）。
- 编译检查：`CARGO_TARGET_DIR=/tmp/opencode/target-ui cargo check`（首次全量编译 GPUI 较久，耐心等待；不要重复启动多个编译）。
- 不要修改 `crates/`（发现需要变更写入汇报）。

## 9. Windows 构建（Agent: windows-build）

- 拥有 `.cargo/`、`build.rs`、`packaging/`、`scripts/`、`.github/`、`docs/build-windows.md`、`rust-toolchain.toml`。
- 目标：确定并验证 **在本 Linux 主机上交叉编译 Windows x64 版** 的最佳路径，并准备原生 Windows 构建脚本/CI：
  1. 首选尝试 `x86_64-pc-windows-gnu`（已装 target + mingw-w64 gcc；先 `cargo check --target x86_64-pc-windows-gnu` 根占位应用，独立 `CARGO_TARGET_DIR=/tmp/opencode/target-win`；用 `ring` 后端）。记录 gpui/gpui-windows/wgpu/windows crate 是否能在 GNU 下编译通过；若失败记录首个错误。
  2. 备选 `x86_64-pc-windows-msvc` + `cargo-xwin`（`cargo install cargo-xwin`，需要 clang-cl/lld-link；可下载 `cargo xwin build`）。验证并记录。
  3. 若两者在本机都暂不可行，找出具体阻塞（如 gpui 仅支持 MSVC、需要 Windows SDK 等）并写出在原生 Windows 上构建/运行步骤、CI workflow（windows-latest：安装 Rust stable、`cargo build --release`、上传产物），并写出 Linux 侧当前可行替代验证（`cargo check` for windows target 的最小集合等）。
- 为 Windows 产出：
  - `build.rs`：在 `cfg(windows)` 下用 `winresource`（或 `embed-resource`）嵌入 `lilac.ico` 与应用 manifest（PerMonitorV2 DPI、Common Controls v6、UTF-8 codepage、长路径）；`packaging/windows/lilac.manifest`、生成/提供 `assets/icon.ico`（可用 Python/PIL 或 ImageMagick 生成简单紫白图标；没有工具就写 SVG 并脚本生成 ICO）。
  - `.cargo/config.toml`：Windows GNU 的静态 CRT 设置（如 `[target.x86_64-pc-windows-gnu] rustflags = ["-C","target-feature=+crt-static"]`，需验证不影响 gpui/wgpu；不行就注释说明）。
  - `scripts/build-windows.ps1`（原生 Windows：cargo build --release，输出 `dist/lilac.exe` + 可选便携 zip）、`scripts/build-linux.sh`、`scripts/build-windows-cross.sh`（如本机可行）、`.github/workflows/windows.yml`（windows-latest 构建 + 上传 artifact + 可选运行单元测试）、`.github/workflows/linux.yml`。
  - `docs/build-windows.md`：先决条件（VS Build Tools C++、Windows SDK、Rust stable、WebView 无需、DirectX 11）、调试方法、体积测量、常见错误。
  - 若根 `Cargo.toml` 需要加 `[build-dependencies] winresource`，可以加（仅加这一处），不要动其他依赖/workspace。
- 提醒：GPUI Windows 使用 DirectX 11/DirectWrite；不要引入需要 WebView2 的依赖；不要用 UPX。

## 10. 集成与验收（lead 负责最终收口）

- 每完成一个 crate：`cargo test -p <crate>` 通过；`cargo check -p <crate> --target x86_64-pc-windows-gnu` 尽力通过。
- lead 负责跨 crate 适配、真实 sshd/sftp 集成测试、总 `cargo check`/`cargo build --release`、体积测量、最终验收。
- 命令行/测试数据目录：`LILAC_DATA_DIR` 可覆盖数据目录（默认 `%APPDATA%/lilac` 或 `~/.local/share/lilac`）。
