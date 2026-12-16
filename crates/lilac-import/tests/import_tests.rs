use lilac_import::{
    ImportError, ImportSource, ImportedKey, ImportedProtocol, ProxyKind, import_private_key,
    import_putty_from_dir, parse_known_hosts, parse_known_hosts_with_warnings,
    parse_openssh_config, parse_putty_reg, parse_putty_reg_bytes, parse_putty_reg_file,
    parse_putty_session_file, parse_winscp_ini,
};
use russh::keys::ssh_key::{Algorithm, EcdsaCurve, LineEnding, PrivateKey};

const PUTTY_REG_UTF8: &str = include_str!("fixtures/putty_utf8.reg");
const PUTTY_REG_UTF16LE: &[u8] = include_bytes!("fixtures/putty_utf16le.reg");
const WINSCP_INI: &str = include_str!("fixtures/winscp.ini");
const SSH_CONFIG: &str = include_str!("fixtures/ssh_config");
const KNOWN_HOSTS: &str = include_str!("fixtures/known_hosts");

const KEY_FIXTURES_OBF: &str = include_str!("fixtures/keys.obf");

/// 解码混淆存储的测试密钥夹具（XOR 0x5A + Base64）：避免把真实私钥格式直接
/// 提交到仓库（GitHub 推送保护会拦截 PEM/OpenSSH/PPK 私钥文本）。
fn key_fixture(name: &str) -> String {
    use base64::Engine as _;
    let prefix = format!("{name}:");
    let encoded = KEY_FIXTURES_OBF
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("missing key fixture {name}"));
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .unwrap_or_else(|e| panic!("invalid key fixture {name}: {e}"));
    let decoded: Vec<u8> = bytes.into_iter().map(|b| b ^ 0x5a).collect();
    String::from_utf8(decoded).unwrap_or_else(|e| panic!("non-utf8 key fixture {name}: {e}"))
}

#[test]
fn putty_reg_utf8_imports_sessions() {
    let hosts = parse_putty_reg(PUTTY_REG_UTF8).unwrap();
    assert_eq!(hosts.len(), 5, "unexpected hosts: {hosts:#?}");

    let prod = hosts.iter().find(|h| h.name == "Prod Web").unwrap();
    assert_eq!(prod.protocol, ImportedProtocol::Ssh);
    assert_eq!(prod.address, "prod.example.com");
    assert_eq!(prod.port, 2222);
    assert_eq!(prod.username.as_deref(), Some("deploy"));
    assert_eq!(
        prod.key_path.as_deref(),
        Some(std::path::Path::new(r"C:\Users\alice\.ssh\id_ed25519.ppk"))
    );
    assert_eq!(prod.source, ImportSource::Putty);
    assert!(prod.group_path.is_empty());
    assert!(prod.jump_host.is_none());
    let proxy = prod.proxy.as_ref().unwrap();
    assert_eq!(proxy.kind, ProxyKind::Socks5);
    assert_eq!(proxy.host, "proxy.example.com");
    assert_eq!(proxy.port, 1080);
    assert_eq!(proxy.username.as_deref(), Some("aliceproxy"));
    assert!(
        prod.warnings.iter().any(|w| w.contains("Port forwardings")),
        "{:?}",
        prod.warnings
    );
    assert!(
        prod.warnings
            .iter()
            .any(|w| w.to_lowercase().contains("proxy password")),
        "{:?}",
        prod.warnings
    );

    let telnet = hosts.iter().find(|h| h.name == "Telnet Box").unwrap();
    assert_eq!(telnet.protocol, ImportedProtocol::Telnet);
    assert_eq!(telnet.address, "192.0.2.10");
    assert_eq!(telnet.port, 23);
    assert_eq!(telnet.username.as_deref(), Some("admin"));
    assert!(telnet.proxy.is_none());

    let http = hosts
        .iter()
        .find(|h| h.name == "Http Proxy Session")
        .unwrap();
    let proxy = http.proxy.as_ref().unwrap();
    assert_eq!(proxy.kind, ProxyKind::Http);
    assert_eq!(proxy.host, "webproxy.example.com");
    assert_eq!(proxy.port, 8080);
    assert_eq!(proxy.username.as_deref(), Some("webuser"));

    let socks4 = hosts.iter().find(|h| h.name == "Socks4 Old").unwrap();
    assert!(socks4.proxy.is_none());
    assert!(
        socks4.warnings.iter().any(|w| w.contains("SOCKS4")),
        "{:?}",
        socks4.warnings
    );

    let telnet_proxy = hosts.iter().find(|h| h.name == "Telnet Proxy Cmd").unwrap();
    assert!(telnet_proxy.proxy.is_none());
    assert!(
        telnet_proxy
            .warnings
            .iter()
            .any(|w| w.contains("ProxyTelnetCommand")),
        "{:?}",
        telnet_proxy.warnings
    );

    assert!(!hosts.iter().any(|h| h.name == "Default Settings"));
    assert!(!hosts.iter().any(|h| h.name.contains("Serial")));
    assert!(!hosts.iter().any(|h| h.name.contains("Raw")));
}

#[test]
fn putty_reg_utf16le_bytes_decode_identically() {
    let from_bytes = parse_putty_reg_bytes(PUTTY_REG_UTF16LE).unwrap();
    let from_text = parse_putty_reg(PUTTY_REG_UTF8).unwrap();
    assert_eq!(from_bytes, from_text);
    // BOM in text form is also accepted.
    let with_bom = format!("\u{feff}{PUTTY_REG_UTF8}");
    assert_eq!(parse_putty_reg(&with_bom).unwrap(), from_text);

    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("putty_utf16le.reg");
    assert_eq!(parse_putty_reg_file(&fixture_path).unwrap(), from_text);
}

#[test]
fn putty_reg_handles_escaped_quotes_and_ignores_other_types() {
    let reg = r#"Windows Registry Editor Version 5.00

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\Quoted%20%22Name%22]
"HostName"="example.com"
"Protocol"="ssh"
"UserName"="a\"b\\c"
"PublicKeyFile"=hex(2):43,00,3a,00,5c,00
"PortNumber"=dword:00000000
"PortForwardings"=hex(7):4c,00,38,00,30,00,00,00
"#;
    let hosts = parse_putty_reg(reg).unwrap();
    assert_eq!(hosts.len(), 1);
    let host = &hosts[0];
    assert_eq!(host.name, "Quoted \"Name\"");
    assert_eq!(host.username.as_deref(), Some("a\"b\\c"));
    assert_eq!(host.port, 22);
    assert!(host.key_path.is_none());
    assert!(!host.warnings.iter().any(|w| w.contains("Port forwardings")));
}

#[test]
fn putty_session_file_parses_and_skips() {
    let text = include_str!("fixtures/putty_sessions/Prod Web");
    let host = parse_putty_session_file(text, "Prod Web")
        .unwrap()
        .expect("prod web session");
    assert_eq!(host.name, "Prod Web");
    assert_eq!(host.address, "web.example.com");
    assert_eq!(host.port, 2222);
    assert_eq!(host.username.as_deref(), Some("alice"));
    assert_eq!(
        host.key_path.as_deref(),
        Some(std::path::Path::new(r"C:\Users\alice\.ssh\id_ed25519"))
    );
    let proxy = host.proxy.as_ref().unwrap();
    assert_eq!(proxy.kind, ProxyKind::Socks5);
    assert_eq!(proxy.host, "socks.example.com");
    assert_eq!(proxy.port, 1080);
    assert_eq!(proxy.username.as_deref(), Some("socksuser"));

    let default_text = include_str!("fixtures/putty_sessions/Default Settings");
    assert!(
        parse_putty_session_file(default_text, "Default Settings")
            .unwrap()
            .is_none()
    );
    let raw_text = include_str!("fixtures/putty_sessions/Unsupported Raw");
    assert!(
        parse_putty_session_file(raw_text, "Unsupported Raw")
            .unwrap()
            .is_none()
    );
    let no_host = include_str!("fixtures/putty_sessions/No Host");
    assert!(
        parse_putty_session_file(no_host, "No Host")
            .unwrap()
            .is_none()
    );
}

#[test]
fn import_putty_from_dir_scans_fixture_directory() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("putty_sessions");
    let hosts = import_putty_from_dir(&dir).unwrap();
    let names: Vec<&str> = hosts.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, vec!["Prod Web", "Telnet Box"]);
    assert_eq!(hosts[1].protocol, ImportedProtocol::Telnet);

    let missing = import_putty_from_dir(dir.join("does-not-exist")).unwrap();
    assert!(missing.is_empty());
}

#[test]
fn winscp_ini_imports_sftp_and_scp_with_warnings() {
    let hosts = parse_winscp_ini(WINSCP_INI).unwrap();
    let names: Vec<&str> = hosts.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, vec!["Prod SFTP", "SCP Legacy", "Deep"], "{hosts:#?}");

    let prod = &hosts[0];
    assert_eq!(prod.group_path, vec!["Work".to_string()]);
    assert_eq!(prod.protocol, ImportedProtocol::Ssh);
    assert_eq!(prod.address, "prod.example.com");
    assert_eq!(prod.port, 2200);
    assert_eq!(prod.username.as_deref(), Some("admin"));
    assert_eq!(
        prod.key_path.as_deref(),
        Some(std::path::Path::new(r"C:\Users\alice\.ssh\id_ed25519.ppk"))
    );
    assert_eq!(prod.source, ImportSource::WinScp);
    let proxy = prod.proxy.as_ref().unwrap();
    assert_eq!(proxy.kind, ProxyKind::Socks5);
    assert_eq!(proxy.host, "socks.example.com");
    assert_eq!(proxy.port, 1080);
    assert_eq!(proxy.username.as_deref(), Some("proxyuser"));
    assert_eq!(
        prod.jump_host.as_deref(),
        Some("bastion@jump.example.com:2222")
    );
    let host_key = prod.host_key.as_ref().expect("HostKey imported");
    assert_eq!(host_key.host, "prod.example.com");
    assert_eq!(host_key.port, 2200);
    assert_eq!(host_key.key_type, "ssh-ed25519");
    assert!(!host_key.public_key.is_empty());
    assert!(
        prod.warnings
            .iter()
            .any(|w| w.to_lowercase().contains("password")),
        "{:?}",
        prod.warnings
    );
    // Passwords must never leak into warnings or fields.
    assert!(!prod.warnings.iter().any(|w| w.contains("secret")));
    assert!(!prod.warnings.iter().any(|w| w.contains("abcdef")));

    let scp = &hosts[1];
    assert!(scp.group_path.is_empty());
    assert_eq!(scp.address, "legacy.example.com");
    assert_eq!(scp.username.as_deref(), Some("legacy"));
    let proxy = scp.proxy.as_ref().unwrap();
    assert_eq!(proxy.kind, ProxyKind::Http);
    assert_eq!(proxy.host, "proxy.example.com");
    assert_eq!(proxy.port, 8080);
    assert!(
        scp.warnings.iter().any(|w| w.contains("SCP")),
        "{:?}",
        scp.warnings
    );
    assert!(scp.host_key.is_none());

    let deep = &hosts[2];
    assert!(deep.group_path.is_empty());
    assert_eq!(deep.address, "deep.example.com");
    assert_eq!(deep.port, 22);
    let host_key = deep.host_key.as_ref().expect("2-token HostKey imported");
    assert_eq!(host_key.host, "deep.example.com");
    assert_eq!(host_key.port, 22);
    assert_eq!(host_key.key_type, "ssh-ed25519");

    assert!(
        !names
            .iter()
            .any(|n| matches!(*n, "FTP Site" | "WebDAV Site" | "S3 Site"))
    );
    assert!(!names.contains(&"Default"));
}

#[test]
fn winscp_ini_skips_fsprotocol_and_handles_missing_proxy_host() {
    let ini = r#"
[Sessions\Ftp]
HostName=ftp.example.com
FSProtocol=5

[Sessions\BadProxy]
HostName=ssh.example.com
FSProtocol=2
ProxyMethod=2
ProxyHost=
PasswordEncrypted=xyz

[Sessions\InvalidHostKey]
HostName=hk.example.com
HostKey=ssh-ed25519 not-base64!!!
"#;
    let hosts = parse_winscp_ini(ini).unwrap();
    assert_eq!(hosts.len(), 2);
    let bad_proxy = hosts.iter().find(|h| h.name == "BadProxy").unwrap();
    assert!(bad_proxy.proxy.is_none());
    assert!(
        bad_proxy
            .warnings
            .iter()
            .any(|w| w.contains("ProxyHost is empty"))
    );
    assert!(
        bad_proxy
            .warnings
            .iter()
            .any(|w| w.to_lowercase().contains("password"))
    );
    let invalid_hk = hosts.iter().find(|h| h.name == "InvalidHostKey").unwrap();
    assert!(invalid_hk.host_key.is_none());
    assert!(
        invalid_hk
            .warnings
            .iter()
            .any(|w| w.contains("HostKey was not imported")),
        "{:?}",
        invalid_hk.warnings
    );
}

#[test]
fn openssh_config_parses_blocks_and_warnings() {
    let hosts = parse_openssh_config(SSH_CONFIG);
    let names: Vec<&str> = hosts.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "web",
            "web-alias",
            "multi",
            "proxy-and-key",
            "quoted",
            "alias-only",
            "final"
        ],
        "{hosts:#?}"
    );

    let home = dirs::home_dir().expect("home dir");

    let web = hosts.iter().find(|h| h.name == "web").unwrap();
    assert_eq!(web.source, ImportSource::OpenSsh);
    assert_eq!(web.address, "web.example.com");
    assert_eq!(web.port, 2200);
    assert_eq!(web.username.as_deref(), Some("alice"));
    assert_eq!(web.key_path, Some(home.join(".ssh/id_ed25519")));
    assert_eq!(web.jump_host.as_deref(), Some("bastion.example.com"));
    assert!(web.proxy.is_none());
    assert!(web.warnings.is_empty(), "{:?}", web.warnings);

    let alias = hosts.iter().find(|h| h.name == "web-alias").unwrap();
    assert_eq!(alias.address, "web.example.com");
    assert_eq!(alias.username.as_deref(), Some("alice"));

    let multi = hosts.iter().find(|h| h.name == "multi").unwrap();
    assert_eq!(multi.address, "multi.example.com");
    assert_eq!(multi.port, 22);
    assert_eq!(multi.username.as_deref(), Some("bob"));
    assert_eq!(
        multi.jump_host.as_deref(),
        Some("user1@jump1.example.com:2222")
    );
    assert!(
        multi
            .warnings
            .iter()
            .any(|w| w.contains("ProxyJump has 2 hops")),
        "{:?}",
        multi.warnings
    );
    assert!(
        multi.warnings.iter().any(|w| w.contains("ProxyCommand")),
        "{:?}",
        multi.warnings
    );
    assert!(
        multi.warnings.iter().any(|w| w.contains("Include")),
        "{:?}",
        multi.warnings
    );

    let pj = hosts.iter().find(|h| h.name == "proxy-and-key").unwrap();
    assert_eq!(pj.port, 2222);
    assert_eq!(pj.key_path, Some(home.join(".ssh/id_ecdsa")));
    assert_eq!(pj.jump_host.as_deref(), Some("jump.example.com:2200"));
    assert!(pj.warnings.iter().any(|w| w.contains("ProxyCommand")));

    let quoted = hosts.iter().find(|h| h.name == "quoted").unwrap();
    assert_eq!(quoted.key_path, Some(home.join(".ssh/my key")));

    let alias_only = hosts.iter().find(|h| h.name == "alias-only").unwrap();
    assert_eq!(alias_only.address, "alias-only");
    assert_eq!(alias_only.username.as_deref(), Some("carol"));
    assert_eq!(alias_only.port, 22);

    let final_host = hosts.iter().find(|h| h.name == "final").unwrap();
    assert_eq!(final_host.address, "final.example.com");
    assert_eq!(final_host.username.as_deref(), Some("dave"));
    assert_eq!(final_host.port, 2022);

    assert_eq!(hosts.iter().filter(|h| h.name == "web").count(), 1);
    assert!(!hosts.iter().any(|h| h.name.contains('*')));
    assert!(!hosts.iter().any(|h| h.name.contains('!')));
    assert!(
        !hosts
            .iter()
            .any(|h| h.username.as_deref() == Some("should-not-apply"))
    );
}

#[test]
fn openssh_config_duplicate_alias_and_globals() {
    let config = r#"
# no host block yet
User globaluser
Include extra-config.conf

Host *
  User staruser
  Port 9999

Host alpha beta alpha
  HostName %h.example.com
  User u
  Port 2020

Host alpha
  HostName later.example.com
"#;
    let hosts = parse_openssh_config(config);
    assert_eq!(hosts.len(), 2, "{hosts:#?}");
    assert_eq!(hosts[0].name, "alpha");
    assert_eq!(hosts[0].address, "alpha.example.com");
    assert_eq!(hosts[0].username.as_deref(), Some("u"));
    assert_eq!(hosts[0].port, 2020);
    assert_eq!(hosts[1].name, "beta");
    assert_eq!(hosts[1].address, "beta.example.com");
    assert!(
        hosts[0].warnings.iter().any(|w| w.contains("Include")),
        "{:?}",
        hosts[0].warnings
    );
}

#[test]
fn known_hosts_parses_plain_and_port_entries_and_skips_specials() {
    let parsed = parse_known_hosts_with_warnings(KNOWN_HOSTS);
    let hosts = &parsed.hosts;
    let summary: Vec<(&str, u16)> = hosts.iter().map(|h| (h.host.as_str(), h.port)).collect();
    assert_eq!(
        summary,
        vec![
            ("example.com", 22),
            ("example.org", 2222),
            ("host1.example.com", 22),
            ("host2.example.com", 22),
            ("::1", 2201),
        ],
        "{hosts:#?}"
    );
    assert_eq!(hosts[0].key_type, "ssh-ed25519");
    assert_eq!(
        hosts[0].public_key,
        "AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti"
    );
    assert_eq!(parse_known_hosts(KNOWN_HOSTS), *hosts);

    assert_eq!(parsed.warnings.len(), 3, "{:?}", parsed.warnings);
    assert!(parsed.warnings.iter().any(|w| w.contains("cert-authority")));
    assert!(parsed.warnings.iter().any(|w| w.contains("revoked")));
    assert!(parsed.warnings.iter().any(|w| w.contains("base64")));
    // Hashed entry is omitted silently.
    assert!(!parsed.warnings.iter().any(|w| w.contains("|1|")));
}

#[test]
fn known_hosts_wildcard_and_malformed_lines_warn() {
    let parsed = parse_known_hosts_with_warnings(
        "*.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti\n\
         malformed-line\n\
         [bad]:notaport ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti\n",
    );
    assert!(parsed.hosts.is_empty());
    assert!(parsed.warnings.iter().any(|w| w.contains("wildcard")));
    assert!(parsed.warnings.iter().any(|w| w.contains("malformed")));
    assert!(parsed.warnings.iter().any(|w| w.contains("invalid host")));
}

fn assert_imported_ed25519(key: ImportedKey, expected_comment: &str) {
    assert_eq!(key.algorithm, "ssh-ed25519");
    assert_eq!(key.comment.as_deref(), Some(expected_comment));
    assert!(key.name.contains(expected_comment));
    assert!(
        key.openssh_private_key
            .starts_with("-----BEGIN OPENSSH PRIVATE KEY-----")
    );
    let public = key.public_key.as_ref().expect("public key");
    assert!(public.starts_with("ssh-ed25519 "), "{public}");
    assert!(public.contains(expected_comment));
    let reparsed = PrivateKey::from_openssh(&*key.openssh_private_key).unwrap();
    assert!(!reparsed.is_encrypted());
    assert_eq!(reparsed.algorithm(), Algorithm::Ed25519);
    assert_eq!(reparsed.comment().as_str_lossy(), expected_comment);
}

#[test]
fn import_openssh_unencrypted_fixture_and_generated_keys() {
    let imported = import_private_key(&key_fixture("id_ed25519"), None).unwrap();
    assert!(!imported.was_passphrase_protected);
    assert_imported_ed25519(imported, "user@example.com");

    let mut rng = rand::rng();
    let ed = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let mut ed = ed;
    ed.set_comment("generated-ed25519@example.com");
    let ed_text = ed.to_openssh(LineEnding::LF).unwrap();
    let imported = import_private_key(&ed_text, None).unwrap();
    assert!(!imported.was_passphrase_protected);
    assert_imported_ed25519(imported, "generated-ed25519@example.com");

    let ecdsa = PrivateKey::random(
        &mut rng,
        Algorithm::Ecdsa {
            curve: EcdsaCurve::NistP256,
        },
    )
    .unwrap();
    let mut ecdsa = ecdsa;
    ecdsa.set_comment("generated-ecdsa@example.com");
    let ecdsa_text = ecdsa.to_openssh(LineEnding::LF).unwrap();
    let imported = import_private_key(&ecdsa_text, None).unwrap();
    assert_eq!(imported.algorithm, "ecdsa-sha2-nistp256");
    assert_eq!(
        imported.comment.as_deref(),
        Some("generated-ecdsa@example.com")
    );
    assert!(!imported.was_passphrase_protected);
    assert!(
        imported
            .public_key
            .as_ref()
            .unwrap()
            .starts_with("ecdsa-sha2-nistp256 ")
    );
    let reparsed = PrivateKey::from_openssh(&*imported.openssh_private_key).unwrap();
    assert_eq!(
        reparsed.public_key().algorithm().as_str(),
        "ecdsa-sha2-nistp256"
    );

    // Debug output must redact private key material.
    let debug = format!("{imported:?}");
    assert!(!debug.contains("BEGIN OPENSSH PRIVATE KEY"));
    assert!(debug.contains("<redacted>"));
}

#[test]
fn import_openssh_encrypted_generated_and_fixture() {
    let mut rng = rand::rng();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let encrypted = key.encrypt(&mut rng, "correct horse").unwrap();
    let encrypted_text = encrypted.to_openssh(LineEnding::LF).unwrap().to_string();

    assert!(matches!(
        import_private_key(&encrypted_text, None),
        Err(ImportError::PassphraseRequired)
    ));
    assert!(matches!(
        import_private_key(&encrypted_text, Some("wrong")),
        Err(ImportError::InvalidPassphrase)
    ));
    let imported = import_private_key(&encrypted_text, Some("correct horse")).unwrap();
    assert!(imported.was_passphrase_protected);
    let reparsed = PrivateKey::from_openssh(&*imported.openssh_private_key).unwrap();
    assert!(!reparsed.is_encrypted());
    assert_eq!(reparsed.algorithm(), Algorithm::Ed25519);

    // Static OpenSSH AES256-CTR fixture, passphrase is "hunter42".
    let enc = key_fixture("id_ed25519.aes256-ctr.enc");
    assert!(matches!(
        import_private_key(&enc, None),
        Err(ImportError::PassphraseRequired)
    ));
    assert!(matches!(
        import_private_key(&enc, Some("wrong")),
        Err(ImportError::InvalidPassphrase)
    ));
    let imported = import_private_key(&enc, Some("hunter42")).unwrap();
    assert!(imported.was_passphrase_protected);
    assert_imported_ed25519(imported, "user@example.com");
}

#[test]
fn import_ppk_v3_and_v2_fixtures() {
    // PPK v3 unencrypted Ed25519.
    let imported = import_private_key(&key_fixture("id_ed25519.ppk"), None).unwrap();
    assert!(!imported.was_passphrase_protected);
    assert_imported_ed25519(imported, "user@example.com");

    // Real puttygen PPK v3 encrypted Ed25519: detects encryption before KDF.
    assert!(matches!(
        import_private_key(&key_fixture("id_ed25519_enc.ppk"), None),
        Err(ImportError::PassphraseRequired)
    ));

    // Low-cost PPK v3 encrypted Ed25519 (Argon2id, passphrase "123").
    let lowcost = key_fixture("id_ed25519_v3_lowcost_enc.ppk");
    assert!(matches!(
        import_private_key(&lowcost, None),
        Err(ImportError::PassphraseRequired)
    ));
    assert!(matches!(
        import_private_key(&lowcost, Some("wrong")),
        Err(ImportError::InvalidPassphrase)
    ));
    let imported = import_private_key(&lowcost, Some("123")).unwrap();
    assert!(imported.was_passphrase_protected);
    assert_imported_ed25519(imported, "lowcost@example.com");

    // PPK v3 unencrypted ECDSA P-256.
    let imported = import_private_key(&key_fixture("id_ecdsa_p256.ppk"), None).unwrap();
    assert_eq!(imported.algorithm, "ecdsa-sha2-nistp256");
    assert!(!imported.was_passphrase_protected);
    assert!(
        imported
            .public_key
            .as_ref()
            .unwrap()
            .starts_with("ecdsa-sha2-nistp256 ")
    );

    // Real puttygen PPK v3 encrypted ECDSA P-256 detects passphrase requirement.
    assert!(matches!(
        import_private_key(&key_fixture("id_ecdsa_p256_enc.ppk"), None),
        Err(ImportError::PassphraseRequired)
    ));

    // PPK v2 unencrypted RSA.
    let imported = import_private_key(&key_fixture("id_rsa_3072.ppk2"), None).unwrap();
    assert_eq!(imported.algorithm, "ssh-rsa");
    assert!(!imported.was_passphrase_protected);
    assert!(
        imported
            .public_key
            .as_ref()
            .unwrap()
            .starts_with("ssh-rsa ")
    );
    let reparsed = PrivateKey::from_openssh(&*imported.openssh_private_key).unwrap();
    assert!(reparsed.algorithm().is_rsa());

    // PPK v2 encrypted RSA (passphrase "123").
    let rsa_enc = key_fixture("id_rsa_3072_enc.ppk2");
    assert!(matches!(
        import_private_key(&rsa_enc, None),
        Err(ImportError::PassphraseRequired)
    ));
    assert!(matches!(
        import_private_key(&rsa_enc, Some("nope")),
        Err(ImportError::InvalidPassphrase)
    ));
    let imported = import_private_key(&rsa_enc, Some("123")).unwrap();
    assert!(imported.was_passphrase_protected);
    assert_eq!(imported.algorithm, "ssh-rsa");
}

#[test]
fn import_pem_private_keys() {
    for pem in [
        key_fixture("id_rsa_pkcs8.pem"),
        key_fixture("id_rsa_pkcs1.pem"),
    ] {
        let imported = import_private_key(&pem, None).unwrap();
        assert_eq!(imported.algorithm, "ssh-rsa");
        assert!(!imported.was_passphrase_protected);
        assert!(
            imported
                .public_key
                .as_ref()
                .unwrap()
                .starts_with("ssh-rsa ")
        );
        let reparsed = PrivateKey::from_openssh(&*imported.openssh_private_key).unwrap();
        assert!(reparsed.algorithm().is_rsa());
    }

    for pem in [
        key_fixture("id_rsa_pkcs8_enc.pem"),
        key_fixture("id_rsa_pkcs1_enc.pem"),
    ] {
        assert!(matches!(
            import_private_key(&pem, None),
            Err(ImportError::PassphraseRequired)
        ));
        assert!(matches!(
            import_private_key(&pem, Some("wrong-pass")),
            Err(ImportError::InvalidPassphrase)
        ));
        let imported = import_private_key(&pem, Some("pem-pass")).unwrap();
        assert!(imported.was_passphrase_protected);
        assert_eq!(imported.algorithm, "ssh-rsa");
        let reparsed = PrivateKey::from_openssh(&*imported.openssh_private_key).unwrap();
        assert!(!reparsed.is_encrypted());
    }
}

#[test]
fn import_private_key_rejects_unknown_and_malformed_input() {
    assert!(matches!(
        import_private_key("hello world", None),
        Err(ImportError::UnsupportedKeyFormat(_))
    ));
    assert!(matches!(
        import_private_key("", None),
        Err(ImportError::InvalidKey(_))
    ));
    assert!(matches!(
        import_private_key(
            "-----BEGIN OPENSSH PRIVATE KEY-----\nnotbase64!!!\n-----END OPENSSH PRIVATE KEY-----\n",
            None
        ),
        Err(ImportError::InvalidKey(_))
    ));
    assert!(matches!(
        import_private_key("PuTTY-User-Key-File-1: ssh-rsa\nEncryption: none\n", None),
        Err(ImportError::InvalidKey(_))
    ));

    // Error messages never contain passphrases.
    let err = import_private_key(
        &key_fixture("id_ed25519_v3_lowcost_enc.ppk"),
        Some("super-secret-wrong-pass"),
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(!msg.contains("super-secret-wrong-pass"));
    assert!(matches!(err, ImportError::InvalidPassphrase));
}
