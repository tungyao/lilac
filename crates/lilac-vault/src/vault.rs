//! The [`Vault`] handle: SQLite CRUD plus envelope encryption state.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lilac_mem::DynamicSecret;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::crypto::{
    CURRENT_KEY_VERSION, KEY_LEN, KdfParams, SALT_LEN, decrypt_secret, derive_kek, encrypt_secret,
    key_from_slice, keychain_wrap_aad, password_wrap_aad, random_bytes, random_key, unwrap_dek,
    wrap_dek,
};
use crate::db::{configure_connection, ensure_meta, load_meta, run_migrations};
use crate::error::{VaultError, VaultResult};
use crate::keystore::{KeyStore, MemoryKeyStore, SystemKeyStore};
use crate::models::{
    Credential, CredentialKind, ForwardKind, ForwardRule, Group, Host, HostAuth, HostOptions,
    HostRoute, KnownHostRecord,
};
use crate::util::now_unix;

/// Encrypted local vault backed by `vault.db` (SQLite WAL).
///
/// # Locking behavior
///
/// Metadata tables (`hosts`, `groups`, `credentials`, `known_hosts`, `forwards`,
/// `settings`) remain readable (and CRUD-writable) while locked so the UI can
/// render the host tree and show the unlock screen. All secret operations
/// (`set_secret`, `get_secret`, `delete_secret`, `has_secret`,
/// `store_private_key`) require the DEK and return [`VaultError::Locked`] when
/// locked.
///
/// # First-run bootstrap
///
/// Opening a database with no wraps yet generates a fresh random DEK in memory
/// (the vault starts unlocked). If the key store is available, a keychain wrap
/// is created immediately so subsequent launches auto-unlock. Otherwise the
/// caller should invoke [`Vault::enable_master_password`] before storing
/// secrets; an unprotected vault that contains secrets cannot be recovered
/// after it is locked/closed.
pub struct Vault {
    conn: Connection,
    key_store: Arc<dyn KeyStore>,
    data_dir: Option<PathBuf>,
    vault_id: String,
    dek: Option<DynamicSecret>,
}

impl fmt::Debug for Vault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vault")
            .field("vault_id", &self.vault_id)
            .field("locked", &self.is_locked())
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

impl Vault {
    /// Open (or create) `vault.db` in `data_dir` using the OS keychain.
    ///
    /// If a keychain wrap exists and the keychain is available, the vault is
    /// unlocked automatically. If no wraps exist yet, a fresh DEK is generated
    /// and (when the keychain is available) wrapped into the keychain.
    pub fn open(data_dir: &Path) -> VaultResult<Self> {
        let db_path = prepare_db_path(data_dir)?;
        let conn = Connection::open(&db_path)?;
        #[cfg(unix)]
        restrict_file_permissions(&db_path);
        let key_store: Arc<dyn KeyStore> = Arc::new(SystemKeyStore::new());
        Self::open_internal(conn, key_store, Some(data_dir.to_path_buf()))
    }

    /// Open (or create) `vault.db` in `data_dir` using a caller-provided
    /// [`KeyStore`] (used by tests and portable/headless setups).
    pub fn open_with_key_store(data_dir: &Path, key_store: Arc<dyn KeyStore>) -> VaultResult<Self> {
        let db_path = prepare_db_path(data_dir)?;
        let conn = Connection::open(&db_path)?;
        #[cfg(unix)]
        restrict_file_permissions(&db_path);
        Self::open_internal(conn, key_store, Some(data_dir.to_path_buf()))
    }

    /// Open an ephemeral in-memory vault backed by [`MemoryKeyStore`].
    ///
    /// Useful for tests; nothing is persisted.
    pub fn open_in_memory_for_tests() -> VaultResult<Self> {
        let conn = Connection::open_in_memory()?;
        let key_store: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
        Self::open_internal(conn, key_store, None)
    }

    fn open_internal(
        mut conn: Connection,
        key_store: Arc<dyn KeyStore>,
        data_dir: Option<PathBuf>,
    ) -> VaultResult<Self> {
        configure_connection(&conn)?;
        run_migrations(&mut conn)?;
        ensure_meta(&conn)?;
        let meta = load_meta(&conn)?;
        if meta.wrapped_dek_password.is_some() != meta.password_salt.is_some() {
            return Err(VaultError::InvalidData(
                "incomplete password wrap metadata".to_string(),
            ));
        }
        if meta.wrapped_dek_keychain.is_some() != meta.keychain_account.is_some() {
            return Err(VaultError::InvalidData(
                "incomplete keychain wrap metadata".to_string(),
            ));
        }
        let vault_id = meta.vault_id.clone();
        let has_password_wrap = meta.wrapped_dek_password.is_some();
        let has_keychain_wrap = meta.wrapped_dek_keychain.is_some();

        let mut vault = Vault {
            conn,
            key_store,
            data_dir,
            vault_id,
            dek: None,
        };

        if !has_password_wrap && !has_keychain_wrap {
            let has_secrets: i64 =
                vault
                    .conn
                    .query_row("SELECT EXISTS(SELECT 1 FROM secrets)", [], |row| row.get(0))?;
            if has_secrets != 0 {
                return Err(VaultError::UnprotectedVaultData);
            }
            let dek = random_key();
            vault.install_dek(dek.clone())?;
            if vault.key_store.available()
                && let Err(err) = vault.create_keychain_wrap_for_dek(&dek)
            {
                tracing::warn!(error = %err, "failed to create initial keychain wrap");
            }
        } else if has_keychain_wrap
            && vault.key_store.available()
            && let Err(err) = vault.unlock_with_keychain()
        {
            tracing::warn!(error = %err, "keychain auto-unlock failed; vault stays locked");
        }

        Ok(vault)
    }

    /// Vault identifier (UUID) persisted in `vault_meta`.
    pub fn vault_id(&self) -> &str {
        &self.vault_id
    }

    /// Keychain account name used for this vault's KEK.
    pub fn keychain_account(&self) -> String {
        format!("vault-key:{}", self.vault_id)
    }

    /// Whether the DEK is currently unavailable (locked).
    pub fn is_locked(&self) -> bool {
        self.dek.is_none()
    }

    /// Whether the OS/custom key store is available.
    pub fn keychain_available(&self) -> bool {
        self.key_store.available()
    }

    /// Whether a master-password wrap is configured.
    pub fn has_master_password(&self) -> bool {
        match load_meta(&self.conn) {
            Ok(meta) => meta.wrapped_dek_password.is_some(),
            Err(err) => {
                tracing::warn!(error = %err, "failed to read vault metadata");
                false
            }
        }
    }

    /// Whether a keychain wrap is configured (both account and wrapped blob).
    pub fn has_keychain_wrap(&self) -> bool {
        match load_meta(&self.conn) {
            Ok(meta) => meta.wrapped_dek_keychain.is_some() && meta.keychain_account.is_some(),
            Err(err) => {
                tracing::warn!(error = %err, "failed to read vault metadata");
                false
            }
        }
    }

    /// True when neither a master password nor a keychain wrap is configured.
    pub fn needs_protection(&self) -> bool {
        !self.has_master_password() && !self.has_keychain_wrap()
    }

    /// Unlock using the stored master-password wrap.
    pub fn unlock_with_password(&mut self, password: &str) -> VaultResult<()> {
        let meta = load_meta(&self.conn)?;
        let (Some(salt), Some(wrapped)) = (
            meta.password_salt.as_deref(),
            meta.wrapped_dek_password.as_deref(),
        ) else {
            return Err(VaultError::NoMasterPassword);
        };
        if salt.len() < 8 {
            return Err(VaultError::InvalidData(
                "password salt has invalid length".to_string(),
            ));
        }
        let kek = derive_kek(password, salt, meta.kdf)?;
        let aad = password_wrap_aad(&self.vault_id, meta.version);
        let dek =
            unwrap_dek(&kek, wrapped, aad.as_bytes()).map_err(|_| VaultError::InvalidPassword)?;
        self.install_dek(dek)?;
        Ok(())
    }

    /// Unlock using the keychain-wrapped DEK.
    ///
    /// If the vault has no keychain wrap but is currently unlocked with an
    /// in-memory DEK (fresh vault), this creates the keychain wrap on demand.
    pub fn unlock_with_keychain(&mut self) -> VaultResult<()> {
        if !self.key_store.available() {
            return Err(VaultError::KeychainUnavailable);
        }
        let meta = load_meta(&self.conn)?;
        match (
            meta.keychain_account.as_deref(),
            meta.wrapped_dek_keychain.as_deref(),
        ) {
            (Some(account), Some(wrapped)) => {
                let kek_bytes = self
                    .key_store
                    .get(account)?
                    .ok_or(VaultError::KeychainEntryMissing)?;
                let kek_zero = Zeroizing::new(kek_bytes);
                let kek = key_from_slice(&kek_zero)?;
                let aad = keychain_wrap_aad(&self.vault_id, meta.version);
                let dek = unwrap_dek(&kek, wrapped, aad.as_bytes())
                    .map_err(|_| VaultError::KeychainWrapInvalid)?;
                self.install_dek(dek)?;
                Ok(())
            }
            (None, None) => {
                if self.dek.is_some() {
                    self.ensure_keychain_wrap()
                } else {
                    Err(VaultError::KeychainWrapMissing)
                }
            }
            _ => Err(VaultError::InvalidData(
                "incomplete keychain wrap metadata".to_string(),
            )),
        }
    }

    /// Enable master-password protection for an unlocked vault.
    ///
    /// The current DEK is wrapped with a new Argon2id-derived KEK. If the
    /// key store is available and no keychain wrap exists yet, one is created
    /// as well (best effort).
    pub fn enable_master_password(&mut self, password: &str) -> VaultResult<()> {
        let dek = self.require_dek()?;
        if password.is_empty() {
            return Err(VaultError::EmptyPassword);
        }
        let meta = load_meta(&self.conn)?;
        if meta.wrapped_dek_password.is_some() {
            return Err(VaultError::MasterPasswordAlreadySet);
        }

        let salt = random_bytes::<SALT_LEN>();
        let kdf = KdfParams::default();
        let kek = derive_kek(password, &salt, kdf)?;
        let aad = password_wrap_aad(&self.vault_id, meta.version);
        let wrapped = wrap_dek(&kek, &dek, aad.as_bytes())?;

        if meta.wrapped_dek_keychain.is_none()
            && self.key_store.available()
            && let Err(err) = self.create_keychain_wrap_for_dek(&dek)
        {
            tracing::warn!(
                error = %err,
                "could not create keychain wrap while enabling master password"
            );
        }

        self.conn.execute(
            "UPDATE vault_meta
             SET kdf_algorithm = 'argon2id', kdf_mem_kib = ?1, kdf_time_cost = ?2,
                 kdf_parallelism = ?3, kdf_output_len = ?4, password_salt = ?5,
                 wrapped_dek_password = ?6, updated_at = ?7
             WHERE id = 1",
            params![
                kdf.m_cost,
                kdf.t_cost,
                kdf.p_cost,
                kdf.output_len,
                salt.as_slice(),
                wrapped,
                now_unix()
            ],
        )?;
        Ok(())
    }

    /// Change the master password after verifying the old one.
    ///
    /// Secrets stay valid because the DEK is re-wrapped rather than replaced.
    /// Works while locked as well (a successful change unlocks the vault).
    pub fn change_master_password(&mut self, old: &str, new: &str) -> VaultResult<()> {
        let meta = load_meta(&self.conn)?;
        let (Some(salt), Some(wrapped)) = (
            meta.password_salt.as_deref(),
            meta.wrapped_dek_password.as_deref(),
        ) else {
            return Err(VaultError::NoMasterPassword);
        };
        if salt.len() < 8 {
            return Err(VaultError::InvalidData(
                "password salt has invalid length".to_string(),
            ));
        }
        let old_kek = derive_kek(old, salt, meta.kdf)?;
        let aad = password_wrap_aad(&self.vault_id, meta.version);
        let dek = unwrap_dek(&old_kek, wrapped, aad.as_bytes())
            .map_err(|_| VaultError::InvalidPassword)?;
        if new.is_empty() {
            return Err(VaultError::EmptyPassword);
        }

        let new_salt = random_bytes::<SALT_LEN>();
        let kdf = KdfParams::default();
        let new_kek = derive_kek(new, &new_salt, kdf)?;
        let new_wrapped = wrap_dek(&new_kek, &dek, aad.as_bytes())?;
        self.conn.execute(
            "UPDATE vault_meta
             SET kdf_algorithm = 'argon2id', kdf_mem_kib = ?1, kdf_time_cost = ?2,
                 kdf_parallelism = ?3, kdf_output_len = ?4, password_salt = ?5,
                 wrapped_dek_password = ?6, updated_at = ?7
             WHERE id = 1",
            params![
                kdf.m_cost,
                kdf.t_cost,
                kdf.p_cost,
                kdf.output_len,
                new_salt.as_slice(),
                new_wrapped,
                now_unix()
            ],
        )?;
        self.install_dek(dek)?;
        Ok(())
    }

    /// Remove master-password protection after verifying the password.
    ///
    /// Requires a usable keychain wrap (existing and verified, or creatable via
    /// the key store); otherwise returns [`VaultError::DisableWithoutKeychain`]
    /// so the vault is never left with an unwrapped DEK.
    pub fn disable_master_password(&mut self, password: &str) -> VaultResult<()> {
        let meta = load_meta(&self.conn)?;
        let (Some(salt), Some(wrapped)) = (
            meta.password_salt.as_deref(),
            meta.wrapped_dek_password.as_deref(),
        ) else {
            return Err(VaultError::NoMasterPassword);
        };
        if salt.len() < 8 {
            return Err(VaultError::InvalidData(
                "password salt has invalid length".to_string(),
            ));
        }
        let kek = derive_kek(password, salt, meta.kdf)?;
        let aad = password_wrap_aad(&self.vault_id, meta.version);
        let dek =
            unwrap_dek(&kek, wrapped, aad.as_bytes()).map_err(|_| VaultError::InvalidPassword)?;

        match (
            meta.keychain_account.as_deref(),
            meta.wrapped_dek_keychain.as_deref(),
        ) {
            (Some(account), Some(kc_wrapped)) => {
                if !self.key_store.available() {
                    return Err(VaultError::DisableWithoutKeychain);
                }
                let kek_bytes = self
                    .key_store
                    .get(account)?
                    .ok_or(VaultError::KeychainEntryMissing)?;
                let kek_zero = Zeroizing::new(kek_bytes);
                let kc_kek = key_from_slice(&kek_zero)?;
                let kc_aad = keychain_wrap_aad(&self.vault_id, meta.version);
                let kc_dek = unwrap_dek(&kc_kek, kc_wrapped, kc_aad.as_bytes())
                    .map_err(|_| VaultError::KeychainWrapInvalid)?;
                if *kc_dek != *dek {
                    return Err(VaultError::KeychainWrapInvalid);
                }
            }
            (None, None) => {
                if !self.key_store.available() {
                    return Err(VaultError::DisableWithoutKeychain);
                }
                if let Err(err) = self.create_keychain_wrap_for_dek(&dek) {
                    tracing::warn!(error = %err, "failed to create keychain wrap before disabling master password");
                    return Err(VaultError::DisableWithoutKeychain);
                }
            }
            _ => {
                return Err(VaultError::InvalidData(
                    "incomplete keychain wrap metadata".to_string(),
                ));
            }
        }

        self.conn.execute(
            "UPDATE vault_meta
             SET password_salt = NULL, wrapped_dek_password = NULL, updated_at = ?1
             WHERE id = 1",
            params![now_unix()],
        )?;
        self.install_dek(dek)?;
        Ok(())
    }

    /// Lock the vault: zeroize and drop the in-memory DEK.
    pub fn lock(&mut self) {
        self.dek = None;
    }

    /// Install a DEK into encrypted, guard-paged, rotating secret memory.
    fn install_dek(&mut self, dek: Zeroizing<[u8; KEY_LEN]>) -> VaultResult<()> {
        let secret = DynamicSecret::new(dek.as_ref())
            .map_err(|err| VaultError::SecureMemory(err.to_string()))?;
        self.dek = Some(secret);
        Ok(())
    }

    /// Copy current DEK into a zeroizing local (errors when locked).
    fn require_dek(&self) -> VaultResult<Zeroizing<[u8; KEY_LEN]>> {
        let secret = self.dek.as_ref().ok_or(VaultError::Locked)?;
        let result = secret.with_bytes(|bytes| {
            let key: [u8; KEY_LEN] = bytes
                .try_into()
                .map_err(|_| VaultError::Crypto("protected key length mismatch"))?;
            Ok::<_, VaultError>(Zeroizing::new(key))
        });
        match result {
            Ok(inner) => inner,
            Err(err) => Err(VaultError::SecureMemory(err.to_string())),
        }
    }

    /// Create and persist a keychain wrap for `dek` when none exists yet.
    fn create_keychain_wrap_for_dek(&mut self, dek: &[u8; KEY_LEN]) -> VaultResult<()> {
        let meta = load_meta(&self.conn)?;
        if meta.wrapped_dek_keychain.is_some() {
            if meta.keychain_account.is_some() {
                return Ok(());
            }
            return Err(VaultError::InvalidData(
                "incomplete keychain wrap metadata".to_string(),
            ));
        }
        if !self.key_store.available() {
            return Err(VaultError::KeychainUnavailable);
        }
        let account = meta
            .keychain_account
            .clone()
            .unwrap_or_else(|| self.keychain_account());
        let kek = random_key();
        let aad = keychain_wrap_aad(&self.vault_id, meta.version);
        let wrapped = wrap_dek(&kek, dek, aad.as_bytes())?;
        self.key_store.set(&account, kek.as_ref())?;
        let result = self.conn.execute(
            "UPDATE vault_meta
             SET keychain_account = ?1, wrapped_dek_keychain = ?2, updated_at = ?3
             WHERE id = 1",
            params![account, wrapped, now_unix()],
        );
        if let Err(err) = result {
            // No previous wrap existed; remove the orphaned keychain entry.
            let _ = self.key_store.delete(&account);
            return Err(err.into());
        }
        Ok(())
    }

    fn ensure_keychain_wrap(&mut self) -> VaultResult<()> {
        let dek = self.require_dek()?;
        self.create_keychain_wrap_for_dek(&dek)
    }

    // ------------------------------------------------------------------
    // Hosts
    // ------------------------------------------------------------------

    /// List all hosts ordered by name.
    pub fn list_hosts(&self) -> VaultResult<Vec<Host>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, group_id, address, port, username, auth_json,
                    route_json, options_json, created_at, updated_at
             FROM hosts ORDER BY name COLLATE NOCASE, id",
        )?;
        let rows = stmt.query_map([], raw_host_from_row)?;
        let mut hosts = Vec::new();
        for row in rows {
            hosts.push(parse_host(row?)?);
        }
        Ok(hosts)
    }

    /// Get a host by id.
    pub fn get_host(&self, id: &str) -> VaultResult<Option<Host>> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, name, group_id, address, port, username, auth_json,
                        route_json, options_json, created_at, updated_at
                 FROM hosts WHERE id = ?1",
                params![id],
                raw_host_from_row,
            )
            .optional()?;
        raw.map(parse_host).transpose()
    }

    /// Insert or update a host.
    pub fn upsert_host(&mut self, host: &Host) -> VaultResult<()> {
        let auth_json = serde_json::to_string(&host.auth)?;
        let route_json = serde_json::to_string(&host.route)?;
        let options_json = serde_json::to_string(&host.options)?;
        self.conn.execute(
            "INSERT INTO hosts (
                id, name, group_id, address, port, username, auth_json, route_json,
                options_json, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                group_id = excluded.group_id,
                address = excluded.address,
                port = excluded.port,
                username = excluded.username,
                auth_json = excluded.auth_json,
                route_json = excluded.route_json,
                options_json = excluded.options_json,
                created_at = excluded.created_at,
                updated_at = excluded.updated_at",
            params![
                host.id,
                host.name,
                host.group_id,
                host.address,
                host.port,
                host.username,
                auth_json,
                route_json,
                options_json,
                host.created_at,
                host.updated_at
            ],
        )?;
        Ok(())
    }

    /// Delete a host, its forwards, and all secrets owned by the host (and its
    /// forwards) in one transaction.
    pub fn delete_host(&mut self, id: &str) -> VaultResult<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM secrets WHERE owner_kind = 'host' AND owner_id = ?1",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM secrets
             WHERE owner_kind = 'forward'
               AND owner_id IN (SELECT id FROM forwards WHERE host_id = ?1)",
            params![id],
        )?;
        tx.execute("DELETE FROM hosts WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Groups
    // ------------------------------------------------------------------

    /// List all groups ordered by sort order then name.
    pub fn list_groups(&self) -> VaultResult<Vec<Group>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, parent_id, name, sort FROM groups
             ORDER BY sort, name COLLATE NOCASE, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Group {
                id: row.get(0)?,
                parent_id: row.get(1)?,
                name: row.get(2)?,
                sort: row.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Get a group by id.
    pub fn get_group(&self, id: &str) -> VaultResult<Option<Group>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, parent_id, name, sort FROM groups WHERE id = ?1",
                params![id],
                |row| {
                    Ok(Group {
                        id: row.get(0)?,
                        parent_id: row.get(1)?,
                        name: row.get(2)?,
                        sort: row.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Insert or update a group.
    pub fn upsert_group(&mut self, group: &Group) -> VaultResult<()> {
        self.conn.execute(
            "INSERT INTO groups (id, parent_id, name, sort)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
                parent_id = excluded.parent_id,
                name = excluded.name,
                sort = excluded.sort",
            params![group.id, group.parent_id, group.name, group.sort],
        )?;
        Ok(())
    }

    /// Delete a group. Hosts in it have `group_id` cleared and child groups
    /// have `parent_id` cleared (FK `ON DELETE SET NULL`).
    pub fn delete_group(&mut self, id: &str) -> VaultResult<()> {
        self.conn
            .execute("DELETE FROM groups WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Credentials
    // ------------------------------------------------------------------

    /// List all credentials ordered by name.
    pub fn list_credentials(&self) -> VaultResult<Vec<Credential>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, kind, username, key_algorithm, public_key, has_passphrase,
                    created_at, updated_at
             FROM credentials ORDER BY name COLLATE NOCASE, id",
        )?;
        let rows = stmt.query_map([], raw_credential_from_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(parse_credential(row?)?);
        }
        Ok(out)
    }

    /// Get a credential by id.
    pub fn get_credential(&self, id: &str) -> VaultResult<Option<Credential>> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, name, kind, username, key_algorithm, public_key, has_passphrase,
                        created_at, updated_at
                 FROM credentials WHERE id = ?1",
                params![id],
                raw_credential_from_row,
            )
            .optional()?;
        raw.map(parse_credential).transpose()
    }

    /// Insert or update a credential.
    pub fn upsert_credential(&mut self, credential: &Credential) -> VaultResult<()> {
        self.conn.execute(
            "INSERT INTO credentials (
                id, name, kind, username, key_algorithm, public_key, has_passphrase,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                kind = excluded.kind,
                username = excluded.username,
                key_algorithm = excluded.key_algorithm,
                public_key = excluded.public_key,
                has_passphrase = excluded.has_passphrase,
                created_at = excluded.created_at,
                updated_at = excluded.updated_at",
            params![
                credential.id,
                credential.name,
                credential.kind.as_str(),
                credential.username,
                credential.key_algorithm,
                credential.public_key,
                credential.has_passphrase,
                credential.created_at,
                credential.updated_at
            ],
        )?;
        Ok(())
    }

    /// Delete a credential and all its owned secrets in one transaction.
    pub fn delete_credential(&mut self, id: &str) -> VaultResult<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM secrets WHERE owner_kind = 'credential' AND owner_id = ?1",
            params![id],
        )?;
        tx.execute("DELETE FROM credentials WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Forwards
    // ------------------------------------------------------------------

    /// List all forwarding rules.
    pub fn list_forwards(&self) -> VaultResult<Vec<ForwardRule>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, host_id, kind, bind_host, bind_port, target_host,
                    target_port, auto_start
             FROM forwards ORDER BY host_id, bind_port, id",
        )?;
        let rows = stmt.query_map([], raw_forward_from_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(parse_forward(row?)?);
        }
        Ok(out)
    }

    /// List forwarding rules for one host.
    pub fn list_forwards_for_host(&self, host_id: &str) -> VaultResult<Vec<ForwardRule>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, host_id, kind, bind_host, bind_port, target_host,
                    target_port, auto_start
             FROM forwards WHERE host_id = ?1 ORDER BY bind_port, id",
        )?;
        let rows = stmt.query_map(params![host_id], raw_forward_from_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(parse_forward(row?)?);
        }
        Ok(out)
    }

    /// Get a forwarding rule by id.
    pub fn get_forward(&self, id: &str) -> VaultResult<Option<ForwardRule>> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, host_id, kind, bind_host, bind_port, target_host,
                        target_port, auto_start
                 FROM forwards WHERE id = ?1",
                params![id],
                raw_forward_from_row,
            )
            .optional()?;
        raw.map(parse_forward).transpose()
    }

    /// Insert or update a forwarding rule.
    pub fn upsert_forward(&mut self, rule: &ForwardRule) -> VaultResult<()> {
        self.conn.execute(
            "INSERT INTO forwards (
                id, host_id, kind, bind_host, bind_port, target_host, target_port,
                auto_start
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
                host_id = excluded.host_id,
                kind = excluded.kind,
                bind_host = excluded.bind_host,
                bind_port = excluded.bind_port,
                target_host = excluded.target_host,
                target_port = excluded.target_port,
                auto_start = excluded.auto_start",
            params![
                rule.id,
                rule.host_id,
                rule.kind.as_str(),
                rule.bind_host,
                rule.bind_port,
                rule.target_host,
                rule.target_port,
                rule.auto_start
            ],
        )?;
        Ok(())
    }

    /// Delete a forwarding rule.
    pub fn delete_forward(&mut self, id: &str) -> VaultResult<()> {
        self.conn
            .execute("DELETE FROM forwards WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Known hosts
    // ------------------------------------------------------------------

    /// List all known host keys ordered by host and port.
    pub fn list_known_hosts(&self) -> VaultResult<Vec<KnownHostRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT host, port, key_type, public_key, fingerprint, added_at
             FROM known_hosts ORDER BY host COLLATE NOCASE, port",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(KnownHostRecord {
                host: row.get(0)?,
                port: row.get(1)?,
                key_type: row.get(2)?,
                public_key: row.get(3)?,
                fingerprint: row.get(4)?,
                added_at: row.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Get the known host key for `host:port`.
    pub fn get_known_host(&self, host: &str, port: u16) -> VaultResult<Option<KnownHostRecord>> {
        Ok(self
            .conn
            .query_row(
                "SELECT host, port, key_type, public_key, fingerprint, added_at
                 FROM known_hosts WHERE host = ?1 AND port = ?2",
                params![host, port],
                |row| {
                    Ok(KnownHostRecord {
                        host: row.get(0)?,
                        port: row.get(1)?,
                        key_type: row.get(2)?,
                        public_key: row.get(3)?,
                        fingerprint: row.get(4)?,
                        added_at: row.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Insert or replace the known host key for `record.host:record.port`.
    pub fn upsert_known_host(&mut self, record: &KnownHostRecord) -> VaultResult<()> {
        self.conn.execute(
            "INSERT INTO known_hosts (host, port, key_type, public_key, fingerprint, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(host, port) DO UPDATE SET
                key_type = excluded.key_type,
                public_key = excluded.public_key,
                fingerprint = excluded.fingerprint,
                added_at = excluded.added_at",
            params![
                record.host,
                record.port,
                record.key_type,
                record.public_key,
                record.fingerprint,
                record.added_at
            ],
        )?;
        Ok(())
    }

    /// Delete the known host key for `host:port`.
    pub fn delete_known_host(&mut self, host: &str, port: u16) -> VaultResult<()> {
        self.conn.execute(
            "DELETE FROM known_hosts WHERE host = ?1 AND port = ?2",
            params![host, port],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Settings (raw strings and JSON values)
    // ------------------------------------------------------------------

    /// Get a raw setting value.
    pub fn get_setting(&self, key: &str) -> VaultResult<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Set a raw setting value.
    pub fn set_setting(&mut self, key: &str, value: &str) -> VaultResult<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
                value = excluded.value,
                updated_at = excluded.updated_at",
            params![key, value, now_unix()],
        )?;
        Ok(())
    }

    /// Delete a setting.
    pub fn delete_setting(&mut self, key: &str) -> VaultResult<()> {
        self.conn
            .execute("DELETE FROM settings WHERE key = ?1", params![key])?;
        Ok(())
    }

    /// Get a setting parsed as JSON.
    pub fn get_setting_json(&self, key: &str) -> VaultResult<Option<Value>> {
        match self.get_setting(key)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    /// Store a setting as JSON.
    pub fn set_setting_json(&mut self, key: &str, value: &Value) -> VaultResult<()> {
        let raw = serde_json::to_string(value)?;
        self.set_setting(key, &raw)
    }

    /// List all settings parsed as JSON.
    pub fn list_settings(&self) -> VaultResult<BTreeMap<String, Value>> {
        let mut stmt = self
            .conn
            .prepare("SELECT key, value FROM settings ORDER BY key")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (key, raw) = row?;
            out.insert(key, serde_json::from_str(&raw)?);
        }
        Ok(out)
    }

    // ------------------------------------------------------------------
    // Secrets (per-field XChaCha20-Poly1305)
    // ------------------------------------------------------------------

    /// Encrypt and store a secret value.
    pub fn set_secret(
        &mut self,
        owner_kind: &str,
        owner_id: &str,
        field: &str,
        value: &str,
    ) -> VaultResult<()> {
        let dek = self.require_dek()?;
        validate_secret_key(owner_kind, owner_id, field)?;
        let (nonce, ciphertext) = encrypt_secret(&dek, owner_kind, owner_id, field, value)?;
        upsert_secret_raw(
            &self.conn,
            owner_kind,
            owner_id,
            field,
            &nonce,
            &ciphertext,
            CURRENT_KEY_VERSION,
            now_unix(),
        )
    }

    /// Decrypt and return a secret value, or `None` if absent.
    pub fn get_secret(
        &self,
        owner_kind: &str,
        owner_id: &str,
        field: &str,
    ) -> VaultResult<Option<Zeroizing<String>>> {
        let dek = self.require_dek()?;
        validate_secret_key(owner_kind, owner_id, field)?;
        let row = self
            .conn
            .query_row(
                "SELECT nonce, ciphertext, key_version FROM secrets
                 WHERE owner_kind = ?1 AND owner_id = ?2 AND field = ?3",
                params![owner_kind, owner_id, field],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        match row {
            None => Ok(None),
            Some((nonce, ciphertext, key_version)) => {
                if key_version != CURRENT_KEY_VERSION {
                    return Err(VaultError::UnsupportedKeyVersion(key_version));
                }
                let value = decrypt_secret(&dek, owner_kind, owner_id, field, &nonce, &ciphertext)?;
                Ok(Some(value))
            }
        }
    }

    /// Delete a secret value (idempotent).
    pub fn delete_secret(
        &mut self,
        owner_kind: &str,
        owner_id: &str,
        field: &str,
    ) -> VaultResult<()> {
        if self.dek.is_none() {
            return Err(VaultError::Locked);
        }
        validate_secret_key(owner_kind, owner_id, field)?;
        self.conn.execute(
            "DELETE FROM secrets WHERE owner_kind = ?1 AND owner_id = ?2 AND field = ?3",
            params![owner_kind, owner_id, field],
        )?;
        Ok(())
    }

    /// Whether a secret row exists (requires unlocked vault).
    pub fn has_secret(&self, owner_kind: &str, owner_id: &str, field: &str) -> VaultResult<bool> {
        if self.dek.is_none() {
            return Err(VaultError::Locked);
        }
        validate_secret_key(owner_kind, owner_id, field)?;
        let exists: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM secrets
             WHERE owner_kind = ?1 AND owner_id = ?2 AND field = ?3)",
            params![owner_kind, owner_id, field],
            |row| row.get(0),
        )?;
        Ok(exists != 0)
    }

    /// Store a credential's private key (field `"private_key"`) and optional
    /// passphrase (field `"passphrase"`) transactionally.
    ///
    /// Passing `None` for `passphrase` removes any previously stored
    /// passphrase. If a credential row with this id exists, its
    /// `has_passphrase` flag and `updated_at` are updated to match.
    pub fn store_private_key(
        &mut self,
        credential_id: &str,
        openssh_key_text: &str,
        passphrase: Option<&str>,
    ) -> VaultResult<()> {
        let dek = self.require_dek()?;
        if credential_id.is_empty() {
            return Err(VaultError::InvalidData(
                "credential id must not be empty".to_string(),
            ));
        }
        let (key_nonce, key_ciphertext) = encrypt_secret(
            &dek,
            "credential",
            credential_id,
            "private_key",
            openssh_key_text,
        )?;
        let pass_encrypted = match passphrase {
            Some(pass) => Some(encrypt_secret(
                &dek,
                "credential",
                credential_id,
                "passphrase",
                pass,
            )?),
            None => None,
        };
        let now = now_unix();
        let tx = self.conn.transaction()?;
        upsert_secret_raw(
            &tx,
            "credential",
            credential_id,
            "private_key",
            &key_nonce,
            &key_ciphertext,
            CURRENT_KEY_VERSION,
            now,
        )?;
        match pass_encrypted {
            Some((nonce, ciphertext)) => {
                upsert_secret_raw(
                    &tx,
                    "credential",
                    credential_id,
                    "passphrase",
                    &nonce,
                    &ciphertext,
                    CURRENT_KEY_VERSION,
                    now,
                )?;
            }
            None => {
                tx.execute(
                    "DELETE FROM secrets
                     WHERE owner_kind = 'credential' AND owner_id = ?1 AND field = 'passphrase'",
                    params![credential_id],
                )?;
            }
        }
        tx.execute(
            "UPDATE credentials SET has_passphrase = ?1, updated_at = ?2 WHERE id = ?3",
            params![passphrase.is_some(), now, credential_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Alias for [`Vault::store_private_key`] matching the architecture doc.
    pub fn import_credential_key(
        &mut self,
        id: &str,
        key_text: &str,
        passphrase: Option<&str>,
    ) -> VaultResult<()> {
        self.store_private_key(id, key_text, passphrase)
    }

    /// Convenience: read a credential's stored private key text.
    pub fn get_credential_key(
        &self,
        credential_id: &str,
    ) -> VaultResult<Option<Zeroizing<String>>> {
        self.get_secret("credential", credential_id, "private_key")
    }

    /// Convenience: read a credential's stored key passphrase.
    pub fn get_credential_passphrase(
        &self,
        credential_id: &str,
    ) -> VaultResult<Option<Zeroizing<String>>> {
        self.get_secret("credential", credential_id, "passphrase")
    }

    /// Convenience: read a host's stored password (`host`/`password`).
    pub fn get_host_password(&self, host_id: &str) -> VaultResult<Option<Zeroizing<String>>> {
        self.get_secret("host", host_id, "password")
    }

    /// Convenience: store a host's password (`host`/`password`).
    pub fn set_host_password(&mut self, host_id: &str, password: &str) -> VaultResult<()> {
        self.set_secret("host", host_id, "password", password)
    }

    /// Checkpoint the WAL into the main database file (useful before backups
    /// and in tests that scan the raw database bytes).
    pub fn checkpoint(&self) -> VaultResult<()> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    /// Raw SQLite connection access for crate-internal tamper/migration tests.
    #[cfg(test)]
    pub(crate) fn raw_connection(&self) -> &Connection {
        &self.conn
    }
}

fn validate_secret_key(owner_kind: &str, owner_id: &str, field: &str) -> VaultResult<()> {
    if owner_kind.is_empty() || owner_id.is_empty() || field.is_empty() {
        return Err(VaultError::InvalidData(
            "secret owner kind, owner id, and field must not be empty".to_string(),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_secret_raw(
    conn: &Connection,
    owner_kind: &str,
    owner_id: &str,
    field: &str,
    nonce: &[u8; 24],
    ciphertext: &[u8],
    key_version: i64,
    updated_at: i64,
) -> VaultResult<()> {
    conn.execute(
        "INSERT INTO secrets (owner_kind, owner_id, field, nonce, ciphertext, key_version, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(owner_kind, owner_id, field) DO UPDATE SET
            nonce = excluded.nonce,
            ciphertext = excluded.ciphertext,
            key_version = excluded.key_version,
            updated_at = excluded.updated_at",
        params![
            owner_kind,
            owner_id,
            field,
            nonce.as_slice(),
            ciphertext,
            key_version,
            updated_at
        ],
    )?;
    Ok(())
}

fn prepare_db_path(data_dir: &Path) -> VaultResult<PathBuf> {
    std::fs::create_dir_all(data_dir)?;
    Ok(data_dir.join("vault.db"))
}

#[cfg(unix)]
fn restrict_file_permissions(db_path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = std::fs::metadata(db_path) {
        let mut perms = metadata.permissions();
        perms.set_mode(0o600);
        if let Err(err) = std::fs::set_permissions(db_path, perms) {
            tracing::warn!(error = %err, "failed to restrict vault.db permissions");
        }
    }
}

// ----------------------------------------------------------------------
// Row decoding helpers
// ----------------------------------------------------------------------

struct RawHost {
    id: String,
    name: String,
    group_id: Option<String>,
    address: String,
    port: u16,
    username: Option<String>,
    auth_json: String,
    route_json: String,
    options_json: String,
    created_at: i64,
    updated_at: i64,
}

fn raw_host_from_row(row: &Row<'_>) -> rusqlite::Result<RawHost> {
    Ok(RawHost {
        id: row.get(0)?,
        name: row.get(1)?,
        group_id: row.get(2)?,
        address: row.get(3)?,
        port: row.get(4)?,
        username: row.get(5)?,
        auth_json: row.get(6)?,
        route_json: row.get(7)?,
        options_json: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

fn parse_host(raw: RawHost) -> VaultResult<Host> {
    let auth: HostAuth = serde_json::from_str(&raw.auth_json)?;
    let route: HostRoute = serde_json::from_str(&raw.route_json)?;
    let options: HostOptions = serde_json::from_str(&raw.options_json)?;
    Ok(Host {
        id: raw.id,
        name: raw.name,
        group_id: raw.group_id,
        address: raw.address,
        port: raw.port,
        username: raw.username,
        auth,
        route,
        options,
        created_at: raw.created_at,
        updated_at: raw.updated_at,
    })
}

struct RawCredential {
    id: String,
    name: String,
    kind: String,
    username: Option<String>,
    key_algorithm: Option<String>,
    public_key: Option<String>,
    has_passphrase: bool,
    created_at: i64,
    updated_at: i64,
}

fn raw_credential_from_row(row: &Row<'_>) -> rusqlite::Result<RawCredential> {
    Ok(RawCredential {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: row.get(2)?,
        username: row.get(3)?,
        key_algorithm: row.get(4)?,
        public_key: row.get(5)?,
        has_passphrase: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

fn parse_credential(raw: RawCredential) -> VaultResult<Credential> {
    let kind = CredentialKind::parse(&raw.kind)
        .ok_or_else(|| VaultError::InvalidData(format!("invalid credential kind: {}", raw.kind)))?;
    Ok(Credential {
        id: raw.id,
        name: raw.name,
        kind,
        username: raw.username,
        key_algorithm: raw.key_algorithm,
        public_key: raw.public_key,
        has_passphrase: raw.has_passphrase,
        created_at: raw.created_at,
        updated_at: raw.updated_at,
    })
}

struct RawForward {
    id: String,
    host_id: String,
    kind: String,
    bind_host: String,
    bind_port: u16,
    target_host: Option<String>,
    target_port: Option<u16>,
    auto_start: bool,
}

fn raw_forward_from_row(row: &Row<'_>) -> rusqlite::Result<RawForward> {
    Ok(RawForward {
        id: row.get(0)?,
        host_id: row.get(1)?,
        kind: row.get(2)?,
        bind_host: row.get(3)?,
        bind_port: row.get(4)?,
        target_host: row.get(5)?,
        target_port: row.get(6)?,
        auto_start: row.get(7)?,
    })
}

fn parse_forward(raw: RawForward) -> VaultResult<ForwardRule> {
    let kind = ForwardKind::parse(&raw.kind)
        .ok_or_else(|| VaultError::InvalidData(format!("invalid forward kind: {}", raw.kind)))?;
    Ok(ForwardRule {
        id: raw.id,
        host_id: raw.host_id,
        kind,
        bind_host: raw.bind_host,
        bind_port: raw.bind_port,
        target_host: raw.target_host,
        target_port: raw.target_port,
        auto_start: raw.auto_start,
    })
}
