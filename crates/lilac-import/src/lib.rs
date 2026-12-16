//! # lilac-import
//!
//! Importers for migrating to Lilac from PuTTY, WinSCP, and OpenSSH:
//!
//! - PuTTY: Windows registry `.reg` exports, `~/.putty/sessions` files, and
//!   (on Windows) the live registry.
//! - WinSCP: `WinSCP.ini` sessions and (on Windows) the live registry.
//! - OpenSSH: `~/.ssh/config` hosts and `known_hosts` entries.
//! - Private keys: OpenSSH/PEM and PuTTY PPK (v2/v3), normalized to OpenSSH
//!   format.
//!
//! Output types are independent of `lilac-vault`; the application can map them
//! into vault models. Passwords are never read, decrypted, or returned.

mod error;
mod keys;
mod known_hosts;
mod openssh;
mod putty;
mod types;
mod util;
mod winscp;

#[cfg(windows)]
mod windows;

pub use error::{ImportError, Result};
pub use keys::import_private_key;
pub use known_hosts::{parse_known_hosts, parse_known_hosts_with_warnings};
pub use openssh::parse_openssh_config;
pub use putty::{
    import_putty_from_dir, parse_putty_reg, parse_putty_reg_bytes, parse_putty_reg_file,
    parse_putty_session_file,
};
pub use types::{
    ImportSource, ImportedHost, ImportedKey, ImportedKnownHost, ImportedProtocol, ImportedProxy,
    KnownHostsParseResult, ProxyKind,
};
pub use winscp::parse_winscp_ini;

#[cfg(windows)]
pub use windows::{
    read_putty_sessions_from_registry, read_winscp_ini_from_appdata,
    read_winscp_sessions_from_registry,
};
