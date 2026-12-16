//! SQLite schema, pragmas, and migrations.

use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::crypto::KdfParams;
use crate::error::{VaultError, VaultResult};
use crate::util::now_unix;

/// Current database schema version stored in `PRAGMA user_version`.
pub const SCHEMA_VERSION: i32 = 1;

const V1_SCHEMA: &str = r#"
CREATE TABLE vault_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    vault_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    kdf_algorithm TEXT NOT NULL,
    kdf_mem_kib INTEGER NOT NULL,
    kdf_time_cost INTEGER NOT NULL,
    kdf_parallelism INTEGER NOT NULL,
    kdf_output_len INTEGER NOT NULL,
    password_salt BLOB,
    wrapped_dek_password BLOB,
    keychain_account TEXT,
    wrapped_dek_keychain BLOB,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE groups (
    id TEXT PRIMARY KEY NOT NULL,
    parent_id TEXT REFERENCES groups(id) ON DELETE SET NULL,
    name TEXT NOT NULL,
    sort INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE credentials (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    username TEXT,
    key_algorithm TEXT,
    public_key TEXT,
    has_passphrase INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE hosts (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    group_id TEXT REFERENCES groups(id) ON DELETE SET NULL,
    address TEXT NOT NULL,
    port INTEGER NOT NULL,
    username TEXT,
    auth_json TEXT NOT NULL,
    route_json TEXT NOT NULL,
    options_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE INDEX idx_hosts_group_id ON hosts(group_id);

CREATE TABLE forwards (
    id TEXT PRIMARY KEY NOT NULL,
    host_id TEXT NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    bind_host TEXT NOT NULL,
    bind_port INTEGER NOT NULL,
    target_host TEXT,
    target_port INTEGER,
    auto_start INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX idx_forwards_host_id ON forwards(host_id);

CREATE TABLE known_hosts (
    host TEXT NOT NULL,
    port INTEGER NOT NULL,
    key_type TEXT NOT NULL,
    public_key TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    added_at INTEGER NOT NULL,
    PRIMARY KEY (host, port)
) STRICT;

CREATE TABLE settings (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE secrets (
    owner_kind TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    field TEXT NOT NULL,
    nonce BLOB NOT NULL,
    ciphertext BLOB NOT NULL,
    key_version INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (owner_kind, owner_id, field)
) STRICT;
"#;

/// Configure connection-level pragmas (WAL, foreign keys, busy timeout).
pub(crate) fn configure_connection(conn: &Connection) -> VaultResult<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;\
         PRAGMA foreign_keys = ON;\
         PRAGMA synchronous = NORMAL;\
         PRAGMA busy_timeout = 5000;",
    )?;
    Ok(())
}

/// Run schema migrations idempotently using `PRAGMA user_version`.
pub(crate) fn run_migrations(conn: &mut Connection) -> VaultResult<()> {
    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(VaultError::UnsupportedSchemaVersion {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    if version < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(V1_SCHEMA)?;
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()?;
    }
    Ok(())
}

/// Metadata row from `vault_meta` (singleton).
#[derive(Debug, Clone)]
pub(crate) struct VaultMeta {
    pub vault_id: String,
    pub version: i64,
    pub kdf: KdfParams,
    pub password_salt: Option<Vec<u8>>,
    pub wrapped_dek_password: Option<Vec<u8>>,
    pub keychain_account: Option<String>,
    pub wrapped_dek_keychain: Option<Vec<u8>>,
}

/// Ensure the singleton `vault_meta` row exists on a fresh database.
pub(crate) fn ensure_meta(conn: &Connection) -> VaultResult<()> {
    let defaults = KdfParams::default();
    let now = now_unix();
    let new_id = Uuid::new_v4().to_string();
    conn.execute(
        "INSERT OR IGNORE INTO vault_meta (
            id, vault_id, version, kdf_algorithm, kdf_mem_kib, kdf_time_cost,
            kdf_parallelism, kdf_output_len, created_at, updated_at
         ) VALUES (1, ?1, 1, 'argon2id', ?2, ?3, ?4, ?5, ?6, ?6)",
        params![
            new_id,
            defaults.m_cost,
            defaults.t_cost,
            defaults.p_cost,
            defaults.output_len,
            now
        ],
    )?;
    Ok(())
}

/// Load the singleton metadata row.
pub(crate) fn load_meta(conn: &Connection) -> VaultResult<VaultMeta> {
    let row = conn
        .query_row(
            "SELECT vault_id, version, kdf_algorithm, kdf_mem_kib, kdf_time_cost,
                    kdf_parallelism, kdf_output_len, password_salt,
                    wrapped_dek_password, keychain_account, wrapped_dek_keychain
             FROM vault_meta WHERE id = 1",
            [],
            |row| {
                let algorithm: String = row.get(2)?;
                Ok((
                    VaultMeta {
                        vault_id: row.get(0)?,
                        version: row.get(1)?,
                        kdf: KdfParams {
                            m_cost: row.get(3)?,
                            t_cost: row.get(4)?,
                            p_cost: row.get(5)?,
                            output_len: row.get(6)?,
                        },
                        password_salt: row.get(7)?,
                        wrapped_dek_password: row.get(8)?,
                        keychain_account: row.get(9)?,
                        wrapped_dek_keychain: row.get(10)?,
                    },
                    algorithm,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| VaultError::InvalidData("vault_meta row is missing".to_string()))?;
    let (meta, algorithm) = row;
    if algorithm != "argon2id" {
        return Err(VaultError::InvalidData(format!(
            "unsupported KDF algorithm: {algorithm}"
        )));
    }
    if meta.version != 1 {
        return Err(VaultError::InvalidData(format!(
            "unsupported envelope version: {}",
            meta.version
        )));
    }
    Ok(meta)
}
