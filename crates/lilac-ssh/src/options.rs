//! Connection options and SSH algorithm policy.

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;

use russh::keys::Algorithm;
use russh::{cipher, kex, mac};

/// Optional custom algorithm preference lists. Entries replace russh's default
/// list for that category (except legacy algorithms, which are appended when
/// [`ConnectOptions::legacy_algorithms`] is enabled). Empty lists are ignored.
#[derive(Clone, Debug, Default)]
pub struct AlgorithmPreferences {
    /// Key exchange algorithms, most preferred first.
    pub kex: Option<Vec<kex::Name>>,
    /// Host key algorithms, most preferred first.
    pub host_keys: Option<Vec<Algorithm>>,
    /// Symmetric ciphers, most preferred first.
    pub ciphers: Option<Vec<cipher::Name>>,
    /// MAC algorithms, most preferred first.
    pub macs: Option<Vec<mac::Name>>,
}

/// Options controlling connection setup and SSH behavior.
#[derive(Clone, Debug)]
pub struct ConnectOptions {
    /// Send a keepalive if nothing is received for this interval. `None`
    /// disables keepalives. Default: 30 seconds.
    pub keepalive_interval: Option<Duration>,
    /// Number of unanswered keepalives before closing the connection. Default: 3.
    pub keepalive_max: usize,
    /// Timeout for TCP connects and proxy handshakes. Default: 30 seconds.
    pub connect_timeout: Duration,
    /// Enable `TCP_NODELAY` on direct/proxy TCP sockets. Default: true.
    pub nodelay: bool,
    /// Opt in to legacy algorithms (CBC ciphers, SHA-1 KEX/MACs). They are
    /// appended after modern defaults and never enabled by default.
    pub legacy_algorithms: bool,
    /// Optional custom algorithm preferences.
    pub algorithms: Option<AlgorithmPreferences>,
    /// Path to Lilac's own OpenSSH-format `known_hosts` file. Defaults to
    /// `<LILAC_DATA_DIR or OS data dir>/lilac/known_hosts` (never `~/.ssh`).
    pub known_hosts_path: PathBuf,
    /// Value sent in the PTY request for new shell sessions.
    pub terminal_type: String,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 3,
            connect_timeout: Duration::from_secs(30),
            nodelay: true,
            legacy_algorithms: false,
            algorithms: None,
            known_hosts_path: default_known_hosts_path(),
            terminal_type: "xterm-256color".to_string(),
        }
    }
}

impl ConnectOptions {
    /// Build the russh client config for these options.
    pub fn client_config(&self) -> russh::client::Config {
        russh::client::Config {
            preferred: self.build_preferred(),
            keepalive_interval: self.keepalive_interval,
            keepalive_max: self.keepalive_max.max(1),
            inactivity_timeout: None,
            nodelay: self.nodelay,
            ..Default::default()
        }
    }

    /// Build the algorithm preference list: russh modern defaults first,
    /// optional overrides, then legacy algorithms only when opted in.
    pub fn build_preferred(&self) -> russh::Preferred {
        let mut preferred = russh::Preferred::default();
        if let Some(custom) = &self.algorithms {
            if let Some(list) = &custom.kex
                && !list.is_empty()
            {
                preferred.kex = Cow::Owned(list.clone());
            }
            if let Some(list) = &custom.host_keys
                && !list.is_empty()
            {
                preferred.key = Cow::Owned(list.clone());
            }
            if let Some(list) = &custom.ciphers
                && !list.is_empty()
            {
                preferred.cipher = Cow::Owned(list.clone());
            }
            if let Some(list) = &custom.macs
                && !list.is_empty()
            {
                preferred.mac = Cow::Owned(list.clone());
            }
        }
        if self.legacy_algorithms {
            append_unique(
                &mut preferred.kex,
                &[kex::DH_GEX_SHA1, kex::DH_G1_SHA1, kex::DH_G14_SHA1],
            );
            append_unique(
                &mut preferred.cipher,
                &[
                    cipher::AES_128_CBC,
                    cipher::AES_192_CBC,
                    cipher::AES_256_CBC,
                ],
            );
            append_unique(&mut preferred.mac, &[mac::HMAC_SHA1, mac::HMAC_SHA1_ETM]);
        }
        preferred
    }
}

fn append_unique<T: Clone + PartialEq>(cow: &mut Cow<'static, [T]>, extra: &[T]) {
    if let Cow::Borrowed(borrowed) = cow {
        *cow = Cow::Owned(borrowed.to_vec());
    }
    if let Cow::Owned(owned) = cow {
        for item in extra {
            if !owned.contains(item) {
                owned.push(item.clone());
            }
        }
    }
}

/// Default Lilac-owned `known_hosts` path. Never points into `~/.ssh`.
pub fn default_known_hosts_path() -> PathBuf {
    if let Some(data_dir) = std::env::var_os("LILAC_DATA_DIR")
        && !data_dir.is_empty()
    {
        return PathBuf::from(data_dir).join("known_hosts");
    }
    let base = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("lilac").join("known_hosts")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_modern_and_do_not_enable_legacy() {
        let opts = ConnectOptions::default();
        assert!(!opts.legacy_algorithms);
        assert!(opts.nodelay);
        assert_eq!(
            opts.client_config().keepalive_interval,
            Some(Duration::from_secs(30))
        );
        let preferred = opts.build_preferred();
        // Modern defaults stay first (PQ hybrid if compiled in, then curve25519).
        let kex_names: Vec<&str> = preferred.kex.iter().map(|k| k.as_ref()).collect();
        assert!(kex_names.contains(&"curve25519-sha256"));
        assert!(!kex_names.contains(&"diffie-hellman-group14-sha1"));
        assert!(!kex_names.contains(&"diffie-hellman-group-exchange-sha1"));
        let ciphers: Vec<&str> = preferred.cipher.iter().map(|c| c.as_ref()).collect();
        assert!(!ciphers.contains(&"aes128-cbc"));
        let macs: Vec<&str> = preferred.mac.iter().map(|m| m.as_ref()).collect();
        assert!(!macs.contains(&"hmac-sha1"));
        assert_eq!(kex_names[0], "mlkem768x25519-sha256");
    }

    #[test]
    fn legacy_algorithms_are_appended_not_prepended() {
        let opts = ConnectOptions {
            legacy_algorithms: true,
            ..Default::default()
        };
        let preferred = opts.build_preferred();
        let kex_names: Vec<&str> = preferred.kex.iter().map(|k| k.as_ref()).collect();
        let curve_idx = kex_names
            .iter()
            .position(|k| *k == "curve25519-sha256")
            .unwrap();
        let legacy_idx = kex_names
            .iter()
            .position(|k| *k == "diffie-hellman-group14-sha1")
            .unwrap();
        assert!(legacy_idx > curve_idx);
        assert!(kex_names.contains(&"diffie-hellman-group-exchange-sha1"));
        assert!(kex_names.contains(&"diffie-hellman-group1-sha1"));
        assert_eq!(kex_names[0], "mlkem768x25519-sha256");

        let ciphers: Vec<&str> = preferred.cipher.iter().map(|c| c.as_ref()).collect();
        assert_eq!(ciphers[0], "chacha20-poly1305@openssh.com");
        assert!(ciphers.contains(&"aes128-cbc"));
        assert!(ciphers.contains(&"aes192-cbc"));
        assert!(ciphers.contains(&"aes256-cbc"));

        let macs: Vec<&str> = preferred.mac.iter().map(|m| m.as_ref()).collect();
        assert!(macs.contains(&"hmac-sha1"));
        assert!(macs.contains(&"hmac-sha1-etm@openssh.com"));
        assert_eq!(macs[0], "hmac-sha2-512-etm@openssh.com");
    }

    #[test]
    fn custom_algorithms_override_category() {
        let opts = ConnectOptions {
            algorithms: Some(AlgorithmPreferences {
                kex: Some(vec![kex::CURVE25519]),
                ciphers: Some(vec![cipher::AES_256_CTR]),
                ..Default::default()
            }),
            legacy_algorithms: true,
            ..Default::default()
        };
        let preferred = opts.build_preferred();
        let kex_names: Vec<&str> = preferred.kex.iter().map(|k| k.as_ref()).collect();
        assert_eq!(kex_names[0], "curve25519-sha256");
        assert!(!kex_names.contains(&"mlkem768x25519-sha256"));
        assert!(kex_names.contains(&"diffie-hellman-group14-sha1"));
        let ciphers: Vec<&str> = preferred.cipher.iter().map(|c| c.as_ref()).collect();
        assert_eq!(
            ciphers,
            vec!["aes256-ctr", "aes128-cbc", "aes192-cbc", "aes256-cbc"]
        );
    }

    #[test]
    fn default_known_hosts_path_is_lilac_owned() {
        let path = default_known_hosts_path();
        assert_eq!(
            path.file_name().and_then(|s| s.to_str()),
            Some("known_hosts")
        );
        assert!(!path.components().any(|c| c.as_os_str() == ".ssh"));
    }
}
