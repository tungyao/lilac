# lilac-vault notes (agent: vault-core)

## Public API surface

- `Vault::open(data_dir)`, `Vault::open_with_key_store(data_dir, Arc<dyn KeyStore>)`,
  `Vault::open_in_memory_for_tests()`.
- Lock/protection: `is_locked`, `unlock_with_password`, `unlock_with_keychain`,
  `enable_master_password`, `change_master_password`, `disable_master_password`,
  `lock`, `has_master_password`, `has_keychain_wrap`, `keychain_available`,
  `needs_protection`, `vault_id`, `keychain_account`, `checkpoint`.
- CRUD: `list/get/upsert/delete` for hosts, groups, credentials, forwards,
  known_hosts (`get_known_host(host, port)`, `delete_known_host(host, port)`),
  plus `list_forwards_for_host`.
- Settings: raw `get_setting`/`set_setting`/`delete_setting` plus
  `get_setting_json`/`set_setting_json`/`list_settings`.
- Secrets: `set_secret`, `get_secret` (`Option<Zeroizing<String>>`),
  `delete_secret`, `has_secret`, `store_private_key` (alias
  `import_credential_key`), plus `get_credential_key`,
  `get_credential_passphrase`, `get_host_password`, `set_host_password`.

## Behavior decisions

- **Locked state:** metadata tables remain readable and CRUD-writable while
  locked (so the UI can render the host tree/unlock screen). All secret
  operations return `VaultError::Locked`.
- **First-run bootstrap:** opening a DB with no wraps generates a random DEK in
  memory (vault starts unlocked). If the key store is available, a keychain wrap
  is created immediately (`service = "lilac"`, account `vault-key:<vault_id>`).
  Otherwise the caller should call `enable_master_password` before storing
  secrets; `needs_protection()` reports this state. If a database contains
  encrypted secrets but no wraps, `open` returns
  `VaultError::UnprotectedVaultData`.
- **Auto-unlock:** if a keychain wrap exists and the key store is available,
  `open` tries keychain unlock; failures leave the vault locked (no error from
  `open`).
- **Disable master password:** requires a working/newly creatable keychain wrap
  or returns `VaultError::DisableWithoutKeychain`; this avoids stranding a DEK
  with no wrap. With `MemoryKeyStore` (or Windows keychain) disable succeeds.
- **`HostOptions`:** field is `totp_enabled` (serde alias `totp`).
- **`HostRoute::Proxy`:** boolean field is `password` (serde alias
  `has_password`); proxy password secret field convention is
  `owner_kind = "host"`, `owner_id = host.id`, `field = "proxy_password"`.
- **Secrets conventions:** host password = `("host", host_id, "password")`;
  credential password = `("credential", cred_id, "password")`; credential key =
  `("credential", cred_id, "private_key")`; passphrase =
  `("credential", cred_id, "passphrase")`. `store_private_key` also updates
  `credentials.has_passphrase` when the credential row exists.
- **Crypto:** DEK 32B; password wrap Argon2id m=64 MiB t=3 p=1 out=32, 16B
  salt, XChaCha20-Poly1305 24B nonce, wrapped blob `nonce || ciphertext || tag`;
  keychain KEK 32B stored base64 in keyring password; secret AAD exactly
  `lilac-v1|{owner_kind}|{owner_id}|{field}`; wrap AADs bind purpose, vault id,
  envelope version.
- **`vault.db`** uses WAL, `foreign_keys=ON`, `user_version=1` migrations, STRICT
  tables; on Unix file permissions are set to 0600.
