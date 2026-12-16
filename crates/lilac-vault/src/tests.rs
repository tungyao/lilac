use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use rusqlite::{Connection, params};
use serde_json::json;
use tempfile::TempDir;

use crate::{
    CURRENT_KEY_VERSION, Credential, CredentialKind, ForwardKind, ForwardRule, Group, Host,
    HostAuth, HostOptions, HostRoute, KDF_MEMORY_KIB, KDF_PARALLELISM, KDF_TIME_COST,
    KEYRING_SERVICE, KeyStore, KnownHostRecord, MemoryKeyStore, ProxyKind, SCHEMA_VERSION,
    SystemKeyStore, Vault, VaultError, VaultResult, db,
};

struct UnavailableKeyStore;

impl KeyStore for UnavailableKeyStore {
    fn get(&self, _account: &str) -> VaultResult<Option<Vec<u8>>> {
        Err(VaultError::KeychainUnavailable)
    }
    fn set(&self, _account: &str, _value: &[u8]) -> VaultResult<()> {
        Err(VaultError::KeychainUnavailable)
    }
    fn delete(&self, _account: &str) -> VaultResult<()> {
        Err(VaultError::KeychainUnavailable)
    }
    fn available(&self) -> bool {
        false
    }
}

fn open_mem(dir: &Path, ks: &Arc<MemoryKeyStore>) -> Vault {
    Vault::open_with_key_store(dir, ks.clone()).expect("open vault")
}

fn sample_host(name: &str) -> Host {
    Host::new(name, format!("{name}.example.test"), 22)
}

fn assert_locked<T: std::fmt::Debug>(result: VaultResult<T>) {
    match result {
        Err(VaultError::Locked) => {}
        other => panic!("expected Locked, got {other:?}"),
    }
}

#[test]
fn migrations_are_idempotent_and_pragmas_are_set() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("vault.db");
    let mut conn = Connection::open(&db_path).unwrap();
    db::configure_connection(&conn).unwrap();
    db::run_migrations(&mut conn).unwrap();
    db::run_migrations(&mut conn).unwrap();

    let version: i32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert_eq!(version, 1);

    let journal: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(journal.to_lowercase(), "wal");
    let fk: i32 = conn
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .unwrap();
    assert_eq!(fk, 1);

    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap();
    let names: HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    for expected in [
        "vault_meta",
        "hosts",
        "groups",
        "credentials",
        "known_hosts",
        "forwards",
        "settings",
        "secrets",
    ] {
        assert!(names.contains(expected), "missing table {expected}");
    }
    drop(stmt);
    drop(conn);

    // Reopening through Vault must keep the same schema version and data.
    let ks = Arc::new(MemoryKeyStore::new());
    let v = open_mem(tmp.path(), &ks);
    assert_eq!(
        v.raw_connection()
            .pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
            .unwrap(),
        1
    );
    assert_eq!(v.vault_id().len(), 36);
    let meta_kdf: (u32, u32, u32) = v
        .raw_connection()
        .query_row(
            "SELECT kdf_mem_kib, kdf_time_cost, kdf_parallelism FROM vault_meta WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(meta_kdf, (KDF_MEMORY_KIB, KDF_TIME_COST, KDF_PARALLELISM));
    assert_eq!(KEYRING_SERVICE, "lilac");
    assert_eq!(CURRENT_KEY_VERSION, 1);
}

#[test]
fn persistence_and_reopen_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let ks = Arc::new(MemoryKeyStore::new());

    let (host_id, group_id, cred_id, forward_id) = {
        let mut v = open_mem(tmp.path(), &ks);
        assert!(!v.is_locked());
        assert!(v.has_keychain_wrap());
        assert!(!v.needs_protection());

        let mut group = Group::new("Production");
        group.sort = 5;
        v.upsert_group(&group).unwrap();

        let mut host = sample_host("prod-web");
        host.group_id = Some(group.id.clone());
        host.username = Some("deploy".to_string());
        host.auth = HostAuth::Password;
        host.route = HostRoute::Jump {
            host_ids: vec!["jump-1".to_string(), "jump-2".to_string()],
        };
        host.options = HostOptions {
            keepalive_secs: 45,
            legacy_algorithms: true,
            charset: "utf-8".to_string(),
            backspace: "ctrl-h".to_string(),
            totp_enabled: true,
            login_commands: vec!["cd /srv".to_string(), "tmux a".to_string()],
            compression: Some(true),
            nodelay: Some(false),
        };
        v.upsert_host(&host).unwrap();
        v.set_host_password(&host.id, "persisted-password-密码")
            .unwrap();

        let mut cred = Credential::new("deploy-key", CredentialKind::Key);
        cred.username = Some("deploy".to_string());
        cred.key_algorithm = Some("ssh-ed25519".to_string());
        cred.public_key = Some("ssh-ed25519 AAAA... deploy".to_string());
        v.upsert_credential(&cred).unwrap();
        v.store_private_key(
            &cred.id,
            "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----",
            Some("key-pass"),
        )
        .unwrap();

        let forward = ForwardRule {
            id: "fwd-1".to_string(),
            host_id: host.id.clone(),
            kind: ForwardKind::Local,
            bind_host: "127.0.0.1".to_string(),
            bind_port: 15432,
            target_host: Some("db.internal".to_string()),
            target_port: Some(5432),
            auto_start: true,
        };
        v.upsert_forward(&forward).unwrap();

        v.upsert_known_host(&KnownHostRecord {
            host: "prod-web.example.test".to_string(),
            port: 22,
            key_type: "ssh-ed25519".to_string(),
            public_key: "AAAAC3NzaC1lZDI1NTE5AAAA".to_string(),
            fingerprint: "SHA256:abc".to_string(),
            added_at: 1_700_000_000,
        })
        .unwrap();
        v.set_setting_json("ui", &json!({"theme": "lavender"}))
            .unwrap();
        v.checkpoint().unwrap();

        (host.id, group.id, cred.id, forward.id)
    };

    // Reopen with the same MemoryKeyStore: auto-unlock via keychain wrap.
    let mut v = open_mem(tmp.path(), &ks);
    assert!(!v.is_locked());

    let host = v.get_host(&host_id).unwrap().unwrap();
    assert_eq!(host.name, "prod-web");
    assert_eq!(host.group_id.as_deref(), Some(group_id.as_str()));
    assert_eq!(host.address, "prod-web.example.test");
    assert_eq!(host.port, 22);
    assert_eq!(host.username.as_deref(), Some("deploy"));
    assert_eq!(host.auth, HostAuth::Password);
    assert_eq!(
        host.route,
        HostRoute::Jump {
            host_ids: vec!["jump-1".to_string(), "jump-2".to_string()]
        }
    );
    assert_eq!(host.options.keepalive_secs, 45);
    assert!(host.options.legacy_algorithms);
    assert_eq!(host.options.charset, "utf-8");
    assert_eq!(host.options.backspace, "ctrl-h");
    assert!(host.options.totp_enabled);
    assert_eq!(host.options.login_commands.len(), 2);
    assert_eq!(host.options.compression, Some(true));
    assert_eq!(host.options.nodelay, Some(false));
    assert_eq!(
        v.get_host_password(&host_id).unwrap().unwrap().as_str(),
        "persisted-password-密码"
    );

    let creds = v.list_credentials().unwrap();
    assert_eq!(creds.len(), 1);
    assert_eq!(creds[0].id, cred_id);
    assert_eq!(creds[0].kind, CredentialKind::Key);
    assert_eq!(creds[0].key_algorithm.as_deref(), Some("ssh-ed25519"));
    assert_eq!(
        creds[0].public_key.as_deref(),
        Some("ssh-ed25519 AAAA... deploy")
    );
    assert!(creds[0].has_passphrase);
    assert_eq!(
        v.get_credential_key(&cred_id).unwrap().unwrap().as_str(),
        "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----"
    );
    assert_eq!(
        v.get_credential_passphrase(&cred_id)
            .unwrap()
            .unwrap()
            .as_str(),
        "key-pass"
    );

    let groups = v.list_groups().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].id, group_id);
    assert_eq!(groups[0].sort, 5);

    let forwards = v.list_forwards().unwrap();
    assert_eq!(forwards.len(), 1);
    assert_eq!(forwards[0].id, forward_id);
    assert_eq!(forwards[0].kind, ForwardKind::Local);
    assert_eq!(forwards[0].target_host.as_deref(), Some("db.internal"));
    assert_eq!(forwards[0].target_port, Some(5432));
    assert!(forwards[0].auto_start);

    let kh = v
        .get_known_host("prod-web.example.test", 22)
        .unwrap()
        .unwrap();
    assert_eq!(kh.key_type, "ssh-ed25519");
    assert_eq!(kh.added_at, 1_700_000_000);

    assert_eq!(
        v.get_setting_json("ui").unwrap().unwrap(),
        json!({"theme": "lavender"})
    );

    v.lock();
    assert_locked(v.get_host_password(&host_id));
    v.unlock_with_keychain().unwrap();
    assert_eq!(
        v.get_host_password(&host_id).unwrap().unwrap().as_str(),
        "persisted-password-密码"
    );
}

#[test]
fn keychain_wrap_lock_unlock_and_reopen() {
    let tmp = TempDir::new().unwrap();
    let ks = Arc::new(MemoryKeyStore::new());
    let mut v = open_mem(tmp.path(), &ks);
    assert!(!v.is_locked());
    assert!(v.has_keychain_wrap());
    assert!(!v.has_master_password());
    assert!(!v.needs_protection());
    assert!(v.keychain_available());

    let account = v.keychain_account();
    assert_eq!(account, format!("vault-key:{}", v.vault_id()));
    assert!(ks.contains(&account));
    assert!(v.get_secret("host", "h1", "password").unwrap().is_none());
    v.set_secret("host", "h1", "password", "kc-secret").unwrap();
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "kc-secret"
    );
    assert!(v.has_secret("host", "h1", "password").unwrap());

    // Metadata remains readable while locked; secret ops return Locked.
    let mut host = sample_host("locked-host");
    v.upsert_host(&host).unwrap();
    v.lock();
    assert!(v.is_locked());
    assert_eq!(v.list_hosts().unwrap().len(), 1);
    assert!(v.get_host(&host.id).unwrap().is_some());
    assert_locked(v.get_secret("host", "h1", "password"));
    assert_locked(v.set_secret("host", "h1", "password", "x"));
    assert_locked(v.delete_secret("host", "h1", "password"));
    assert_locked(v.has_secret("host", "h1", "password"));
    assert_locked(v.store_private_key("c1", "key", None));

    // Metadata writes and settings still work while locked.
    host.name = "renamed-while-locked".to_string();
    v.upsert_host(&host).unwrap();
    v.set_setting("font_size", "14").unwrap();
    assert_eq!(v.get_setting("font_size").unwrap().as_deref(), Some("14"));

    v.unlock_with_keychain().unwrap();
    assert!(!v.is_locked());
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "kc-secret"
    );

    // Reopen auto-unlocks through keychain.
    v.lock();
    drop(v);
    let mut v = open_mem(tmp.path(), &ks);
    assert!(!v.is_locked());
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "kc-secret"
    );

    // Missing keychain entry: unlock fails cleanly, reopen stays locked.
    v.lock();
    ks.delete(&account).unwrap();
    assert!(matches!(
        v.unlock_with_keychain(),
        Err(VaultError::KeychainEntryMissing)
    ));
    assert!(v.is_locked());
    drop(v);
    let v = open_mem(tmp.path(), &ks);
    assert!(v.is_locked());
    assert_locked(v.get_secret("host", "h1", "password"));
    assert_eq!(v.list_hosts().unwrap().len(), 1);

    drop(v);

    // On-demand keychain wrap creation: simulate a fresh vault whose keychain
    // wrap metadata is missing while the DEK is still in memory (e.g. initial
    // keychain store write failed and is retried via `unlock_with_keychain`).
    let tmp2 = TempDir::new().unwrap();
    let ks2 = Arc::new(MemoryKeyStore::new());
    let mut v2 = open_mem(tmp2.path(), &ks2);
    assert!(!v2.is_locked());
    let account2 = v2.keychain_account();
    v2.raw_connection()
        .execute(
            "UPDATE vault_meta SET wrapped_dek_keychain = NULL, keychain_account = NULL WHERE id = 1",
            [],
        )
        .unwrap();
    ks2.delete(&account2).unwrap();
    assert!(!v2.has_keychain_wrap());
    v2.unlock_with_keychain().unwrap();
    assert!(v2.has_keychain_wrap());
    assert!(ks2.contains(&account2));
    v2.set_secret("host", "h2", "password", "again").unwrap();
    v2.lock();
    v2.unlock_with_keychain().unwrap();
    assert_eq!(
        v2.get_secret("host", "h2", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "again"
    );
    drop(v2);
    let v2 = open_mem(tmp2.path(), &ks2);
    assert!(!v2.is_locked());
    assert_eq!(
        v2.get_secret("host", "h2", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "again"
    );
}

#[test]
fn password_protection_flow() {
    let tmp = TempDir::new().unwrap();
    let ks = Arc::new(MemoryKeyStore::new());
    let mut v = open_mem(tmp.path(), &ks);

    // Empty password is rejected.
    assert!(matches!(
        v.enable_master_password(""),
        Err(VaultError::EmptyPassword)
    ));
    assert!(!v.has_master_password());

    v.enable_master_password("old-pw").unwrap();
    assert!(v.has_master_password());
    assert!(v.has_keychain_wrap());
    assert!(matches!(
        v.enable_master_password("another"),
        Err(VaultError::MasterPasswordAlreadySet)
    ));
    v.set_secret("host", "h1", "password", "pw-secret-value")
        .unwrap();

    v.lock();
    assert!(v.is_locked());
    assert!(matches!(
        v.enable_master_password("x"),
        Err(VaultError::Locked)
    ));
    assert_locked(v.get_secret("host", "h1", "password"));
    assert!(matches!(
        v.unlock_with_password("wrong"),
        Err(VaultError::InvalidPassword)
    ));
    assert!(v.is_locked());
    assert!(v.unlock_with_password("old-pw").is_ok());
    assert!(!v.is_locked());
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "pw-secret-value"
    );

    // Change password: wrong old fails without corrupting state; the old
    // password still works for a subsequent change.
    v.lock();
    assert!(matches!(
        v.change_master_password("wrong", "new-pw"),
        Err(VaultError::InvalidPassword)
    ));
    assert!(v.is_locked());
    v.change_master_password("old-pw", "new-pw").unwrap();
    assert!(!v.is_locked());
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "pw-secret-value"
    );

    // Old password no longer works; new password does; secrets intact.
    v.lock();
    assert!(matches!(
        v.unlock_with_password("old-pw"),
        Err(VaultError::InvalidPassword)
    ));
    assert!(v.is_locked());
    assert!(v.unlock_with_password("new-pw").is_ok());
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "pw-secret-value"
    );

    // Disable: wrong password fails; correct password removes only the wrap.
    assert!(matches!(
        v.disable_master_password("wrong"),
        Err(VaultError::InvalidPassword)
    ));
    assert!(v.has_master_password());
    v.disable_master_password("new-pw").unwrap();
    assert!(!v.has_master_password());
    assert!(v.has_keychain_wrap());
    assert!(!v.is_locked());
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "pw-secret-value"
    );
    assert!(matches!(
        v.unlock_with_password("new-pw"),
        Err(VaultError::NoMasterPassword)
    ));
    v.lock();
    v.unlock_with_keychain().unwrap();
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "pw-secret-value"
    );
}

#[test]
fn password_only_without_keychain() {
    let tmp = TempDir::new().unwrap();
    let unavailable = Arc::new(UnavailableKeyStore);
    let mut v = Vault::open_with_key_store(tmp.path(), unavailable.clone()).unwrap();
    assert!(!v.is_locked());
    assert!(!v.keychain_available());
    assert!(!v.has_keychain_wrap());
    assert!(v.needs_protection());
    assert!(matches!(
        v.enable_master_password(""),
        Err(VaultError::EmptyPassword)
    ));
    v.enable_master_password("only-pw").unwrap();
    assert!(v.has_master_password());
    assert!(!v.has_keychain_wrap());
    assert!(!v.needs_protection());
    v.set_secret("host", "h1", "password", "offline-secret")
        .unwrap();

    v.lock();
    assert!(matches!(
        v.unlock_with_keychain(),
        Err(VaultError::KeychainUnavailable)
    ));
    assert!(v.is_locked());
    // Disabling without any keychain protection is refused.
    assert!(matches!(
        v.disable_master_password("only-pw"),
        Err(VaultError::DisableWithoutKeychain)
    ));
    assert!(v.has_master_password());
    assert!(v.is_locked());
    v.unlock_with_password("only-pw").unwrap();
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "offline-secret"
    );

    // Reopen password-only DB: starts locked (no keychain wrap), metadata
    // readable, secrets require password unlock and persist.
    v.lock();
    drop(v);
    let mut v = Vault::open_with_key_store(tmp.path(), unavailable).unwrap();
    assert!(v.is_locked());
    assert!(v.has_master_password());
    assert_locked(v.get_secret("host", "h1", "password"));
    v.unlock_with_password("only-pw").unwrap();
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "offline-secret"
    );
}

#[test]
fn secrets_roundtrip_edges_and_private_keys() {
    let mut v = Vault::open_in_memory_for_tests().unwrap();
    assert!(!v.is_locked());

    let cjk = "密码-日本語-한국어-🔐-é";
    let large = format!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----",
        "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZWQyNTUx\n"
            .repeat(800)
    );
    assert!(large.len() > 60_000);

    v.set_secret("host", "h1", "password", "simple").unwrap();
    v.set_secret("host", "h1", "cjk", cjk).unwrap();
    v.set_secret("host", "h1", "empty", "").unwrap();
    v.set_secret("host", "h1", "large", &large).unwrap();

    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "simple"
    );
    assert_eq!(
        v.get_secret("host", "h1", "cjk").unwrap().unwrap().as_str(),
        cjk
    );
    assert_eq!(
        v.get_secret("host", "h1", "empty")
            .unwrap()
            .unwrap()
            .as_str(),
        ""
    );
    assert_eq!(
        v.get_secret("host", "h1", "large")
            .unwrap()
            .unwrap()
            .as_str(),
        large
    );
    assert!(v.has_secret("host", "h1", "cjk").unwrap());
    assert!(!v.has_secret("host", "h1", "missing").unwrap());
    assert!(v.get_secret("host", "h1", "missing").unwrap().is_none());

    // Overwrite changes ciphertext/nonce and roundtrips.
    let (n1, c1): (Vec<u8>, Vec<u8>) = v
        .raw_connection()
        .query_row(
            "SELECT nonce, ciphertext FROM secrets WHERE owner_id='h1' AND field='password'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    v.set_secret("host", "h1", "password", "simple-2").unwrap();
    let (n2, c2): (Vec<u8>, Vec<u8>) = v
        .raw_connection()
        .query_row(
            "SELECT nonce, ciphertext FROM secrets WHERE owner_id='h1' AND field='password'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_ne!(n1, n2);
    assert_ne!(c1, c2);
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "simple-2"
    );

    // Delete is idempotent.
    v.delete_secret("host", "h1", "empty").unwrap();
    assert!(!v.has_secret("host", "h1", "empty").unwrap());
    assert!(v.get_secret("host", "h1", "empty").unwrap().is_none());
    v.delete_secret("host", "h1", "empty").unwrap();
    v.delete_secret("host", "h1", "never-existed").unwrap();

    // Invalid keys.
    assert!(matches!(
        v.set_secret("", "h1", "password", "x"),
        Err(VaultError::InvalidData(_))
    ));
    assert!(matches!(
        v.get_secret("host", "h1", ""),
        Err(VaultError::InvalidData(_))
    ));

    // Private key helper updates credential metadata and manages passphrase.
    let mut cred = Credential::new("key1", CredentialKind::Key);
    cred.key_algorithm = Some("ssh-ed25519".to_string());
    v.upsert_credential(&cred).unwrap();
    v.store_private_key(&cred.id, &large, Some("pass-密"))
        .unwrap();
    assert_eq!(
        v.get_credential_key(&cred.id).unwrap().unwrap().as_str(),
        large
    );
    assert_eq!(
        v.get_credential_passphrase(&cred.id)
            .unwrap()
            .unwrap()
            .as_str(),
        "pass-密"
    );
    let stored = v.get_credential(&cred.id).unwrap().unwrap();
    assert!(stored.has_passphrase);
    assert!(stored.updated_at >= cred.updated_at);

    v.store_private_key(&cred.id, "key-v2", None).unwrap();
    assert_eq!(
        v.get_credential_key(&cred.id).unwrap().unwrap().as_str(),
        "key-v2"
    );
    assert!(v.get_credential_passphrase(&cred.id).unwrap().is_none());
    assert!(!v.get_credential(&cred.id).unwrap().unwrap().has_passphrase);

    // Architecture alias works and no credential row is required.
    v.import_credential_key("orphan-cred", "orphan-key", Some("pp"))
        .unwrap();
    assert_eq!(
        v.get_credential_key("orphan-cred")
            .unwrap()
            .unwrap()
            .as_str(),
        "orphan-key"
    );
}

#[test]
fn tamper_and_aad_binding_fail() {
    let tmp = TempDir::new().unwrap();
    let ks = Arc::new(MemoryKeyStore::new());
    let mut v = open_mem(tmp.path(), &ks);
    v.set_secret("host", "h1", "password", "tamper-target")
        .unwrap();
    v.set_secret("host", "h1", "field_a", "move-target")
        .unwrap();
    v.set_secret("host", "h1", "owner_move", "owner-target")
        .unwrap();

    let read_nonce_ct = |field: &str| -> (Vec<u8>, Vec<u8>) {
        v.raw_connection()
            .query_row(
                "SELECT nonce, ciphertext FROM secrets WHERE owner_kind='host' AND owner_id='h1' AND field=?1",
                params![field],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };

    // Ciphertext tamper (first byte and tag byte).
    let (nonce, ct) = read_nonce_ct("password");
    let mut bad = ct.clone();
    bad[0] ^= 0x01;
    v.raw_connection()
        .execute(
            "UPDATE secrets SET ciphertext=?1 WHERE owner_kind='host' AND owner_id='h1' AND field='password'",
            params![bad],
        )
        .unwrap();
    assert!(matches!(
        v.get_secret("host", "h1", "password"),
        Err(VaultError::DecryptionFailed)
    ));
    let mut bad_tag = ct.clone();
    let last = bad_tag.len() - 1;
    bad_tag[last] ^= 0x80;
    v.raw_connection()
        .execute(
            "UPDATE secrets SET ciphertext=?1 WHERE owner_kind='host' AND owner_id='h1' AND field='password'",
            params![bad_tag],
        )
        .unwrap();
    assert!(matches!(
        v.get_secret("host", "h1", "password"),
        Err(VaultError::DecryptionFailed)
    ));
    // Restore ciphertext, then tamper nonce.
    v.raw_connection()
        .execute(
            "UPDATE secrets SET ciphertext=?1 WHERE owner_kind='host' AND owner_id='h1' AND field='password'",
            params![ct],
        )
        .unwrap();
    assert_eq!(
        v.get_secret("host", "h1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "tamper-target"
    );
    let mut bad_nonce = nonce.clone();
    bad_nonce[0] ^= 0x01;
    v.raw_connection()
        .execute(
            "UPDATE secrets SET nonce=?1 WHERE owner_kind='host' AND owner_id='h1' AND field='password'",
            params![bad_nonce],
        )
        .unwrap();
    assert!(matches!(
        v.get_secret("host", "h1", "password"),
        Err(VaultError::DecryptionFailed)
    ));
    // Wrong nonce length is rejected as invalid data.
    v.raw_connection()
        .execute(
            "UPDATE secrets SET nonce=?1 WHERE owner_kind='host' AND owner_id='h1' AND field='password'",
            params![vec![0u8; 12]],
        )
        .unwrap();
    assert!(matches!(
        v.get_secret("host", "h1", "password"),
        Err(VaultError::InvalidData(_))
    ));

    // Move ciphertext to another field: AAD mismatch -> decryption fails.
    v.raw_connection()
        .execute(
            "INSERT INTO secrets (owner_kind, owner_id, field, nonce, ciphertext, key_version, updated_at)
             SELECT owner_kind, owner_id, 'field_b', nonce, ciphertext, key_version, updated_at
             FROM secrets WHERE owner_kind='host' AND owner_id='h1' AND field='field_a'",
            [],
        )
        .unwrap();
    assert!(matches!(
        v.get_secret("host", "h1", "field_b"),
        Err(VaultError::DecryptionFailed)
    ));
    assert_eq!(
        v.get_secret("host", "h1", "field_a")
            .unwrap()
            .unwrap()
            .as_str(),
        "move-target"
    );

    // Move ciphertext to another owner id: AAD mismatch.
    v.raw_connection()
        .execute(
            "INSERT INTO secrets (owner_kind, owner_id, field, nonce, ciphertext, key_version, updated_at)
             SELECT owner_kind, 'h2', field, nonce, ciphertext, key_version, updated_at
             FROM secrets WHERE owner_kind='host' AND owner_id='h1' AND field='owner_move'",
            [],
        )
        .unwrap();
    assert!(matches!(
        v.get_secret("host", "h2", "owner_move"),
        Err(VaultError::DecryptionFailed)
    ));

    // Unsupported key version.
    v.raw_connection()
        .execute(
            "UPDATE secrets SET key_version=99 WHERE owner_kind='host' AND owner_id='h1' AND field='owner_move'",
            [],
        )
        .unwrap();
    assert!(matches!(
        v.get_secret("host", "h1", "owner_move"),
        Err(VaultError::UnsupportedKeyVersion(99))
    ));

    // Wrong key / locked vault cannot decrypt either.
    assert!(!format!("{:?}", VaultError::DecryptionFailed).contains("tamper-target"));
}

#[test]
fn crud_and_cascade_deletes() {
    let tmp = TempDir::new().unwrap();
    let ks = Arc::new(MemoryKeyStore::new());
    let mut v = open_mem(tmp.path(), &ks);

    // Groups: nested, sorted, updates, FK SET NULL on delete.
    let mut root = Group::new("Root");
    root.sort = 10;
    let mut child = Group::new("Child");
    child.parent_id = Some(root.id.clone());
    child.sort = 1;
    v.upsert_group(&root).unwrap();
    v.upsert_group(&child).unwrap();
    let groups = v.list_groups().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].id, child.id); // sort 1 before 10
    assert_eq!(groups[0].parent_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(v.get_group(&child.id).unwrap().unwrap().name, "Child");
    assert!(v.get_group("missing").unwrap().is_none());

    // Hosts: all auth/route variants roundtrip.
    let mut h_b = sample_host("beta");
    h_b.name = "Beta".to_string();
    h_b.group_id = Some(root.id.clone());
    let mut h_a = sample_host("alpha");
    h_a.name = "Alpha".to_string();
    v.upsert_host(&h_b).unwrap();
    v.upsert_host(&h_a).unwrap();
    let hosts = v.list_hosts().unwrap();
    assert_eq!(hosts.len(), 2);
    assert_eq!(hosts[0].id, h_a.id);
    assert_eq!(hosts[1].id, h_b.id);

    h_a.auth = HostAuth::Credential {
        credential_id: "cred-1".to_string(),
    };
    h_a.route = HostRoute::Direct;
    v.upsert_host(&h_a).unwrap();
    assert_eq!(
        v.get_host(&h_a.id).unwrap().unwrap().auth,
        HostAuth::Credential {
            credential_id: "cred-1".to_string()
        }
    );

    h_a.auth = HostAuth::None;
    h_a.route = HostRoute::Proxy {
        kind: ProxyKind::HttpConnect,
        host: "proxy.example.test".to_string(),
        port: 8080,
        username: Some("proxyuser".to_string()),
        password: true,
    };
    v.upsert_host(&h_a).unwrap();
    assert_eq!(
        v.get_host(&h_a.id).unwrap().unwrap().route,
        HostRoute::Proxy {
            kind: ProxyKind::HttpConnect,
            host: "proxy.example.test".to_string(),
            port: 8080,
            username: Some("proxyuser".to_string()),
            password: true,
        }
    );

    h_a.route = HostRoute::ProxyCommand("nc %host %port".to_string());
    v.upsert_host(&h_a).unwrap();
    assert_eq!(
        v.get_host(&h_a.id).unwrap().unwrap().route,
        HostRoute::ProxyCommand("nc %host %port".to_string())
    );

    // Unknown group id violates FK.
    let mut bad_host = sample_host("bad-group");
    bad_host.group_id = Some("no-such-group".to_string());
    assert!(matches!(
        v.upsert_host(&bad_host),
        Err(VaultError::Database(_))
    ));

    // Credentials: all kinds, update, list ordering, delete missing.
    let mut cred_pw = Credential::new("z-password", CredentialKind::Password);
    cred_pw.username = Some("alice".to_string());
    let mut cred_key = Credential::new("a-key", CredentialKind::Key);
    cred_key.key_algorithm = Some("ssh-rsa".to_string());
    cred_key.public_key = Some("ssh-rsa AAAA".to_string());
    let cred_agent = Credential::new("m-agent", CredentialKind::Agent);
    v.upsert_credential(&cred_pw).unwrap();
    v.upsert_credential(&cred_key).unwrap();
    v.upsert_credential(&cred_agent).unwrap();
    let creds = v.list_credentials().unwrap();
    assert_eq!(creds.len(), 3);
    assert_eq!(creds[0].name, "a-key");
    assert_eq!(creds[0].kind, CredentialKind::Key);
    assert_eq!(creds[1].name, "m-agent");
    assert_eq!(creds[1].kind, CredentialKind::Agent);
    assert_eq!(creds[2].name, "z-password");
    assert_eq!(creds[2].kind, CredentialKind::Password);
    cred_pw.name = "z-password-updated".to_string();
    v.upsert_credential(&cred_pw).unwrap();
    assert_eq!(
        v.get_credential(&cred_pw.id).unwrap().unwrap().name,
        "z-password-updated"
    );
    v.delete_credential("never-existed").unwrap();

    // Known hosts: upsert replaces on (host, port).
    v.upsert_known_host(&KnownHostRecord {
        host: "example.test".to_string(),
        port: 22,
        key_type: "ssh-ed25519".to_string(),
        public_key: "KEY-1".to_string(),
        fingerprint: "SHA256:1".to_string(),
        added_at: 100,
    })
    .unwrap();
    v.upsert_known_host(&KnownHostRecord {
        host: "example.test".to_string(),
        port: 22,
        key_type: "ssh-rsa".to_string(),
        public_key: "KEY-2".to_string(),
        fingerprint: "SHA256:2".to_string(),
        added_at: 200,
    })
    .unwrap();
    v.upsert_known_host(&KnownHostRecord {
        host: "example.test".to_string(),
        port: 2222,
        key_type: "ssh-ed25519".to_string(),
        public_key: "KEY-3".to_string(),
        fingerprint: "SHA256:3".to_string(),
        added_at: 300,
    })
    .unwrap();
    let khs = v.list_known_hosts().unwrap();
    assert_eq!(khs.len(), 2);
    let kh22 = v.get_known_host("example.test", 22).unwrap().unwrap();
    assert_eq!(kh22.key_type, "ssh-rsa");
    assert_eq!(kh22.public_key, "KEY-2");
    assert_eq!(kh22.added_at, 200);
    assert_eq!(
        v.get_known_host("example.test", 2222)
            .unwrap()
            .unwrap()
            .public_key,
        "KEY-3"
    );
    v.delete_known_host("example.test", 22).unwrap();
    v.delete_known_host("example.test", 22).unwrap();
    assert!(v.get_known_host("example.test", 22).unwrap().is_none());
    assert_eq!(v.list_known_hosts().unwrap().len(), 1);

    // Forwards: create, update, list per host, delete, cascade on host delete.
    let mut f1 = ForwardRule {
        id: "f1".to_string(),
        host_id: h_b.id.clone(),
        kind: ForwardKind::Local,
        bind_host: "127.0.0.1".to_string(),
        bind_port: 8080,
        target_host: Some("target".to_string()),
        target_port: Some(80),
        auto_start: false,
    };
    let f2 = ForwardRule {
        id: "f2".to_string(),
        host_id: h_b.id.clone(),
        kind: ForwardKind::Dynamic,
        bind_host: "127.0.0.1".to_string(),
        bind_port: 1080,
        target_host: None,
        target_port: None,
        auto_start: true,
    };
    let f3 = ForwardRule {
        id: "f3".to_string(),
        host_id: h_a.id.clone(),
        kind: ForwardKind::Remote,
        bind_host: "0.0.0.0".to_string(),
        bind_port: 9000,
        target_host: Some("localhost".to_string()),
        target_port: Some(3000),
        auto_start: true,
    };
    v.upsert_forward(&f1).unwrap();
    v.upsert_forward(&f2).unwrap();
    v.upsert_forward(&f3).unwrap();
    f1.auto_start = true;
    f1.bind_port = 8081;
    v.upsert_forward(&f1).unwrap();
    assert_eq!(v.list_forwards().unwrap().len(), 3);
    let b_forwards = v.list_forwards_for_host(&h_b.id).unwrap();
    assert_eq!(b_forwards.len(), 2);
    assert_eq!(
        b_forwards.iter().find(|f| f.id == "f1").unwrap().bind_port,
        8081
    );
    assert!(b_forwards.iter().find(|f| f.id == "f1").unwrap().auto_start);
    assert_eq!(
        v.get_forward("f3").unwrap().unwrap().kind,
        ForwardKind::Remote
    );
    v.delete_forward("f3").unwrap();
    assert!(v.get_forward("f3").unwrap().is_none());

    // Cascade: host delete removes owned secrets + forwards in one transaction.
    v.set_secret("host", &h_b.id, "password", "host-b-password")
        .unwrap();
    v.set_secret("forward", "f1", "password", "fwd-secret")
        .unwrap();
    v.set_secret("credential", &cred_key.id, "password", "cred-secret")
        .unwrap();
    v.store_private_key(&cred_key.id, "KEYDATA", Some("pp"))
        .unwrap();
    v.delete_host(&h_b.id).unwrap();
    assert!(v.get_host(&h_b.id).unwrap().is_none());
    assert!(v.list_forwards_for_host(&h_b.id).unwrap().is_empty());
    assert!(!v.has_secret("host", &h_b.id, "password").unwrap());
    assert!(!v.has_secret("forward", "f1", "password").unwrap());
    let remaining_secret_count: i64 = v
        .raw_connection()
        .query_row("SELECT COUNT(*) FROM secrets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining_secret_count, 3); // cred password, private_key, passphrase
    v.delete_host("never-existed").unwrap();

    // Group delete clears host group_id and child parent_id.
    v.delete_group(&root.id).unwrap();
    assert!(v.get_group(&root.id).unwrap().is_none());
    assert!(v.get_group(&child.id).unwrap().unwrap().parent_id.is_none());
    assert!(v.get_host(&h_a.id).unwrap().unwrap().group_id.is_none());

    // Credential delete removes its secrets.
    v.delete_credential(&cred_key.id).unwrap();
    assert!(v.get_credential(&cred_key.id).unwrap().is_none());
    assert!(
        !v.has_secret("credential", &cred_key.id, "password")
            .unwrap()
    );
    assert!(
        !v.has_secret("credential", &cred_key.id, "private_key")
            .unwrap()
    );
    assert!(
        !v.has_secret("credential", &cred_key.id, "passphrase")
            .unwrap()
    );
    // Credentials not targeted remain intact.
    assert!(v.get_credential(&cred_agent.id).unwrap().is_some());
}

#[test]
fn settings_json_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let ks = Arc::new(MemoryKeyStore::new());
    let mut v = open_mem(tmp.path(), &ks);

    assert!(v.get_setting("theme").unwrap().is_none());
    assert!(v.get_setting_json("theme").unwrap().is_none());

    v.set_setting("raw", "not-json").unwrap();
    assert_eq!(v.get_setting("raw").unwrap().as_deref(), Some("not-json"));
    assert!(matches!(
        v.get_setting_json("raw"),
        Err(VaultError::Serialization(_))
    ));
    v.delete_setting("raw").unwrap();
    assert!(v.get_setting("raw").unwrap().is_none());
    v.delete_setting("raw").unwrap();

    v.set_setting("theme", r#"{"mode":"light"}"#).unwrap();
    assert_eq!(
        v.get_setting_json("theme").unwrap().unwrap(),
        json!({"mode": "light"})
    );
    v.set_setting_json("sftp", &json!({"parallel": 3, "resume": true}))
        .unwrap();
    assert_eq!(
        v.get_setting("sftp").unwrap().as_deref(),
        Some(r#"{"parallel":3,"resume":true}"#)
    );
    assert_eq!(
        v.get_setting_json("sftp").unwrap().unwrap(),
        json!({"parallel": 3, "resume": true})
    );
    // Overwrite.
    v.set_setting_json("theme", &json!({"mode": "dark"}))
        .unwrap();
    let all = v.list_settings().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all["theme"], json!({"mode": "dark"}));
    assert_eq!(all["sftp"], json!({"parallel": 3, "resume": true}));

    v.delete_setting("theme").unwrap();
    assert_eq!(v.list_settings().unwrap().len(), 1);
}

#[test]
fn plaintext_secrets_absent_from_database_files() {
    let tmp = TempDir::new().unwrap();
    let ks = Arc::new(MemoryKeyStore::new());
    let host_secret = "HostPassword-UNIQUE-7c1a9b";
    let totp_secret = "TOTPSECRET-UNIQUE-4f2e";
    let key_material = "KEYMATERIAL-UNIQUE-0d9c8b";
    let key_text = format!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n{key_material}\n-----END OPENSSH PRIVATE KEY-----"
    );
    let passphrase = "Passphrase-UNIQUE-55aa";

    {
        let mut v = open_mem(tmp.path(), &ks);
        let mut host = sample_host("secret-host");
        host.address = "vault.example.test".to_string();
        v.upsert_host(&host).unwrap();
        v.set_secret("host", &host.id, "password", host_secret)
            .unwrap();
        v.set_secret("host", &host.id, "totp_secret", totp_secret)
            .unwrap();
        let mut cred = Credential::new("secret-cred", CredentialKind::Key);
        cred.public_key = Some("ssh-ed25519 AAAA public-is-fine".to_string());
        v.upsert_credential(&cred).unwrap();
        v.store_private_key(&cred.id, &key_text, Some(passphrase))
            .unwrap();
        v.checkpoint().unwrap();
    }

    let db_path = tmp.path().join("vault.db");
    assert!(db_path.exists());
    let mut saw_db = false;
    for entry in std::fs::read_dir(tmp.path()).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path == db_path {
            saw_db = true;
        }
        let bytes = std::fs::read(&path).unwrap();
        for needle in [host_secret, totp_secret, key_material, passphrase] {
            assert!(
                !contains_subslice(&bytes, needle.as_bytes()),
                "plaintext secret {needle:?} leaked into {}",
                path.display()
            );
        }
        if path == db_path {
            assert!(contains_subslice(&bytes, b"vault.example.test"));
        }
    }
    assert!(saw_db);
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn errors_and_debug_do_not_leak_secrets() {
    let err = VaultError::InvalidPassword;
    assert_eq!(err.to_string(), "invalid master password");
    assert!(!err.to_string().contains("pw"));

    let tmp = TempDir::new().unwrap();
    let ks = Arc::new(MemoryKeyStore::new());
    let mut v = open_mem(tmp.path(), &ks);
    v.set_secret("host", "h1", "password", "super-secret-value")
        .unwrap();
    let debug = format!("{v:?}");
    assert!(debug.contains("Vault"));
    assert!(!debug.contains("super-secret-value"));
    assert!(!debug.contains("vault-key"));
    v.lock();
    let debug_locked = format!("{v:?}");
    assert!(debug_locked.contains("locked: true"));
    // SystemKeyStore is exported and implements KeyStore (no runtime keychain
    // access in tests).
    fn accepts_key_store<T: KeyStore>(_: T) {}
    accepts_key_store(SystemKeyStore::new());
    accepts_key_store(MemoryKeyStore::new());
    accepts_key_store(UnavailableKeyStore);
}

#[test]
fn in_memory_vault_lock_and_unlock() {
    let mut v = Vault::open_in_memory_for_tests().unwrap();
    assert!(!v.is_locked());
    assert!(v.has_keychain_wrap());
    v.set_secret("credential", "c1", "password", "mem-secret")
        .unwrap();
    v.lock();
    assert_locked(v.get_secret("credential", "c1", "password"));
    v.unlock_with_keychain().unwrap();
    assert_eq!(
        v.get_secret("credential", "c1", "password")
            .unwrap()
            .unwrap()
            .as_str(),
        "mem-secret"
    );
}

#[test]
fn host_options_defaults_and_serde_alias() {
    let options = HostOptions::default();
    assert_eq!(options.charset, "utf-8");
    assert_eq!(options.backspace, "delete");
    assert!(!options.totp_enabled);
    assert!(options.login_commands.is_empty());
    assert_eq!(options.compression, None);
    assert_eq!(options.nodelay, None);

    let json = serde_json::to_value(HostOptions {
        totp_enabled: true,
        ..HostOptions::default()
    })
    .unwrap();
    assert_eq!(json["totp_enabled"], true);

    // Legacy field name `totp` deserializes as an alias.
    let mut value = json.clone();
    value.as_object_mut().unwrap().remove("totp_enabled");
    value["totp"] = json!(true);
    let parsed: HostOptions = serde_json::from_value(value).unwrap();
    assert!(parsed.totp_enabled);
}

#[test]
fn open_rejects_newer_schema_version() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("vault.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "user_version", 999).unwrap();
    }
    let ks = Arc::new(MemoryKeyStore::new());
    let err = Vault::open_with_key_store(tmp.path(), ks).unwrap_err();
    assert!(matches!(
        err,
        VaultError::UnsupportedSchemaVersion {
            found: 999,
            supported: 1
        }
    ));
}
