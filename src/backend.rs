//! 本地存储适配层：对 `lilac-vault` 加密保险库的 UI 友好封装。
//!
//! - 元数据（主机、分组、凭据、转发、已知主机、设置）保存在 `vault.db`；
//! - 密码、私钥、口令、TOTP 密钥等经 XChaCha20-Poly1305 逐字段加密保存；
//! - 本模块负责 UI 模型（`crate::models`）与 `lilac_vault` 模型之间的双向映射，
//!   以及把英文 `VaultError` 转成面向用户的中文提示。
//!
//! 分组映射：UI 以分组名组织主机，保险库使用 `groups` 表（`Host.group_id`），
//! 因此保存主机会按需查找/创建同名分组；读取主机时把 `group_id` 还原为分组名。
//! 最近连接、转发规则名称等 UI 级附加数据以 JSON 形式存放在保险库 `settings` 表中。

use crate::bookmarks::DirectoryBookmark;
use crate::models::*;
use crate::runtime::now_ms;
use lilac_vault::{
    Credential as VaultCredential, CredentialKind as VaultCredentialKind,
    ForwardKind as VaultForwardKind, ForwardRule as VaultForwardRule, Group, Host as VaultHost,
    HostAuth as VaultHostAuth, HostOptions as VaultHostOptions, HostRoute as VaultHostRoute,
    KnownHostRecord, ProxyKind as VaultProxyKind, Vault, VaultError,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use zeroize::Zeroizing;

/// 数据目录：`LILAC_DATA_DIR` 环境变量优先，否则使用平台数据目录下的 `lilac`。
pub fn resolve_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("LILAC_DATA_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::data_dir()
        .map(|dir| dir.join("lilac"))
        .unwrap_or_else(|| PathBuf::from(".lilac"))
}

/// 保险库状态摘要（用于界面展示）。
#[derive(Clone, Debug)]
pub struct VaultInfo {
    pub locked: bool,
    pub has_master_password: bool,
    pub keychain_available: bool,
    pub mock: bool,
    pub data_dir: PathBuf,
    /// 保险库尚未配置任何保护方式（无钥匙串包裹且无主密码），需在进入前设置主密码。
    pub needs_setup: bool,
    /// 打开保险库失败时的错误信息。
    pub init_error: Option<String>,
}

/// 应用数据存储（`lilac-vault` 加密保险库）。
pub struct Store {
    vault: Option<Vault>,
    data_dir: PathBuf,
    settings_cache: SettingsUi,
    needs_setup: bool,
    keychain_available: bool,
    has_keychain_wrap: bool,
    has_master_password: bool,
    init_error: Option<String>,
    /// 打开/读取时遇到的问题（用于界面提示）。
    pub open_warning: Option<String>,
}

impl Store {
    /// 打开数据目录中的保险库（不存在则创建）。
    pub fn open(data_dir: &Path) -> Self {
        let _ = std::fs::create_dir_all(data_dir);
        let mut store = Self {
            vault: None,
            data_dir: data_dir.to_path_buf(),
            settings_cache: SettingsUi::default(),
            needs_setup: false,
            keychain_available: false,
            has_keychain_wrap: false,
            has_master_password: false,
            init_error: None,
            open_warning: None,
        };
        if let Err(err) = lilac_integrity::security_gate(Duration::ZERO) {
            let msg = format!("内存完整性校验失败，已阻止访问保险库：{}", err.message());
            store.init_error = Some(msg.clone());
            store.open_warning = Some(msg);
            return store;
        }
        match Vault::open(data_dir) {
            Ok(vault) => {
                store.vault = Some(vault);
                store.refresh_meta();
                store.settings_cache = store
                    .vault
                    .as_ref()
                    .map(load_settings_from_vault)
                    .unwrap_or_default();
                if let Some(vault) = &store.vault
                    && vault.is_locked()
                {
                    store.open_warning =
                        Some("保险库已锁定，请输入主密码或使用系统钥匙串解锁。".into());
                }
            }
            Err(err) => {
                let msg = open_error_message(&err, data_dir);
                store.init_error = Some(msg.clone());
                store.open_warning = Some(msg);
            }
        }
        store
    }

    pub fn is_mock(&self) -> bool {
        false
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// 执行用户态内存完整性校验（调试器/代码段哈希/RWX 扫描）。
    ///
    /// `fresh == true` 时强制重新扫描；否则允许使用极短缓存以减少凭据读取开销。
    pub fn check_integrity(&self, fresh: bool) -> Result<(), String> {
        let max_age = if fresh {
            Duration::ZERO
        } else {
            Duration::from_secs(2)
        };
        lilac_integrity::security_gate(max_age)
            .map(|_| ())
            .map_err(|err| format!("内存完整性校验失败：{}", err.message()))
    }

    /// `lilac-ssh` 的 `known_hosts` 文件路径（Lilac 自有文件，不写 `~/.ssh`）。
    pub fn known_hosts_path(&self) -> PathBuf {
        self.data_dir.join("known_hosts")
    }

    pub fn init_error(&self) -> Option<&str> {
        self.init_error.as_deref()
    }

    pub fn needs_setup(&self) -> bool {
        self.needs_setup && !self.is_locked()
    }

    pub fn is_locked(&self) -> bool {
        match &self.vault {
            Some(vault) => vault.is_locked(),
            None => true,
        }
    }

    pub fn has_master_password(&self) -> bool {
        self.has_master_password
    }

    pub fn keychain_available(&self) -> bool {
        self.keychain_available
    }

    pub fn info(&self) -> VaultInfo {
        VaultInfo {
            locked: self.is_locked(),
            has_master_password: self.has_master_password,
            keychain_available: self.keychain_available && self.has_keychain_wrap,
            mock: self.is_mock(),
            data_dir: self.data_dir.clone(),
            needs_setup: self.needs_setup(),
            init_error: self.init_error.clone(),
        }
    }

    fn refresh_meta(&mut self) {
        if let Some(vault) = &self.vault {
            self.keychain_available = vault.keychain_available();
            self.has_keychain_wrap = vault.has_keychain_wrap();
            self.has_master_password = vault.has_master_password();
            self.needs_setup = !vault.is_locked() && vault.needs_protection();
        }
    }

    fn vault(&self) -> Result<&Vault, String> {
        self.vault.as_ref().ok_or_else(|| {
            self.init_error
                .clone()
                .unwrap_or_else(|| "保险库不可用。".to_string())
        })
    }

    fn vault_mut(&mut self) -> Result<&mut Vault, String> {
        match &mut self.vault {
            Some(v) => Ok(v),
            None => Err(self
                .init_error
                .clone()
                .unwrap_or_else(|| "保险库不可用。".to_string())),
        }
    }

    // ---------------------------------------------------------------- 锁定 / 解锁 / 主密码

    pub fn lock(&mut self) -> Result<(), String> {
        let vault = self
            .vault
            .as_mut()
            .ok_or_else(|| "保险库不可用。".to_string())?;
        vault.lock();
        self.refresh_meta();
        Ok(())
    }

    pub fn unlock_with_password(&mut self, password: &str) -> Result<(), String> {
        if password.is_empty() {
            return Err("请输入主密码。".into());
        }
        self.check_integrity(true)?;
        let vault = self
            .vault
            .as_mut()
            .ok_or_else(|| "保险库不可用。".to_string())?;
        let result = vault.unlock_with_password(password).map_err(vault_err);
        self.refresh_meta();
        result
    }

    pub fn unlock_with_keychain(&mut self) -> Result<(), String> {
        self.check_integrity(true)?;
        let vault = self
            .vault
            .as_mut()
            .ok_or_else(|| "保险库不可用。".to_string())?;
        let result = vault.unlock_with_keychain().map_err(vault_err);
        self.refresh_meta();
        result
    }

    pub fn enable_master_password(&mut self, password: &str) -> Result<(), String> {
        if password.chars().count() < 8 {
            return Err("主密码至少需要 8 个字符。".into());
        }
        self.check_integrity(true)?;
        let vault = self
            .vault
            .as_mut()
            .ok_or_else(|| "保险库不可用。".to_string())?;
        let result = vault.enable_master_password(password).map_err(vault_err);
        self.refresh_meta();
        result
    }

    pub fn disable_master_password(&mut self, current_password: &str) -> Result<(), String> {
        self.check_integrity(true)?;
        let vault = self
            .vault
            .as_mut()
            .ok_or_else(|| "保险库不可用。".to_string())?;
        let result = vault
            .disable_master_password(current_password)
            .map_err(vault_err);
        self.refresh_meta();
        result
    }

    // ---------------------------------------------------------------- 主机 / 分组

    pub fn list_hosts(&self) -> Result<Vec<HostEntry>, String> {
        let vault = self.vault()?;
        let groups = group_name_map(vault).map_err(vault_err)?;
        let hosts = vault.list_hosts().map_err(vault_err)?;
        Ok(hosts
            .into_iter()
            .map(|h| host_from_vault(h, &groups))
            .collect())
    }

    pub fn get_host(&self, id: &str) -> Result<Option<HostEntry>, String> {
        let vault = self.vault()?;
        let Some(host) = vault.get_host(id).map_err(vault_err)? else {
            return Ok(None);
        };
        let groups = group_name_map(vault).map_err(vault_err)?;
        Ok(Some(host_from_vault(host, &groups)))
    }

    pub fn upsert_host(&mut self, host: HostEntry) -> Result<(), String> {
        let group_name = host.group.trim().to_string();
        let vault = self.vault_mut()?;
        let group_id = if group_name.is_empty() {
            None
        } else {
            Some(ensure_group(vault, &group_name).map_err(vault_err)?)
        };
        let vhost = host_to_vault(&host, group_id);
        let previous_group = vault
            .get_host(&host.id)
            .map_err(vault_err)?
            .and_then(|h| h.group_id);
        vault.upsert_host(&vhost).map_err(vault_err)?;
        // 如果主机从一个分组移走，清理空的分组。
        if let Some(old_gid) = previous_group
            && Some(&old_gid) != vhost.group_id.as_ref()
        {
            let _ = remove_group_if_empty(vault, &old_gid);
        }
        Ok(())
    }

    pub fn delete_host(&mut self, id: &str) -> Result<(), String> {
        let vault = self.vault_mut()?;
        let old_group = vault
            .get_host(id)
            .map_err(vault_err)?
            .and_then(|h| h.group_id);
        vault.delete_host(id).map_err(vault_err)?;

        // 清理其他主机中指向被删除主机的跳板引用。
        let hosts = vault.list_hosts().map_err(vault_err)?;
        for mut h in hosts {
            if let VaultHostRoute::Jump { host_ids } = &h.route
                && host_ids.iter().any(|x| x == id)
            {
                let remaining: Vec<String> =
                    host_ids.iter().filter(|x| *x != id).cloned().collect();
                h.route = if remaining.is_empty() {
                    VaultHostRoute::Direct
                } else {
                    VaultHostRoute::Jump {
                        host_ids: remaining,
                    }
                };
                vault.upsert_host(&h).map_err(vault_err)?;
            }
        }
        if let Some(gid) = old_group {
            let _ = remove_group_if_empty(vault, &gid);
        }
        // 清理最近连接
        let mut recents = read_recents(vault);
        recents.retain(|r| r.host_id.as_deref() != Some(id));
        write_recents(vault, &recents).map_err(vault_err)?;
        Ok(())
    }

    // ---------------------------------------------------------------- 秘密

    pub fn set_secret(
        &mut self,
        owner_kind: &str,
        owner_id: &str,
        field: &str,
        value: &str,
    ) -> Result<(), String> {
        self.check_integrity(false)?;
        let vault = self.vault_mut()?;
        vault
            .set_secret(owner_kind, owner_id, field, value)
            .map_err(vault_err)
    }

    pub fn get_secret(
        &self,
        owner_kind: &str,
        owner_id: &str,
        field: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        self.check_integrity(false)?;
        let vault = self.vault()?;
        vault
            .get_secret(owner_kind, owner_id, field)
            .map_err(vault_err)
    }

    pub fn has_secret(
        &self,
        owner_kind: &str,
        owner_id: &str,
        field: &str,
    ) -> Result<bool, String> {
        let vault = self.vault()?;
        vault
            .has_secret(owner_kind, owner_id, field)
            .map_err(vault_err)
    }

    pub fn delete_secret(
        &mut self,
        owner_kind: &str,
        owner_id: &str,
        field: &str,
    ) -> Result<(), String> {
        let vault = self.vault_mut()?;
        vault
            .delete_secret(owner_kind, owner_id, field)
            .map_err(vault_err)
    }

    // ---------------------------------------------------------------- 凭据

    pub fn list_credentials(&self) -> Result<Vec<CredentialEntry>, String> {
        let vault = self.vault()?;
        let creds = vault.list_credentials().map_err(vault_err)?;
        Ok(creds.into_iter().map(credential_from_vault).collect())
    }

    pub fn upsert_credential(&mut self, cred: CredentialEntry) -> Result<(), String> {
        let vault = self.vault_mut()?;
        let vcred = credential_to_vault(&cred);
        vault.upsert_credential(&vcred).map_err(vault_err)
    }

    /// 删除凭据；返回引用了该凭据的主机名称列表。
    pub fn credentials_used_by(&self, cred_id: &str) -> Result<Vec<String>, String> {
        let vault = self.vault()?;
        let hosts = vault.list_hosts().map_err(vault_err)?;
        Ok(hosts
            .into_iter()
            .filter(|h| {
                matches!(&h.auth, VaultHostAuth::Credential { credential_id } if credential_id == cred_id)
            })
            .map(|h| {
                if h.name.trim().is_empty() {
                    h.address
                } else {
                    h.name
                }
            })
            .collect())
    }

    pub fn delete_credential(&mut self, id: &str) -> Result<(), String> {
        let vault = self.vault_mut()?;
        vault.delete_credential(id).map_err(vault_err)?;
        // 引用该凭据的主机改为「无密码」，避免悬空引用。
        let hosts = vault.list_hosts().map_err(vault_err)?;
        for mut h in hosts {
            if matches!(&h.auth, VaultHostAuth::Credential { credential_id } if credential_id == id)
            {
                h.auth = VaultHostAuth::None;
                vault.upsert_host(&h).map_err(vault_err)?;
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------- 端口转发

    pub fn list_forwards(&self) -> Result<Vec<ForwardRuleUi>, String> {
        let vault = self.vault()?;
        let rules = vault.list_forwards().map_err(vault_err)?;
        let names = read_forward_names(vault);
        Ok(rules
            .into_iter()
            .map(|r| forward_from_vault(r, &names))
            .collect())
    }

    pub fn upsert_forward(&mut self, rule: ForwardRuleUi) -> Result<(), String> {
        let vault = self.vault_mut()?;
        let Some(host_id) = rule.host_id.clone().filter(|id| !id.trim().is_empty()) else {
            return Err("请为转发规则选择关联主机。".into());
        };
        if vault.get_host(&host_id).map_err(vault_err)?.is_none() {
            return Err("关联的主机不存在，请重新选择。".into());
        }
        let vrule = VaultForwardRule {
            id: rule.id.clone(),
            host_id,
            kind: match rule.kind {
                ForwardKindUi::Local => VaultForwardKind::Local,
                ForwardKindUi::Remote => VaultForwardKind::Remote,
                ForwardKindUi::Dynamic => VaultForwardKind::Dynamic,
            },
            bind_host: rule.bind_host.clone(),
            bind_port: rule.bind_port,
            target_host: if rule.kind == ForwardKindUi::Dynamic
                || rule.target_host.trim().is_empty()
            {
                None
            } else {
                Some(rule.target_host.clone())
            },
            target_port: if rule.kind == ForwardKindUi::Dynamic || rule.target_port == 0 {
                None
            } else {
                Some(rule.target_port)
            },
            auto_start: rule.enabled,
        };
        vault.upsert_forward(&vrule).map_err(vault_err)?;
        let mut names = read_forward_names(vault);
        names.insert(rule.id.clone(), rule.name.clone());
        write_forward_names(vault, &names).map_err(vault_err)?;
        Ok(())
    }

    pub fn delete_forward(&mut self, id: &str) -> Result<(), String> {
        let vault = self.vault_mut()?;
        vault.delete_forward(id).map_err(vault_err)?;
        let mut names = read_forward_names(vault);
        if names.remove(id).is_some() {
            write_forward_names(vault, &names).map_err(vault_err)?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- known_hosts

    pub fn list_known_hosts(&self) -> Result<Vec<KnownHostUi>, String> {
        let vault = self.vault()?;
        let rows = vault.list_known_hosts().map_err(vault_err)?;
        Ok(rows.into_iter().map(known_host_from_vault).collect())
    }

    pub fn learn_known_host(&mut self, mut record: KnownHostUi) -> Result<(), String> {
        if record.added_at == 0 {
            record.added_at = now_ms();
        }
        let vault = self.vault_mut()?;
        let vrecord = KnownHostRecord {
            host: record.host,
            port: record.port,
            key_type: record.key_type,
            public_key: record.public_key,
            fingerprint: record.fingerprint,
            added_at: to_unix_secs(record.added_at),
        };
        vault.upsert_known_host(&vrecord).map_err(vault_err)
    }

    pub fn remove_known_host(
        &mut self,
        host: &str,
        port: u16,
        _key_type: &str,
    ) -> Result<(), String> {
        let vault = self.vault_mut()?;
        vault.delete_known_host(host, port).map_err(vault_err)
    }

    // ---------------------------------------------------------------- 设置

    pub fn settings(&self) -> SettingsUi {
        self.settings_cache.clone()
    }

    pub fn save_settings(&mut self, settings: SettingsUi) -> Result<(), String> {
        let value = serde_json::to_value(&settings).map_err(|e| format!("序列化设置失败：{e}"))?;
        let vault = self.vault_mut()?;
        vault
            .set_setting_json(SETTINGS_KEY, &value)
            .map_err(vault_err)?;
        self.settings_cache = settings;
        Ok(())
    }

    // ---------------------------------------------------------------- 最近连接

    pub fn recents(&self) -> Result<Vec<RecentEntry>, String> {
        let vault = self.vault()?;
        let mut list = read_recents(vault);
        list.sort_by(|a, b| b.last_connected_at.cmp(&a.last_connected_at));
        Ok(list)
    }

    pub fn touch_recent(&mut self, entry: RecentEntry) -> Result<(), String> {
        let vault = self.vault_mut()?;
        let mut list = read_recents(vault);
        list.retain(|r| {
            if let (Some(a), Some(b)) = (&r.host_id, &entry.host_id)
                && a == b
            {
                return false;
            }
            !(r.username == entry.username && r.address == entry.address && r.port == entry.port)
        });
        list.insert(0, entry);
        list.truncate(8);
        write_recents(vault, &list).map_err(vault_err)
    }

    pub fn clear_recents(&mut self) -> Result<(), String> {
        let vault = self.vault_mut()?;
        vault.delete_setting(RECENTS_KEY).map_err(vault_err)?;
        Ok(())
    }

    // ---------------------------------------------------------------- 目录书签（加密）

    /// 读取目录书签：整表 JSON 存放在保险库逐字段加密的秘密槽中
    /// （`app` / `directory_bookmarks` / `list`），与密码同等加密强度；
    /// 无记录时返回空列表。
    pub fn bookmarks(&self) -> Result<Vec<DirectoryBookmark>, String> {
        match self.get_secret(BOOKMARKS_OWNER_KIND, BOOKMARKS_OWNER_ID, BOOKMARKS_FIELD)? {
            Some(text) => serde_json::from_str::<Vec<DirectoryBookmark>>(&text)
                .map_err(|e| format!("书签数据损坏：{e}")),
            None => Ok(Vec::new()),
        }
    }

    /// 保存目录书签列表到加密秘密槽。
    pub fn save_bookmarks(&mut self, bookmarks: &[DirectoryBookmark]) -> Result<(), String> {
        let text = serde_json::to_string(bookmarks).map_err(|e| format!("序列化书签失败：{e}"))?;
        self.set_secret(
            BOOKMARKS_OWNER_KIND,
            BOOKMARKS_OWNER_ID,
            BOOKMARKS_FIELD,
            &text,
        )
    }

    /// 生成一个新的实体 id。
    pub fn new_id(prefix: &str) -> String {
        format!("{prefix}-{}", uuid::Uuid::new_v4())
    }
}

const SETTINGS_KEY: &str = "app.settings";
const RECENTS_KEY: &str = "app.recents";
const FORWARD_NAMES_KEY: &str = "app.forward_names";
const BOOKMARKS_OWNER_KIND: &str = "app";
const BOOKMARKS_OWNER_ID: &str = "directory_bookmarks";
const BOOKMARKS_FIELD: &str = "list";

fn to_unix_secs(ms: i64) -> i64 {
    if ms > 10_000_000_000 { ms / 1000 } else { ms }
}

fn vault_err(err: VaultError) -> String {
    match err {
        VaultError::Locked => "保险库已锁定，请先解锁。".into(),
        VaultError::InvalidPassword => "主密码错误，请重试。".into(),
        VaultError::NoMasterPassword => "尚未设置主密码。".into(),
        VaultError::MasterPasswordAlreadySet => "已经设置过主密码。".into(),
        VaultError::EmptyPassword => "主密码不能为空。".into(),
        VaultError::KeychainUnavailable => "当前系统没有可用的钥匙串服务。".into(),
        VaultError::KeychainWrapMissing => {
            "钥匙串中还没有此保险库的解锁密钥，请使用主密码解锁。".into()
        }
        VaultError::KeychainEntryMissing => {
            "系统钥匙串中的解锁密钥已丢失，请使用主密码解锁。".into()
        }
        VaultError::KeychainWrapInvalid => "系统钥匙串中的解锁密钥无效，请使用主密码解锁。".into(),
        VaultError::Keychain(msg) => format!("系统钥匙串操作失败：{msg}"),
        VaultError::DecryptionFailed => "秘密数据解密失败（可能已损坏）。".into(),
        VaultError::SecureMemory(msg) => format!("安全内存操作失败：{msg}"),
        VaultError::UnsupportedKeyVersion(v) => format!("不支持的秘密版本：{v}"),
        VaultError::InvalidSecretEncoding => "秘密数据编码无效。".into(),
        VaultError::DisableWithoutKeychain => {
            "无法关闭主密码：当前系统钥匙串不可用，关闭后保险库将无法解锁。".into()
        }
        VaultError::UnprotectedVaultData => "保险库包含加密数据但未配置任何解锁方式。".into(),
        other => format!("保险库操作失败：{other}"),
    }
}

fn open_error_message(err: &VaultError, data_dir: &Path) -> String {
    match err {
        VaultError::UnprotectedVaultData => format!(
            "无法打开保险库：{} 中存在加密数据，但没有配置主密码或系统钥匙串保护，无法解密。",
            data_dir.display()
        ),
        other => format!(
            "无法打开保险库（{}）：{}",
            data_dir.display(),
            vault_err_owned(other)
        ),
    }
}

fn vault_err_owned(err: &VaultError) -> String {
    match err {
        VaultError::Locked => "保险库已锁定".into(),
        VaultError::InvalidData(m) => format!("保险库数据损坏：{m}"),
        VaultError::UnsupportedSchemaVersion { found, supported } => {
            format!("保险库版本过新（{found}，当前支持 {supported}）")
        }
        VaultError::Database(e) => format!("数据库错误：{e}"),
        VaultError::Io(e) => format!("文件读写错误：{e}"),
        other => other.to_string(),
    }
}

fn load_settings_from_vault(vault: &Vault) -> SettingsUi {
    vault
        .get_setting_json(SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_value::<SettingsUi>(value).ok())
        .unwrap_or_default()
}

fn read_recents(vault: &Vault) -> Vec<RecentEntry> {
    vault
        .get_setting_json(RECENTS_KEY)
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_value::<Vec<RecentEntry>>(value).ok())
        .unwrap_or_default()
}

fn write_recents(vault: &mut Vault, recents: &[RecentEntry]) -> lilac_vault::VaultResult<()> {
    let value = serde_json::to_value(recents)?;
    vault.set_setting_json(RECENTS_KEY, &value)
}

fn read_forward_names(vault: &Vault) -> HashMap<String, String> {
    vault
        .get_setting_json(FORWARD_NAMES_KEY)
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_value::<HashMap<String, String>>(value).ok())
        .unwrap_or_default()
}

fn write_forward_names(
    vault: &mut Vault,
    names: &HashMap<String, String>,
) -> lilac_vault::VaultResult<()> {
    let value = serde_json::to_value(names)?;
    vault.set_setting_json(FORWARD_NAMES_KEY, &value)
}

fn group_name_map(vault: &Vault) -> lilac_vault::VaultResult<HashMap<String, String>> {
    Ok(vault
        .list_groups()?
        .into_iter()
        .map(|g| (g.id, g.name))
        .collect())
}

fn ensure_group(vault: &mut Vault, name: &str) -> lilac_vault::VaultResult<String> {
    let groups = vault.list_groups()?;
    let sort = groups.len() as i64;
    if let Some(group) = groups.into_iter().find(|g| g.name == name) {
        return Ok(group.id);
    }
    let mut group = Group::new(name);
    group.sort = sort;
    vault.upsert_group(&group)?;
    Ok(group.id)
}

fn remove_group_if_empty(vault: &mut Vault, group_id: &str) -> lilac_vault::VaultResult<()> {
    let hosts = vault.list_hosts()?;
    let still_used = hosts
        .iter()
        .any(|h| h.group_id.as_deref() == Some(group_id));
    if !still_used {
        vault.delete_group(group_id)?;
    }
    Ok(())
}

fn host_from_vault(h: VaultHost, groups: &HashMap<String, String>) -> HostEntry {
    let group = h
        .group_id
        .as_ref()
        .and_then(|id| groups.get(id))
        .cloned()
        .unwrap_or_default();
    let charset = if h.options.charset.eq_ignore_ascii_case("gbk") {
        "GBK".to_string()
    } else {
        "UTF-8".to_string()
    };
    let backspace = if h.options.backspace.eq_ignore_ascii_case("ctrl+h")
        || h.options.backspace.eq_ignore_ascii_case("ctrl-h")
    {
        "Ctrl+H".to_string()
    } else {
        "DEL".to_string()
    };
    HostEntry {
        id: h.id,
        name: h.name,
        group,
        address: h.address,
        port: h.port,
        username: h.username.unwrap_or_default(),
        auth: match h.auth {
            VaultHostAuth::Password => HostAuthUi::Password,
            VaultHostAuth::Credential { credential_id } => HostAuthUi::Credential { credential_id },
            VaultHostAuth::None => HostAuthUi::None,
        },
        route: match h.route {
            VaultHostRoute::Direct => HostRouteUi::Direct,
            VaultHostRoute::Jump { host_ids } => HostRouteUi::Jump { host_ids },
            VaultHostRoute::Proxy {
                kind,
                host,
                port,
                username,
                password,
            } => HostRouteUi::Proxy {
                kind: match kind {
                    VaultProxyKind::Socks5 => ProxyKindUi::Socks5,
                    VaultProxyKind::HttpConnect => ProxyKindUi::Http,
                },
                host,
                port,
                username,
                has_password: password,
            },
            VaultHostRoute::ProxyCommand(cmd) => HostRouteUi::ProxyCommand(cmd),
        },
        options: HostOptionsUi {
            keepalive_secs: h.options.keepalive_secs,
            legacy_algorithms: h.options.legacy_algorithms,
            charset,
            backspace,
            totp: h.options.totp_enabled,
            login_commands: h.options.login_commands,
        },
        created_at: h.created_at * 1000,
        updated_at: h.updated_at * 1000,
    }
}

fn host_to_vault(h: &HostEntry, group_id: Option<String>) -> VaultHost {
    VaultHost {
        id: h.id.clone(),
        name: h.name.clone(),
        group_id,
        address: h.address.clone(),
        port: h.port,
        username: if h.username.trim().is_empty() {
            None
        } else {
            Some(h.username.clone())
        },
        auth: match &h.auth {
            HostAuthUi::Password => VaultHostAuth::Password,
            HostAuthUi::Credential { credential_id } => VaultHostAuth::Credential {
                credential_id: credential_id.clone(),
            },
            HostAuthUi::None => VaultHostAuth::None,
        },
        route: match &h.route {
            HostRouteUi::Direct => VaultHostRoute::Direct,
            HostRouteUi::Jump { host_ids } => VaultHostRoute::Jump {
                host_ids: host_ids.clone(),
            },
            HostRouteUi::Proxy {
                kind,
                host,
                port,
                username,
                has_password,
            } => VaultHostRoute::Proxy {
                kind: match kind {
                    ProxyKindUi::Socks5 => VaultProxyKind::Socks5,
                    ProxyKindUi::Http => VaultProxyKind::HttpConnect,
                },
                host: host.clone(),
                port: *port,
                username: username.clone().filter(|u| !u.trim().is_empty()),
                password: *has_password,
            },
            HostRouteUi::ProxyCommand(cmd) => VaultHostRoute::ProxyCommand(cmd.clone()),
        },
        options: VaultHostOptions {
            keepalive_secs: h.options.keepalive_secs,
            legacy_algorithms: h.options.legacy_algorithms,
            charset: h.options.charset.clone(),
            backspace: h.options.backspace.clone(),
            totp_enabled: h.options.totp,
            login_commands: h.options.login_commands.clone(),
            compression: None,
            nodelay: None,
        },
        created_at: to_unix_secs(h.created_at),
        updated_at: to_unix_secs(h.updated_at),
    }
}

fn credential_from_vault(c: VaultCredential) -> CredentialEntry {
    CredentialEntry {
        id: c.id,
        name: c.name,
        kind: match c.kind {
            VaultCredentialKind::Password => CredentialKindUi::Password,
            VaultCredentialKind::Key => CredentialKindUi::Key,
            VaultCredentialKind::Agent => CredentialKindUi::Agent,
        },
        username: c.username.unwrap_or_default(),
        key_algorithm: c.key_algorithm,
        public_key: c.public_key,
        has_passphrase: c.has_passphrase,
        created_at: c.created_at * 1000,
        updated_at: c.updated_at * 1000,
    }
}

fn credential_to_vault(c: &CredentialEntry) -> VaultCredential {
    VaultCredential {
        id: c.id.clone(),
        name: c.name.clone(),
        kind: match c.kind {
            CredentialKindUi::Password => VaultCredentialKind::Password,
            CredentialKindUi::Key => VaultCredentialKind::Key,
            CredentialKindUi::Agent => VaultCredentialKind::Agent,
        },
        username: if c.username.trim().is_empty() {
            None
        } else {
            Some(c.username.clone())
        },
        key_algorithm: c.key_algorithm.clone(),
        public_key: c.public_key.clone(),
        has_passphrase: c.has_passphrase,
        created_at: to_unix_secs(c.created_at),
        updated_at: to_unix_secs(c.updated_at),
    }
}

fn forward_from_vault(r: VaultForwardRule, names: &HashMap<String, String>) -> ForwardRuleUi {
    let kind = match r.kind {
        VaultForwardKind::Local => ForwardKindUi::Local,
        VaultForwardKind::Remote => ForwardKindUi::Remote,
        VaultForwardKind::Dynamic => ForwardKindUi::Dynamic,
    };
    let name = names
        .get(&r.id)
        .cloned()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| format!("{} :{}", kind.label(), r.bind_port));
    ForwardRuleUi {
        id: r.id,
        name,
        kind,
        host_id: if r.host_id.trim().is_empty() {
            None
        } else {
            Some(r.host_id)
        },
        bind_host: r.bind_host,
        bind_port: r.bind_port,
        target_host: r.target_host.unwrap_or_default(),
        target_port: r.target_port.unwrap_or(0),
        enabled: r.auto_start,
    }
}

fn known_host_from_vault(k: KnownHostRecord) -> KnownHostUi {
    KnownHostUi {
        host: k.host,
        port: k.port,
        key_type: k.key_type,
        public_key: k.public_key,
        fingerprint: k.fingerprint,
        added_at: k.added_at * 1000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("lilac-store-test-{name}-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn real_vault_round_trips_hosts_groups_and_secrets() {
        let dir = temp_dir("hosts");
        let mut store = Store::open(&dir);
        assert!(
            store.init_error().is_none(),
            "open error: {:?}",
            store.init_error()
        );
        // 无钥匙串环境首次打开需要保护
        if store.needs_setup() {
            store.enable_master_password("test-password-1").unwrap();
        }
        let now = now_ms();
        let host = HostEntry {
            id: Store::new_id("host"),
            name: "web".into(),
            group: "生产".into(),
            address: "203.0.113.5".into(),
            port: 22,
            username: "root".into(),
            auth: HostAuthUi::Password,
            route: HostRouteUi::Direct,
            options: HostOptionsUi::default(),
            created_at: now,
            updated_at: now,
        };
        store.upsert_host(host.clone()).unwrap();
        store
            .set_secret("host", &host.id, "password", "s3cret")
            .unwrap();

        let hosts = store.list_hosts().unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].group, "生产");
        assert_eq!(
            store
                .get_secret("host", &host.id, "password")
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("s3cret")
        );

        // 修改分组会创建新分组并清理旧空分组
        let mut moved = host.clone();
        moved.group = "测试".into();
        store.upsert_host(moved).unwrap();
        let hosts = store.list_hosts().unwrap();
        assert_eq!(hosts[0].group, "测试");

        store.delete_host(&host.id).unwrap();
        assert!(store.list_hosts().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn master_password_lock_unlock_and_settings_persist() {
        let dir = temp_dir("lock");
        let mut store = Store::open(&dir);
        if store.needs_setup() {
            store.enable_master_password("correct horse").unwrap();
        } else {
            // 钥匙串可用时也启用主密码
            let _ = store.enable_master_password("correct horse");
        }
        let mut settings = store.settings();
        settings.sftp_parallel = 7;
        settings.theme = crate::theme::ThemeKind::LavenderDark;
        store.save_settings(settings).unwrap();
        store.lock().unwrap();
        assert!(store.is_locked());
        assert!(store.get_secret("host", "x", "password").is_err());

        let mut reopened = Store::open(&dir);
        assert!(reopened.is_locked());
        assert!(reopened.unlock_with_password("wrong").is_err());
        reopened.unlock_with_password("correct horse").unwrap();
        assert_eq!(reopened.settings().sftp_parallel, 7);
        assert_eq!(
            reopened.settings().theme,
            crate::theme::ThemeKind::LavenderDark
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
