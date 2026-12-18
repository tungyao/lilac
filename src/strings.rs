//! 简体中文界面文案集中处（为后续 i18n 预留：替换为查表函数即可）。
#![allow(dead_code)]

pub const APP_NAME: &str = "Lilac";
pub const APP_TAGLINE: &str = "SSH / SFTP 工作台";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod sidebar {
    pub const TAB_HOSTS: &str = "主机";
    pub const TAB_CREDENTIALS: &str = "凭据";
    pub const TAB_FORWARDS: &str = "转发";
    pub const SEARCH_HOSTS: &str = "搜索主机、地址或分组…";
    pub const SEARCH_CREDENTIALS: &str = "搜索凭据…";
    pub const SEARCH_FORWARDS: &str = "搜索转发规则…";
    pub const NEW_HOST: &str = "新建主机";
    pub const NEW_CREDENTIAL: &str = "新建凭据";
    pub const NEW_FORWARD: &str = "新建转发";
    pub const UNGROUPED: &str = "未分组";
    pub const NO_HOSTS: &str = "还没有主机";
    pub const NO_HOSTS_HINT: &str = "点击上方 + 新建第一个 SSH 主机";
    pub const NO_MATCH: &str = "没有匹配的结果";
    pub const NO_CREDENTIALS: &str = "还没有保存的凭据";
    pub const NO_CREDENTIALS_HINT: &str = "保存密码、私钥或使用 SSH Agent";
    pub const NO_FORWARDS: &str = "还没有端口转发规则";
    pub const NO_FORWARDS_HINT: &str = "创建本地、远程或动态 SOCKS5 转发";
    pub const VAULT_LOCKED: &str = "保险库已锁定";
    pub const VAULT_UNLOCKED: &str = "保险库已解锁";
    pub const LOCK: &str = "锁定保险库";
    pub const UNLOCK: &str = "解锁保险库";
    pub const SETTINGS: &str = "设置";
    pub const TOGGLE_THEME: &str = "切换浅色 / 深色主题";

    pub const CTX_CONNECT: &str = "连接";
    pub const CTX_OPEN_SFTP: &str = "打开 SFTP";
    pub const CTX_EDIT: &str = "编辑";
    pub const CTX_DUPLICATE: &str = "创建副本";
    pub const CTX_DELETE: &str = "删除";
    pub const CTX_COPY_ADDRESS: &str = "复制地址";
}

pub mod tabs {
    pub const WELCOME: &str = "欢迎";
    pub const SETTINGS: &str = "设置";
    pub const NEW_HOST: &str = "新建主机…";
    pub const NEW_HOST_SHORT: &str = "新建主机";
    pub const OPEN_SFTP: &str = "打开 SFTP";
    pub const QUICK_CONNECT: &str = "快速连接";
    pub const CLOSE: &str = "关闭标签页";
    pub const MORE: &str = "新建标签页";
    pub const TERMINAL: &str = "终端";
    pub const SFTP: &str = "SFTP";
}

pub mod welcome {
    pub const BADGE: &str = "现代 SSH 与 SFTP 工作台";
    pub const SUBTITLE: &str =
        "连接远程主机、管理加密凭据、在双栏文件管理器里传输文件——快速、轻巧、优雅。";
    pub const QUICK_CONNECT_LABEL: &str = "快速连接";
    pub const QUICK_CONNECT_PLACEHOLDER: &str = "user@host[:port]，例如 root@10.0.0.8:22";
    pub const CONNECT: &str = "连接";
    pub const NEW_HOST: &str = "新建主机";
    pub const OPEN_SFTP: &str = "打开 SFTP";
    pub const RECENT_TITLE: &str = "最近连接";
    pub const RECENT_EMPTY: &str = "还没有最近连接，输入一个地址开始，或创建新主机。";
    pub const RECENT_CLEAR: &str = "清空";
    pub const FEATURE_VAULT_TITLE: &str = "本地加密保险库";
    pub const FEATURE_VAULT_DESC: &str = "密码与私钥逐字段加密保存，支持主密码与系统钥匙串。";
    pub const FEATURE_SFTP_TITLE: &str = "双栏 SFTP 传输";
    pub const FEATURE_SFTP_DESC: &str =
        "WinSCP 风格本地 / 远程双栏，分块并行、断点续传与队列进度。";
    pub const FEATURE_TERM_TITLE: &str = "现代终端体验";
    pub const FEATURE_TERM_DESC: &str =
        "真彩色、OSC 52 复制、Kitty 键盘协议，适配 opencode 等 TUI 工具。";
    pub const QUICK_HINTS: &str = "快捷键：Ctrl+K 命令面板 · Ctrl+Shift+N 新建主机 · Ctrl+P 聚焦快速连接 · Ctrl+Shift+S 打开 SFTP";
}

pub mod status {
    pub const READY: &str = "就绪";
    pub const DISCONNECTED: &str = "未连接";
    pub const CONNECTING: &str = "正在连接…";
    pub const AUTHENTICATING: &str = "正在认证…";
    pub const CONNECTED: &str = "已连接";
    pub const CLOSED: &str = "连接已断开";
    pub const FAILED: &str = "连接失败";
    pub const NO_SESSION: &str = "无活动会话";
    pub const DEFAULT_ENCODING: &str = "UTF-8";
}

pub mod host_dialog {
    pub const NEW_TITLE: &str = "新建主机";
    pub const EDIT_TITLE: &str = "编辑主机";
    pub const SECTION_BASIC: &str = "基本信息";
    pub const SECTION_AUTH: &str = "认证";
    pub const SECTION_ROUTE: &str = "连接方式";
    pub const SECTION_ADVANCED: &str = "高级选项";
    pub const NAME: &str = "名称";
    pub const NAME_PLACEHOLDER: &str = "例如：生产 Web 服务器";
    pub const GROUP: &str = "分组";
    pub const GROUP_PLACEHOLDER: &str = "选择或输入分组名，留空为未分组";
    pub const ADDRESS: &str = "地址";
    pub const ADDRESS_PLACEHOLDER: &str = "主机名或 IP，例如 10.0.0.8";
    pub const PORT: &str = "端口";
    pub const USERNAME: &str = "用户名";
    pub const USERNAME_PLACEHOLDER: &str = "例如 root";
    pub const AUTH_PASSWORD: &str = "密码";
    pub const AUTH_CREDENTIAL: &str = "使用凭据";
    pub const AUTH_NONE: &str = "无密码";
    pub const PASSWORD: &str = "密码";
    pub const PASSWORD_PLACEHOLDER: &str = "留空则连接时询问";
    pub const PASSWORD_HINT: &str = "密码会加密保存到保险库；留空则在首次连接时弹出输入框。";
    pub const CREDENTIAL: &str = "选择凭据";
    pub const NO_CREDENTIALS: &str = "还没有可用凭据，请先在「凭据」面板中创建。";
    pub const NONE_HINT: &str = "不保存密码：连接时依次尝试 SSH Agent、none 认证或默认密钥。";
    pub const ROUTE_DIRECT: &str = "直连";
    pub const ROUTE_JUMP: &str = "SSH 跳板";
    pub const ROUTE_PROXY: &str = "代理";
    pub const ROUTE_PROXY_COMMAND: &str = "ProxyCommand";
    pub const JUMP_HINT: &str = "按顺序选择跳板主机（可多选，将按主机列表顺序逐跳连接）：";
    pub const JUMP_EMPTY: &str = "没有其他主机可用作跳板。";
    pub const PROXY_KIND_SOCKS5: &str = "SOCKS5";
    pub const PROXY_KIND_HTTP: &str = "HTTP CONNECT";
    pub const PROXY_HOST: &str = "代理地址";
    pub const PROXY_USERNAME: &str = "代理用户名（可选）";
    pub const PROXY_PASSWORD: &str = "代理密码（可选）";
    pub const PROXY_COMMAND_PLACEHOLDER: &str = "例如：nc %h %p";
    pub const KEEPALIVE: &str = "保活间隔（秒）";
    pub const KEEPALIVE_HINT: &str = "0 表示关闭；建议 30–60 秒";
    pub const LEGACY_ALGORITHMS: &str = "允许旧版算法";
    pub const LEGACY_HINT: &str = "兼容老设备：启用 CBC / SHA-1 类算法（仅对此主机生效）";
    pub const CHARSET: &str = "字符编码";
    pub const BACKSPACE: &str = "退格键发送";
    pub const TOTP: &str = "启用 TOTP 动态口令";
    pub const TOTP_SECRET: &str = "TOTP 密钥（Base32）";
    pub const TOTP_SECRET_PLACEHOLDER: &str = "例如 JBSWY3DPEHPK3PXP";
    pub const LOGIN_COMMANDS: &str = "登录后执行命令";
    pub const LOGIN_COMMANDS_PLACEHOLDER: &str = "多条命令用 ; 分隔";
    pub const TEST: &str = "测试连接";
    pub const SAVE: &str = "保存主机";
    pub const CANCEL: &str = "取消";
    pub const ERR_ADDRESS: &str = "请填写主机地址。";
    pub const ERR_PORT: &str = "端口必须是 1–65535 之间的数字。";
    pub const ERR_CREDENTIAL: &str = "请选择一个凭据，或先新建凭据。";
    pub const ERR_PROXY_HOST: &str = "请填写代理地址与有效端口。";
    pub const ERR_PROXY_CMD: &str = "请填写 ProxyCommand 命令。";
}

pub mod credential_dialog {
    pub const NEW_TITLE: &str = "新建凭据";
    pub const EDIT_TITLE: &str = "编辑凭据";
    pub const NAME: &str = "名称";
    pub const NAME_PLACEHOLDER: &str = "例如：生产服务器密码 / 部署密钥";
    pub const KIND: &str = "类型";
    pub const KIND_PASSWORD: &str = "密码";
    pub const KIND_KEY: &str = "私钥";
    pub const KIND_AGENT: &str = "SSH Agent";
    pub const USERNAME: &str = "用户名";
    pub const USERNAME_PLACEHOLDER: &str = "可选，使用凭据时默认填入";
    pub const PASSWORD: &str = "密码";
    pub const PASSWORD_PLACEHOLDER: &str = "输入要保存的密码";
    pub const PRIVATE_KEY: &str = "私钥内容";
    pub const PRIVATE_KEY_PLACEHOLDER: &str = "粘贴 OpenSSH / PEM / PPK 私钥，或从文件导入";
    pub const KEY_PASSPHRASE: &str = "私钥口令（可选）";
    pub const KEY_PASSPHRASE_PLACEHOLDER: &str = "如果私钥已加密，请填写口令";
    pub const IMPORT_FILE: &str = "从文件导入";
    pub const IMPORT_FILE_PLACEHOLDER: &str = "私钥文件路径，例如 ~/.ssh/id_ed25519";
    pub const AGENT_HINT: &str =
        "使用系统 SSH Agent（Unix：SSH_AUTH_SOCK；Windows：OpenSSH Agent / Pageant）。";
    pub const SAVE: &str = "保存凭据";
    pub const CANCEL: &str = "取消";
    pub const ERR_NAME: &str = "请填写凭据名称。";
    pub const ERR_PASSWORD: &str = "请填写要保存的密码。";
    pub const ERR_KEY: &str = "请粘贴私钥内容或从文件导入。";
    pub const ERR_FILE: &str = "无法读取私钥文件：";
    pub const PUBLIC_KEY: &str = "公钥";
    pub const COPY_PUBLIC_KEY: &str = "复制公钥";
    pub const GENERATE_KEY: &str = "生成 Ed25519 密钥";
    pub const GENERATED_NOTE: &str = "已生成新的 Ed25519 密钥对，保存后即可使用。";
}

pub mod unlock {
    pub const TITLE: &str = "解锁 Lilac 保险库";
    pub const SUBTITLE: &str = "输入主密码以解密已保存的主机与凭据。";
    pub const PASSWORD_PLACEHOLDER: &str = "主密码";
    pub const UNLOCK: &str = "解锁";
    pub const KEYCHAIN: &str = "使用系统钥匙串解锁";
    pub const NOTE: &str = "主密码仅保存在本机；忘记主密码将无法恢复保险库中的秘密。";
    pub const ERR_EMPTY: &str = "请输入主密码。";
    pub const SETUP_TITLE: &str = "设置主密码";
    pub const SETUP_SUBTITLE: &str = "设置后，每次启动或解锁保险库时都需要输入此密码。";
    pub const SETUP_PASSWORD: &str = "新主密码（至少 8 位）";
    pub const SETUP_CONFIRM: &str = "确认主密码";
    pub const SETUP_SAVE: &str = "启用主密码";
    pub const ERR_SHORT: &str = "主密码至少需要 8 个字符。";
    pub const ERR_MISMATCH: &str = "两次输入的主密码不一致。";
    pub const DISABLE_TITLE: &str = "关闭主密码";
    pub const DISABLE_SUBTITLE: &str = "输入当前主密码以关闭主密码保护。";
    pub const DISABLE_CONFIRM: &str = "关闭主密码";
    pub const SECURITY_TITLE: &str = "保险库与主密码";
    pub const SECURITY_DESC: &str = "秘密字段经逐字段加密后保存在本地保险库中。主密码是可选的额外保护；启用后，启动或锁定后需要输入主密码（或使用系统钥匙串）解锁。";
    pub const ENABLE_MASTER: &str = "设置主密码";
    pub const DISABLE_MASTER: &str = "关闭主密码";
    pub const MASTER_ON: &str = "已启用主密码保护";
    pub const MASTER_OFF: &str = "未启用主密码（自动解锁）";
    pub const LOCK_NOW: &str = "立即锁定";
    pub const UNLOCKED_STATE: &str = "保险库已解锁";
}

pub mod sftp {
    pub const LOCAL: &str = "本地";
    pub const REMOTE: &str = "远程";
    pub const UP: &str = "上级目录";
    pub const REFRESH: &str = "刷新";
    pub const NEW_FOLDER: &str = "新建文件夹";
    pub const RENAME: &str = "重命名";
    pub const DELETE: &str = "删除";
    pub const UPLOAD: &str = "上传 →";
    pub const DOWNLOAD: &str = "← 下载";
    pub const UPLOAD_TO_REMOTE: &str = "上传到远端";
    pub const DOWNLOAD_TO_LOCAL: &str = "下载到本地";
    pub const COPY_PATH: &str = "复制路径";
    pub const CHECKSUM_TITLE: &str = "计算校验值";
    pub const CHECKSUM_MD5: &str = "计算 MD5";
    pub const CHECKSUM_SHA1: &str = "计算 SHA-1";
    pub const CHECKSUM_SHA256: &str = "计算 SHA-256";
    pub const COPY_ALL: &str = "复制全部";
    pub const CLOSE: &str = "关闭";
    pub const HIDDEN: &str = "显示隐藏文件";
    pub const PATH_PLACEHOLDER: &str = "输入路径并回车跳转";
    pub const COL_NAME: &str = "名称";
    pub const COL_SIZE: &str = "大小";
    pub const COL_MODIFIED: &str = "修改时间";
    pub const COL_TYPE: &str = "类型 / 权限";
    pub const EMPTY_DIR: &str = "空目录";
    pub const PARENT_DIR: &str = "..";
    pub const QUEUE_TITLE: &str = "传输队列";
    pub const QUEUE_EMPTY: &str = "暂无传输任务 — 选择文件后点击「上传」或「下载」";
    pub const CLEAR_DONE: &str = "清除已完成";
    pub const CANCEL_ALL: &str = "全部取消";
    pub const VERIFY_TOGGLE: &str = "传输后校验";
    pub const VERIFY_OK: &str = "已校验";
    pub const VERIFY_CHECKING: &str = "校验中…";
    pub const VERIFY_PENDING: &str = "待校验";
    pub const VERIFY_MISMATCH: &str = "校验不一致";
    pub const VERIFY_UNAVAILABLE: &str = "无法校验";
    pub const VERIFY_SKIPPED: &str = "未校验";
    pub const NEW_FOLDER_TITLE: &str = "新建文件夹";
    pub const RENAME_TITLE: &str = "重命名";
    pub const DELETE_TITLE: &str = "确认删除";
    pub const NEW_FOLDER_PLACEHOLDER: &str = "文件夹名称";
    pub const RENAME_PLACEHOLDER: &str = "新名称";
    pub const CREATE: &str = "创建";
    pub const CONFIRM: &str = "确定";
    pub const CANCEL: &str = "取消";
    pub const DEMO_SESSION: &str = "演示会话";
    pub const CONNECTED_TO: &str = "已连接";
    pub const NOT_CONNECTED: &str = "未连接远端主机";
    pub const SELECT_LOCAL_FIRST: &str = "请先在本地面板选择要上传的文件。";
    pub const SELECT_REMOTE_FIRST: &str = "请先在远程面板选择要下载的文件。";
    pub const TRANSFER_STARTED_UPLOAD: &str = "已加入上传队列";
    pub const TRANSFER_STARTED_DOWNLOAD: &str = "已加入下载队列";
    pub const DONE: &str = "已完成";
    pub const FAILED: &str = "失败";
    pub const CANCELED: &str = "已取消";
    pub const RUNNING: &str = "传输中";
    pub const BOOKMARKS: &str = "书签";
    pub const ADD_BOOKMARK: &str = "加入书签";
    pub const REMOVE_BOOKMARK: &str = "移除书签";
    pub const ADD_CURRENT_BOOKMARK: &str = "将当前目录加入书签";
    pub const REMOVE_CURRENT_BOOKMARK: &str = "移除当前目录书签";
    pub const BOOKMARK_NAME_TITLE: &str = "添加目录书签";
    pub const BOOKMARK_NAME_PLACEHOLDER: &str = "书签名称";
    pub const BOOKMARKS_EMPTY: &str = "暂无书签：在目录上右键可「加入书签」";
    pub const BOOKMARK_CURRENT: &str = "当前";
}

pub mod palette {
    pub const PLACEHOLDER: &str = "搜索标签页、主机、书签或命令…";
    pub const GROUP_TABS: &str = "标签页";
    pub const GROUP_HOSTS: &str = "主机";
    pub const GROUP_BOOKMARKS: &str = "目录书签";
    pub const GROUP_ACTIONS: &str = "命令";
    pub const OPEN_TERMINAL: &str = "打开终端";
    pub const OPEN_SFTP: &str = "打开 SFTP";
    pub const NEW_HOST: &str = "新建主机";
    pub const NEW_CREDENTIAL: &str = "新建凭据";
    pub const NEW_FORWARD: &str = "新建转发";
    pub const QUICK_CONNECT: &str = "快速连接";
    pub const OPEN_WELCOME: &str = "欢迎页";
    pub const OPEN_SETTINGS: &str = "设置";
    pub const OPEN_SYNC_RECORDS: &str = "同步记录";
    pub const TOGGLE_THEME: &str = "切换浅色 / 深色主题";
    pub const CLOSE_TAB: &str = "关闭当前标签页";
    pub const LOCK_VAULT: &str = "锁定保险库";
    pub const ADD_LOCAL_BOOKMARK: &str = "将当前本地目录加入书签";
    pub const ADD_REMOTE_BOOKMARK: &str = "将当前远程目录加入书签";
    pub const REMOVE_LOCAL_BOOKMARK: &str = "移除当前本地目录书签";
    pub const REMOVE_REMOTE_BOOKMARK: &str = "移除当前远程目录书签";
    pub const HINT_NAV: &str = "↑↓ 选择";
    pub const HINT_ENTER: &str = "回车确认";
    pub const HINT_CLOSE: &str = "Esc 关闭";
    pub const NO_RESULTS: &str = "没有匹配的命令、主机或书签";
    pub const TITLEBAR_TRIGGER: &str = "命令面板";
}

pub mod settings {
    pub const TITLE: &str = "设置";
    pub const SUBTITLE: &str = "外观、终端、传输与导入";
    pub const APPEARANCE: &str = "外观";
    pub const THEME: &str = "主题";
    pub const UI_FONT_SIZE: &str = "界面字号";
    pub const TERMINAL_FONT_SIZE: &str = "终端字号";
    pub const TERMINAL_FONT_FAMILY: &str = "终端字体";
    pub const TERMINAL_FONT_PLACEHOLDER: &str = "留空使用系统等宽字体（如 JetBrains Mono）";
    pub const TRANSFER: &str = "终端与传输";
    pub const SFTP_PARALLEL: &str = "SFTP 并行传输数";
    pub const SFTP_PARALLEL_DESC: &str = "同一批次内同时传输的文件数量（1–10），默认 3。";
    pub const PROXY: &str = "应用网络代理";
    pub const PROXY_DESC: &str =
        "用于后续应用级网络请求（如更新检查）；SSH 主机代理在主机设置中单独配置。";
    pub const PROXY_DIRECT: &str = "直连";
    pub const PROXY_SYSTEM: &str = "跟随系统";
    pub const PROXY_HOST: &str = "代理地址";
    pub const PROXY_PORT: &str = "端口";
    pub const PROXY_USERNAME: &str = "用户名（可选）";
    pub const PROXY_PASSWORD: &str = "密码（可选）";
    pub const IMPORT: &str = "从 PuTTY / WinSCP / OpenSSH 导入";
    pub const IMPORT_DESC: &str = "把已有会话迁移到 Lilac：解析后预览并选择要导入的主机，不会导入 PuTTY/WinSCP 中保存的密码。";
    pub const IMPORT_PUTTY: &str = "从 PuTTY 导入";
    pub const IMPORT_WINSCP: &str = "从 WinSCP 导入";
    pub const IMPORT_OPENSSH: &str = "从 OpenSSH config 导入";
    pub const IMPORT_KNOWN_HOSTS: &str = "从 known_hosts 导入";
    pub const DATA: &str = "数据与安全";
    pub const DATA_DIR: &str = "数据目录";
    pub const COPY_PATH: &str = "复制路径";
    pub const ABOUT: &str = "关于 Lilac";
    pub const SAVE: &str = "保存设置";
    pub const SAVED: &str = "设置已保存";
    pub const RESET: &str = "恢复默认";
}

pub mod toasts {
    pub const HOST_SAVED: &str = "主机已保存";
    pub const HOST_DELETED: &str = "主机已删除";
    pub const HOST_DUPLICATED: &str = "已创建主机副本";
    pub const COPIED: &str = "已复制到剪贴板";
    pub const CREDENTIAL_SAVED: &str = "凭据已保存";
    pub const CREDENTIAL_DELETED: &str = "凭据已删除";
    pub const SETTINGS_SAVED: &str = "设置已保存";
    pub const LOCKED: &str = "保险库已锁定";
    pub const UNLOCKED: &str = "保险库已解锁";
    pub const CONNECTING: &str = "正在连接";
    pub const CONNECTED_MOCK: &str = "已连接到模拟会话";
    pub const DISCONNECTED: &str = "会话已断开";
    pub const PASSWORD_SAVED: &str = "密码已保存到保险库";
    pub const FORWARD_SAVED: &str = "转发规则已保存";
    pub const IMPORT_DONE: &str = "导入完成";
    pub const NOT_AVAILABLE: &str = "当前版本暂未接入该功能";
}
