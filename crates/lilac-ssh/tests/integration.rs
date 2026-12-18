//! In-process russh server integration tests: host keys, auth methods, PTY,
//! exec, SFTP subsystem and jump-host routing.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use lilac_ssh::{
    AuthMethod, AuthMethodKind, ConnectOptions, Connection, Endpoint, ForwardKind, ForwardSpec,
    HostKeyStatus, JumpHop, KeyboardInteractivePrompt, LogEvent, PasswordPrompt,
    PasswordPromptKind, Prompts, ProxyConfig, ProxyKind, Route, TotpAlgorithm, TotpConfig,
    start_forward,
};
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{Auth, ChannelOpenHandle, Msg, Response, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use zeroize::Zeroizing;

#[derive(Default)]
struct PromptState {
    host_key_calls: Vec<(String, u16, HostKeyStatus)>,
    password_calls: Vec<PasswordPrompt>,
    kbd_calls: Vec<KeyboardInteractivePrompt>,
}

struct TestPrompts {
    confirm_host_key: bool,
    password_answer: Option<String>,
    kbd_answer: Option<Vec<String>>,
    state: Mutex<PromptState>,
}

impl TestPrompts {
    fn new(confirm_host_key: bool) -> Self {
        Self {
            confirm_host_key,
            password_answer: None,
            kbd_answer: None,
            state: Mutex::new(PromptState::default()),
        }
    }

    fn with_password(mut self, password: &str) -> Self {
        self.password_answer = Some(password.to_string());
        self
    }

    fn with_kbd_answer(mut self, answers: Vec<String>) -> Self {
        self.kbd_answer = Some(answers);
        self
    }

    fn host_key_call_count(&self) -> usize {
        self.state.lock().unwrap().host_key_calls.len()
    }

    fn last_status(&self) -> Option<HostKeyStatus> {
        self.state
            .lock()
            .unwrap()
            .host_key_calls
            .last()
            .map(|(_, _, status)| status.clone())
    }

    fn password_calls(&self) -> Vec<PasswordPrompt> {
        self.state.lock().unwrap().password_calls.clone()
    }

    fn kbd_calls(&self) -> Vec<KeyboardInteractivePrompt> {
        self.state.lock().unwrap().kbd_calls.clone()
    }
}

#[async_trait]
impl Prompts for TestPrompts {
    async fn confirm_host_key(
        &self,
        host: &str,
        port: u16,
        status: &HostKeyStatus,
    ) -> anyhow::Result<bool> {
        self.state
            .lock()
            .unwrap()
            .host_key_calls
            .push((host.to_string(), port, status.clone()));
        Ok(self.confirm_host_key)
    }

    async fn password(&self, prompt: &PasswordPrompt) -> anyhow::Result<Option<Zeroizing<String>>> {
        self.state
            .lock()
            .unwrap()
            .password_calls
            .push(prompt.clone());
        Ok(self.password_answer.clone().map(Zeroizing::new))
    }

    async fn keyboard_interactive(
        &self,
        prompt: &KeyboardInteractivePrompt,
    ) -> anyhow::Result<Vec<String>> {
        self.state.lock().unwrap().kbd_calls.push(prompt.clone());
        Ok(self
            .kbd_answer
            .clone()
            .unwrap_or_else(|| vec![String::new(); prompt.questions.len()]))
    }
}

#[derive(Clone, Default)]
struct TestPolicy {
    expected_user: Option<String>,
    password: Option<String>,
    accept_none: bool,
    accept_pubkey: bool,
    expected_pubkey: Option<PublicKey>,
    kbd_password: Option<String>,
    kbd_totp_secret: Option<String>,
    kbd_fixed_prompts: Option<Vec<(String, bool)>>,
    kbd_expected_answers: Option<Vec<String>>,
    accept_sftp: bool,
    exec_exit: u32,
    shell_exit: u32,
}

type PtyRecord = (u32, u32, u32, u32);
type WindowChangeRecord = (u32, u32);

#[derive(Clone, Default)]
struct TestRecords {
    pty: Arc<Mutex<Vec<PtyRecord>>>,
    window_changes: Arc<Mutex<Vec<WindowChangeRecord>>>,
    exec_commands: Arc<Mutex<Vec<Vec<u8>>>>,
    direct_tcpip: Arc<Mutex<Vec<(String, u32)>>>,
    remote_forwards: Arc<Mutex<Vec<(String, u32)>>>,
}

struct TestSshHandler {
    policy: TestPolicy,
    records: TestRecords,
    #[allow(dead_code)]
    channels: HashMap<ChannelId, Channel<Msg>>,
}

fn user_matches(policy: &TestPolicy, user: &str) -> bool {
    policy
        .expected_user
        .as_deref()
        .map(|expected| expected == user)
        .unwrap_or(true)
}

fn totp_answer_matches(secret: &str, answer: &str) -> bool {
    let Ok(cfg) = TotpConfig::sha1(secret) else {
        return false;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let period = cfg.period;
    [now, now.saturating_sub(period), now.saturating_add(period)]
        .into_iter()
        .filter_map(|t| cfg.generate_at(t).ok())
        .any(|code| code == answer)
}

impl russh::server::Handler for TestSshHandler {
    type Error = russh::Error;

    async fn auth_none(&mut self, user: &str) -> Result<Auth, Self::Error> {
        if self.policy.accept_none && user_matches(&self.policy, user) {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user_matches(&self.policy, user) && self.policy.password.as_deref() == Some(password) {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if !self.policy.accept_pubkey || !user_matches(&self.policy, user) {
            return Ok(Auth::reject());
        }
        if let Some(expected) = &self.policy.expected_pubkey
            && expected.key_data() != key.public_key.key_data()
        {
            return Ok(Auth::reject());
        }
        Ok(Auth::Accept)
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _submethods: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        if !user_matches(&self.policy, user) {
            return Ok(Auth::reject());
        }
        let prompts: Vec<(String, bool)> = if let Some(fixed) = &self.policy.kbd_fixed_prompts {
            fixed.clone()
        } else {
            let mut list = Vec::new();
            if self.policy.kbd_password.is_some() {
                list.push(("Password:".to_string(), false));
            }
            if self.policy.kbd_totp_secret.is_some() {
                list.push(("Verification code:".to_string(), false));
            }
            if list.is_empty() {
                return Ok(Auth::reject());
            }
            list
        };
        let Some(response) = response else {
            let prompt_cow = prompts
                .into_iter()
                .map(|(text, echo)| (std::borrow::Cow::Owned(text), echo))
                .collect::<Vec<_>>();
            return Ok(Auth::Partial {
                name: "test-challenge".into(),
                instructions: "Enter credentials".into(),
                prompts: std::borrow::Cow::Owned(prompt_cow),
            });
        };
        let answers: Vec<String> = response
            .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
            .collect();
        if let Some(expected) = &self.policy.kbd_expected_answers {
            if answers == *expected {
                return Ok(Auth::Accept);
            }
            return Ok(Auth::reject());
        }
        let mut index = 0usize;
        if let Some(password) = &self.policy.kbd_password {
            if answers.get(index).map(String::as_str) != Some(password.as_str()) {
                return Ok(Auth::reject());
            }
            index += 1;
        }
        if let Some(secret) = &self.policy.kbd_totp_secret {
            let Some(answer) = answers.get(index) else {
                return Ok(Auth::reject());
            };
            if !totp_answer_matches(secret, answer) {
                return Ok(Auth::reject());
            }
        }
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let id = channel.id();
        reply.accept().await;
        self.channels.insert(id, channel);
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        col_width: u32,
        row_height: u32,
        pix_width: u32,
        pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.records
            .pty
            .lock()
            .unwrap()
            .push((col_width, row_height, pix_width, pix_height));
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, b"welcome\r\n".to_vec())?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.records
            .exec_commands
            .lock()
            .unwrap()
            .push(data.to_vec());
        session.channel_success(channel)?;
        session.data(channel, b"hello from exec\n".to_vec())?;
        session.extended_data(channel, 1, b"exec stderr\n".to_vec())?;
        session.exit_status_request(channel, self.policy.exec_exit)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp" && self.policy.accept_sftp {
            session.channel_success(channel)?;
            session.data(channel, b"sftp-ready".to_vec())?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.records
            .window_changes
            .lock()
            .unwrap()
            .push((col_width, row_height));
        session.channel_success(channel)?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if !self.channels.contains_key(&channel) {
            // direct-tcpip channels are bridged via ChannelStream, not echoed.
            return Ok(());
        }
        if data == b"exit" {
            session.exit_status_request(channel, self.policy.shell_exit)?;
            session.eof(channel)?;
            session.close(channel)?;
        } else {
            session.data(channel, data.to_vec())?;
        }
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.records
            .direct_tcpip
            .lock()
            .unwrap()
            .push((host_to_connect.to_string(), port_to_connect));
        let host = host_to_connect.to_string();
        match TcpStream::connect((host.as_str(), port_to_connect as u16)).await {
            Ok(mut tcp) => {
                reply.accept().await;
                tokio::spawn(async move {
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                });
            }
            Err(_) => {
                reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
            }
        }
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.records
            .remote_forwards
            .lock()
            .unwrap()
            .push((address.to_string(), *port));
        Ok(true)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        address: &str,
        port: u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.records
            .remote_forwards
            .lock()
            .unwrap()
            .retain(|(h, p)| !(*h == address && *p == port));
        Ok(true)
    }
}

struct TestServer {
    endpoint: Endpoint,
    task: tokio::task::JoinHandle<()>,
    records: TestRecords,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn spawn_test_server(policy: TestPolicy, host_key: PrivateKey) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(russh::server::Config {
        keys: vec![host_key],
        auth_rejection_time: Duration::from_millis(1),
        auth_rejection_time_initial: Some(Duration::from_millis(1)),
        inactivity_timeout: Some(Duration::from_secs(120)),
        server_id: russh::SshId::Standard(std::borrow::Cow::Borrowed("SSH-2.0-LilacTest_1.0")),
        ..Default::default()
    });
    let records = TestRecords::default();
    let records_for_task = records.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _addr)) = listener.accept().await else {
                break;
            };
            let config = config.clone();
            let policy = policy.clone();
            let records = records_for_task.clone();
            tokio::spawn(async move {
                let handler = TestSshHandler {
                    policy,
                    records,
                    channels: HashMap::new(),
                };
                if let Ok(session) = russh::server::run_stream(config, stream, handler).await {
                    let _ = session.await;
                }
            });
        }
    });
    TestServer {
        endpoint: Endpoint::new("127.0.0.1", port),
        task,
        records,
    }
}

fn test_host_key() -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap()
}

fn temp_known_hosts() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lilac").join("known_hosts");
    (dir, path)
}

fn options(path: &std::path::Path) -> ConnectOptions {
    ConnectOptions {
        known_hosts_path: path.to_path_buf(),
        connect_timeout: Duration::from_secs(5),
        ..Default::default()
    }
}

async fn read_shell_contains(session: &mut lilac_ssh::ShellSession, needle: &[u8]) -> Vec<u8> {
    let mut collected = Vec::new();
    for _ in 0..50 {
        let chunk = tokio::time::timeout(Duration::from_secs(5), session.read())
            .await
            .expect("shell read timed out")
            .unwrap();
        match chunk {
            Some(bytes) => {
                collected.extend_from_slice(&bytes);
                if collected.windows(needle.len()).any(|w| w == needle) {
                    return collected;
                }
            }
            None => break,
        }
    }
    panic!(
        "did not observe {:?} in shell output {:?}",
        String::from_utf8_lossy(needle),
        String::from_utf8_lossy(&collected)
    );
}

#[tokio::test]
async fn host_key_learned_then_matched_auth_shell_exec_sftp() {
    let (_dir, kh_path) = temp_known_hosts();
    let host_key = test_host_key();
    let policy = TestPolicy {
        expected_user: Some("alice".into()),
        password: Some("pw123".into()),
        accept_sftp: true,
        exec_exit: 3,
        shell_exit: 7,
        ..Default::default()
    };
    let server = spawn_test_server(policy, host_key).await;
    let prompts = Arc::new(TestPrompts::new(true));
    let mut conn = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts.clone(),
    )
    .await
    .unwrap();

    // Host key confirmation and connection info.
    assert_eq!(prompts.host_key_call_count(), 1);
    match prompts.last_status().unwrap() {
        HostKeyStatus::Unknown {
            fingerprint,
            key_type,
        } => {
            assert!(fingerprint.starts_with("SHA256:"));
            assert_eq!(key_type, "ssh-ed25519");
        }
        other => panic!("unexpected host key status: {other:?}"),
    }
    let info = conn.info();
    assert_eq!(
        info.server_version.as_deref(),
        Some("SSH-2.0-LilacTest_1.0")
    );
    let algos = info.algorithms.unwrap();
    assert_eq!(algos.kex, "mlkem768x25519-sha256");
    assert_eq!(algos.host_key, "ssh-ed25519");
    assert!(!algos.cipher_client_to_server.is_empty());
    assert_eq!(
        conn.server_version().as_deref(),
        Some("SSH-2.0-LilacTest_1.0")
    );
    assert!(kh_path.exists());

    // Password auth: keyboard-interactive rejected, then password accepted.
    let outcome = conn
        .authenticate(
            "alice",
            &[AuthMethod::Password(Zeroizing::new("pw123".into()))],
            prompts.clone(),
        )
        .await
        .unwrap();
    assert!(outcome.success);
    assert_eq!(outcome.method, Some(AuthMethodKind::Password));
    assert_eq!(outcome.attempts.len(), 2);
    assert_eq!(
        outcome.attempts[0].method,
        AuthMethodKind::KeyboardInteractive
    );
    assert!(!outcome.attempts[0].success);
    assert_eq!(outcome.attempts[1].method, AuthMethodKind::Password);
    assert!(outcome.attempts[1].success);

    // Structured log contains no secrets.
    let log = conn.log();
    let serialized = serde_json::to_string(&log).unwrap();
    assert!(!serialized.contains("pw123"));
    assert!(
        log.iter()
            .any(|e| matches!(e, LogEvent::ServerVersion { .. }))
    );
    assert!(log.iter().any(|e| matches!(e, LogEvent::Algorithms { .. })));
    assert!(log.iter().any(|e| matches!(e, LogEvent::HostKey { .. })));
    assert!(
        log.iter()
            .any(|e| matches!(e, LogEvent::AuthResult { success: true, .. }))
    );

    // Exec.
    let output = conn.execute("echo hello").await.unwrap();
    assert_eq!(output.stdout, b"hello from exec\n");
    assert_eq!(output.stderr, b"exec stderr\n");
    assert_eq!(output.exit_status, Some(3));
    assert!(!output.success());
    assert_eq!(
        server.records.exec_commands.lock().unwrap().as_slice(),
        &[b"echo hello".to_vec()]
    );

    // Shell with PTY, echo, resize, exit status.
    let mut shell = conn.open_shell(80, 24, Some((800, 600))).await.unwrap();
    let welcome = read_shell_contains(&mut shell, b"welcome\r\n").await;
    assert!(welcome.starts_with(b"welcome\r\n"));
    shell.write(b"echo-me").await.unwrap();
    let echoed = read_shell_contains(&mut shell, b"echo-me").await;
    assert!(echoed.windows(7).any(|w| w == b"echo-me"));
    shell.resize(120, 40, None).await.unwrap();
    // Give the window-change request time to reach the server.
    tokio::time::sleep(Duration::from_millis(50)).await;
    shell.write(b"exit").await.unwrap();
    let mut tail = Vec::new();
    while let Some(bytes) = tokio::time::timeout(Duration::from_secs(5), shell.read())
        .await
        .unwrap()
        .unwrap()
    {
        tail.extend_from_slice(&bytes);
    }
    assert!(shell.is_closed());
    assert_eq!(shell.exit_status(), Some(7));
    let _ = tail;
    assert_eq!(
        server.records.pty.lock().unwrap().as_slice(),
        &[(80, 24, 800, 600)]
    );
    assert_eq!(
        server.records.window_changes.lock().unwrap().as_slice(),
        &[(120, 40)]
    );

    // SFTP channel.
    let mut sftp_channel = conn.open_sftp().await.unwrap();
    match tokio::time::timeout(Duration::from_secs(5), sftp_channel.wait())
        .await
        .unwrap()
        .unwrap()
    {
        russh::ChannelMsg::Data { data } => assert_eq!(&data[..], b"sftp-ready"),
        other => panic!("unexpected SFTP message: {other:?}"),
    }
    sftp_channel.data_bytes(b"ping".to_vec()).await.unwrap();
    match tokio::time::timeout(Duration::from_secs(5), sftp_channel.wait())
        .await
        .unwrap()
        .unwrap()
    {
        russh::ChannelMsg::Data { data } => assert_eq!(&data[..], b"ping"),
        other => panic!("unexpected SFTP echo message: {other:?}"),
    }

    // Second connection uses learned host key without prompting again.
    let prompts2 = Arc::new(TestPrompts::new(false));
    let mut conn2 = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts2.clone(),
    )
    .await
    .unwrap();
    assert_eq!(prompts2.host_key_call_count(), 0);
    let outcome2 = conn2
        .authenticate(
            "alice",
            &[AuthMethod::Password(Zeroizing::new("pw123".into()))],
            prompts2.clone(),
        )
        .await
        .unwrap();
    assert!(outcome2.success);

    // Failure outcome when credentials are wrong.
    let conn3 = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        Arc::new(TestPrompts::new(false)),
    )
    .await
    .unwrap();
    let mut conn3 = conn3;
    let bad = conn3
        .authenticate(
            "alice",
            &[AuthMethod::Password(Zeroizing::new("wrong".into()))],
            Arc::new(TestPrompts::new(false)),
        )
        .await
        .unwrap();
    assert!(!bad.success);
    assert_eq!(bad.method, None);

    conn.disconnect().await.unwrap();
    conn2.disconnect().await.unwrap();
}

#[tokio::test]
async fn host_key_mismatch_rejected_by_default_then_accepted() {
    let (_dir, kh_path) = temp_known_hosts();
    let host_key = test_host_key();
    let policy = TestPolicy {
        password: Some("pw".into()),
        ..Default::default()
    };
    let server = spawn_test_server(policy, host_key.clone()).await;
    // Record a different key for this host:port.
    let other = test_host_key();
    let mut kh = lilac_ssh::KnownHosts::new();
    kh.learn(
        &server.endpoint.host,
        server.endpoint.port,
        other.public_key(),
    )
    .unwrap();
    kh.save(&kh_path).unwrap();

    // Rejecting the changed key fails the connection.
    let reject_prompts = Arc::new(TestPrompts::new(false));
    let err = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        reject_prompts.clone(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, lilac_ssh::SshError::HostKeyRejected { .. }));
    match reject_prompts.last_status().unwrap() {
        HostKeyStatus::Mismatch { expected, actual } => {
            assert!(expected.starts_with("SHA256:"));
            assert!(actual.starts_with("SHA256:"));
            assert_ne!(expected, actual);
        }
        other => panic!("expected mismatch, got {other:?}"),
    }

    // Accepting the changed key updates known_hosts.
    let accept_prompts = Arc::new(TestPrompts::new(true));
    let conn = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        accept_prompts.clone(),
    )
    .await
    .unwrap();
    assert_eq!(accept_prompts.host_key_call_count(), 1);
    let loaded = lilac_ssh::KnownHosts::load(&kh_path).unwrap();
    assert!(matches!(
        loaded.verify(
            &server.endpoint.host,
            server.endpoint.port,
            host_key.public_key()
        ),
        HostKeyStatus::Match { .. }
    ));
    conn.disconnect().await.unwrap();
}

#[tokio::test]
async fn auth_keyboard_interactive_password_and_totp_auto_answer() {
    let (_dir, kh_path) = temp_known_hosts();
    let host_key = test_host_key();
    let totp_secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    let policy = TestPolicy {
        expected_user: Some("bob".into()),
        kbd_password: Some("kbd-pw".into()),
        kbd_totp_secret: Some(totp_secret.into()),
        ..Default::default()
    };
    let server = spawn_test_server(policy, host_key).await;
    let prompts = Arc::new(TestPrompts::new(true));
    let mut conn = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts.clone(),
    )
    .await
    .unwrap();
    let totp = TotpConfig::new(totp_secret, 6, 30, TotpAlgorithm::Sha1).unwrap();
    let outcome = conn
        .authenticate(
            "bob",
            &[AuthMethod::KeyboardInteractive {
                password: Some(Zeroizing::new("kbd-pw".into())),
                totp: Some(totp),
            }],
            prompts.clone(),
        )
        .await
        .unwrap();
    assert!(outcome.success);
    assert_eq!(outcome.method, Some(AuthMethodKind::KeyboardInteractive));
    assert!(prompts.password_calls().is_empty());
    assert!(prompts.kbd_calls().is_empty());
    conn.disconnect().await.unwrap();

    // Missing password triggers Prompts::password with kind Password.
    let prompts2 = Arc::new(TestPrompts::new(false).with_password("kbd-pw"));
    let mut conn2 = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts2.clone(),
    )
    .await
    .unwrap();
    let totp2 = TotpConfig::new(totp_secret, 6, 30, TotpAlgorithm::Sha1).unwrap();
    let outcome2 = conn2
        .authenticate(
            "bob",
            &[AuthMethod::KeyboardInteractive {
                password: None,
                totp: Some(totp2),
            }],
            prompts2.clone(),
        )
        .await
        .unwrap();
    assert!(outcome2.success);
    let calls = prompts2.password_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, PasswordPromptKind::Password);
    assert_eq!(calls[0].message, "Password:");
    conn2.disconnect().await.unwrap();
}

#[tokio::test]
async fn auth_keyboard_interactive_ui_fallback_and_wrong_totp() {
    let (_dir, kh_path) = temp_known_hosts();
    let host_key = test_host_key();
    let policy = TestPolicy {
        kbd_fixed_prompts: Some(vec![("Favorite color:".into(), true)]),
        kbd_expected_answers: Some(vec!["blue".into()]),
        ..Default::default()
    };
    let server = spawn_test_server(policy, host_key).await;
    let prompts = Arc::new(TestPrompts::new(true).with_kbd_answer(vec!["blue".into()]));
    let mut conn = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts.clone(),
    )
    .await
    .unwrap();
    let outcome = conn
        .authenticate(
            "carol",
            &[AuthMethod::KeyboardInteractive {
                password: None,
                totp: None,
            }],
            prompts.clone(),
        )
        .await
        .unwrap();
    assert!(outcome.success);
    let calls = prompts.kbd_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].questions.len(), 1);
    assert_eq!(calls[0].questions[0].prompt, "Favorite color:");
    assert!(calls[0].questions[0].echo);
    assert_eq!(calls[0].name, "test-challenge");
    conn.disconnect().await.unwrap();

    // Wrong TOTP yields an authentication failure, not a protocol error.
    let totp_secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    let policy2 = TestPolicy {
        kbd_totp_secret: Some(totp_secret.into()),
        ..Default::default()
    };
    let server2 = spawn_test_server(policy2, test_host_key()).await;
    let prompts2 = Arc::new(TestPrompts::new(true));
    let mut conn2 = Connection::connect(
        Route::direct(server2.endpoint.clone()),
        options(&kh_path),
        prompts2.clone(),
    )
    .await
    .unwrap();
    let bad_totp = TotpConfig::new("MZXW6YTBOI======", 6, 30, TotpAlgorithm::Sha1).unwrap();
    let outcome2 = conn2
        .authenticate(
            "carol",
            &[AuthMethod::KeyboardInteractive {
                password: None,
                totp: Some(bad_totp),
            }],
            prompts2,
        )
        .await
        .unwrap();
    assert!(!outcome2.success);
}

/// 127.0.0.1 上的简单回显服务器（转发数据面验证用）。
async fn spawn_echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    addr
}

#[tokio::test]
async fn forwarding_local_dynamic_and_remote_request() {
    let (_dir, kh_path) = temp_known_hosts();
    let host_key = test_host_key();
    let policy = TestPolicy {
        expected_user: Some("frank".into()),
        accept_none: true,
        ..Default::default()
    };
    let server = spawn_test_server(policy, host_key).await;
    let prompts = Arc::new(TestPrompts::new(true));
    let mut conn = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts.clone(),
    )
    .await
    .unwrap();
    let outcome = conn
        .authenticate("frank", &[AuthMethod::None], prompts.clone())
        .await
        .unwrap();
    assert!(outcome.success);
    let conn = Arc::new(conn);
    let echo = spawn_echo_server().await;

    // -L：本地监听经 direct-tcpip 桥接到回显服务器。
    let local = start_forward(
        conn.clone(),
        ForwardSpec {
            id: "t-local".into(),
            name: "t-local".into(),
            kind: ForwardKind::Local,
            bind_host: "127.0.0.1".into(),
            bind_port: 0,
            target_host: "127.0.0.1".into(),
            target_port: echo.port(),
        },
    )
    .await
    .unwrap();
    assert_ne!(local.bind_port, 0);
    let mut stream = TcpStream::connect(("127.0.0.1", local.bind_port))
        .await
        .unwrap();
    stream.write_all(b"hello-local").await.unwrap();
    let mut buf = [0u8; 11];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"hello-local");
    local.stop(&conn).await;

    // -D：SOCKS5 域名 CONNECT 经同一数据面到达回显服务器。
    let dynamic = start_forward(
        conn.clone(),
        ForwardSpec {
            id: "t-dyn".into(),
            name: "t-dyn".into(),
            kind: ForwardKind::Dynamic,
            bind_host: "127.0.0.1".into(),
            bind_port: 0,
            target_host: String::new(),
            target_port: 0,
        },
    )
    .await
    .unwrap();
    let mut socks = TcpStream::connect(("127.0.0.1", dynamic.bind_port))
        .await
        .unwrap();
    socks.write_all(&[5, 1, 0]).await.unwrap();
    let mut greeting = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(5), socks.read_exact(&mut greeting))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(greeting, [5, 0]);
    let mut request = vec![5, 1, 0, 3, 9];
    request.extend_from_slice(b"localhost");
    request.extend_from_slice(&echo.port().to_be_bytes());
    socks.write_all(&request).await.unwrap();
    let mut reply = [0u8; 10];
    tokio::time::timeout(Duration::from_secs(5), socks.read_exact(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply[0], 5);
    assert_eq!(reply[1], 0, "SOCKS CONNECT should succeed: {reply:?}");
    socks.write_all(b"via-socks").await.unwrap();
    let mut echoed = [0u8; 9];
    tokio::time::timeout(Duration::from_secs(5), socks.read_exact(&mut echoed))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&echoed, b"via-socks");
    dynamic.stop(&conn).await;

    // -R：请求/取消与服务器记录一致（数据面由真实 OpenSSH GUI 实测覆盖）。
    let actual = conn
        .request_remote_forward("127.0.0.1", 18199, "127.0.0.1", echo.port())
        .await
        .unwrap();
    assert_eq!(actual, 18199);
    assert!(
        server
            .records
            .remote_forwards
            .lock()
            .unwrap()
            .iter()
            .any(|(h, p)| h == "127.0.0.1" && *p == 18199),
        "server should record the tcpip-forward request"
    );
    conn.cancel_remote_forward("127.0.0.1", 18199)
        .await
        .unwrap();
    assert!(
        server.records.remote_forwards.lock().unwrap().is_empty(),
        "server record should be cleared after cancel"
    );

    // start_forward 的 Remote 封装：stop 时自动取消。
    let remote = start_forward(
        conn.clone(),
        ForwardSpec {
            id: "t-remote".into(),
            name: "t-remote".into(),
            kind: ForwardKind::Remote,
            bind_host: "127.0.0.1".into(),
            bind_port: 18200,
            target_host: "127.0.0.1".into(),
            target_port: echo.port(),
        },
    )
    .await
    .unwrap();
    assert_eq!(remote.bind_port, 18200);
    assert_eq!(server.records.remote_forwards.lock().unwrap().len(), 1);
    remote.stop(&conn).await;
    assert!(server.records.remote_forwards.lock().unwrap().is_empty());

    conn.disconnect().await.unwrap();
}

#[tokio::test]
async fn ping_rtt_measures_keepalive_round_trip() {
    let (_dir, kh_path) = temp_known_hosts();
    let host_key = test_host_key();
    let policy = TestPolicy {
        expected_user: Some("erin".into()),
        accept_none: true,
        ..Default::default()
    };
    let server = spawn_test_server(policy, host_key).await;
    let prompts = Arc::new(TestPrompts::new(true));
    let mut conn = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts.clone(),
    )
    .await
    .unwrap();
    let outcome = conn
        .authenticate("erin", &[AuthMethod::None], prompts.clone())
        .await
        .unwrap();
    assert!(outcome.success);

    // The russh test server answers keepalive@openssh.com with
    // REQUEST_FAILURE, which still completes the ping wait: a real RTT.
    let rtt = conn.ping_rtt(Duration::from_secs(5)).await.unwrap();
    assert!(
        rtt < Duration::from_secs(5),
        "ping RTT should be well below the timeout: {rtt:?}"
    );
    // A second ping still works (global-request FIFO not desynced).
    let rtt2 = conn.ping_rtt(Duration::from_secs(5)).await.unwrap();
    assert!(rtt2 < Duration::from_secs(5));

    conn.disconnect().await.unwrap();
    // After disconnect the ping must fail fast, not hang or false-succeed.
    assert!(conn.ping_rtt(Duration::from_millis(500)).await.is_err());
}

#[tokio::test]
async fn auth_publickey_none_and_encrypted_key_prompt() {
    let (_dir, kh_path) = temp_known_hosts();
    let host_key = test_host_key();
    let user_key = test_host_key();
    let policy = TestPolicy {
        expected_user: Some("dave".into()),
        accept_none: true,
        accept_pubkey: true,
        expected_pubkey: Some(user_key.public_key().clone()),
        ..Default::default()
    };
    let server = spawn_test_server(policy, host_key).await;

    // none
    let prompts = Arc::new(TestPrompts::new(true));
    let mut conn = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts.clone(),
    )
    .await
    .unwrap();
    let outcome = conn
        .authenticate("dave", &[AuthMethod::None], prompts.clone())
        .await
        .unwrap();
    assert!(outcome.success);
    assert_eq!(outcome.method, Some(AuthMethodKind::None));
    conn.disconnect().await.unwrap();

    // publickey
    let prompts = Arc::new(TestPrompts::new(false));
    let mut conn = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts.clone(),
    )
    .await
    .unwrap();
    let outcome = conn
        .authenticate(
            "dave",
            &[AuthMethod::PrivateKey {
                key: user_key.clone(),
                passphrase: None,
            }],
            prompts.clone(),
        )
        .await
        .unwrap();
    assert!(outcome.success);
    assert_eq!(outcome.method, Some(AuthMethodKind::PublicKey));
    conn.disconnect().await.unwrap();

    // Encrypted key without passphrase uses Prompts::password(KeyPassphrase).
    let encrypted = user_key.encrypt(&mut rand::rng(), "key-pass").unwrap();
    let prompts = Arc::new(TestPrompts::new(false).with_password("key-pass"));
    let mut conn = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts.clone(),
    )
    .await
    .unwrap();
    let outcome = conn
        .authenticate(
            "dave",
            &[AuthMethod::PrivateKey {
                key: encrypted.clone(),
                passphrase: None,
            }],
            prompts.clone(),
        )
        .await
        .unwrap();
    assert!(outcome.success);
    let calls = prompts.password_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, PasswordPromptKind::KeyPassphrase);
    conn.disconnect().await.unwrap();

    // Encrypted key with wrong passphrase returns InvalidPassphrase.
    let prompts = Arc::new(TestPrompts::new(false));
    let mut conn = Connection::connect(
        Route::direct(server.endpoint.clone()),
        options(&kh_path),
        prompts.clone(),
    )
    .await
    .unwrap();
    let err = conn
        .authenticate(
            "dave",
            &[AuthMethod::PrivateKey {
                key: encrypted,
                passphrase: Some(Zeroizing::new("wrong".into())),
            }],
            prompts,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, lilac_ssh::SshError::InvalidPassphrase));
}

#[tokio::test]
async fn jump_host_route_opens_direct_tcpip_and_keeps_jump_alive() {
    let (_dir, kh_path) = temp_known_hosts();
    let target = spawn_test_server(
        TestPolicy {
            expected_user: Some("targetuser".into()),
            password: Some("targetpw".into()),
            ..Default::default()
        },
        test_host_key(),
    )
    .await;
    let jump = spawn_test_server(
        TestPolicy {
            expected_user: Some("jumpuser".into()),
            password: Some("jumppw".into()),
            ..Default::default()
        },
        test_host_key(),
    )
    .await;
    let route = Route {
        target: target.endpoint.clone(),
        jumps: vec![JumpHop {
            endpoint: jump.endpoint.clone(),
            username: "jumpuser".into(),
            auth: vec![AuthMethod::Password(Zeroizing::new("jumppw".into()))],
        }],
        proxy: None,
        proxy_command: None,
    };
    let prompts = Arc::new(TestPrompts::new(true));
    let mut conn = Connection::connect(route, options(&kh_path), prompts.clone())
        .await
        .unwrap();
    assert!(conn.route().jumps.len() == 1);
    let log = conn.log();
    assert!(
        log.iter()
            .any(|e| matches!(e, LogEvent::JumpConnected { .. }))
    );
    assert!(
        log.iter()
            .any(|e| matches!(e, LogEvent::RouteStep { step, .. } if step == "direct_tcpip"))
    );
    let direct = jump.records.direct_tcpip.lock().unwrap().clone();
    assert_eq!(direct.len(), 1);
    assert_eq!(direct[0].1, u32::from(target.endpoint.port));

    // Both jump and target host keys were learned.
    let loaded = lilac_ssh::KnownHosts::load(&kh_path).unwrap();
    assert_eq!(loaded.len(), 2);

    let outcome = conn
        .authenticate(
            "targetuser",
            &[AuthMethod::Password(Zeroizing::new("targetpw".into()))],
            prompts,
        )
        .await
        .unwrap();
    assert!(outcome.success);
    let output = conn.execute("jump-command").await.unwrap();
    assert_eq!(output.stdout, b"hello from exec\n");
    assert_eq!(output.exit_status, Some(0));
    conn.disconnect().await.unwrap();
}

struct TestProxy {
    endpoint: Endpoint,
    requests: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn bridge_tcp(mut a: TcpStream, mut b: TcpStream) {
    let _ = tokio::io::copy_bidirectional(&mut a, &mut b).await;
}

async fn spawn_socks5_proxy(
    target: SocketAddr,
    expected_auth: Option<(&'static str, &'static str)>,
) -> TestProxy {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_task = requests.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let requests = requests_task.clone();
            tokio::spawn(async move {
                let mut head = [0u8; 2];
                if stream.read_exact(&mut head).await.is_err() || head[0] != 0x05 {
                    return;
                }
                let mut methods = vec![0u8; usize::from(head[1])];
                if stream.read_exact(&mut methods).await.is_err() {
                    return;
                }
                let want_user = expected_auth.map(|(u, _)| u);
                let want_pass = expected_auth.map(|(_, p)| p);
                if expected_auth.is_some() {
                    if !methods.contains(&0x02) {
                        let _ = stream.write_all(&[0x05, 0xff]).await;
                        return;
                    }
                    if stream.write_all(&[0x05, 0x02]).await.is_err() {
                        return;
                    }
                    let mut ver_ulen = [0u8; 2];
                    if stream.read_exact(&mut ver_ulen).await.is_err() || ver_ulen[0] != 0x01 {
                        return;
                    }
                    let mut user = vec![0u8; usize::from(ver_ulen[1])];
                    if stream.read_exact(&mut user).await.is_err() {
                        return;
                    }
                    let mut plen = [0u8; 1];
                    if stream.read_exact(&mut plen).await.is_err() {
                        return;
                    }
                    let mut pass = vec![0u8; usize::from(plen[0])];
                    if stream.read_exact(&mut pass).await.is_err() {
                        return;
                    }
                    let ok = user == want_user.unwrap().as_bytes().to_vec()
                        && pass == want_pass.unwrap().as_bytes().to_vec();
                    if !ok {
                        let _ = stream.write_all(&[0x01, 0x01]).await;
                        return;
                    }
                    if stream.write_all(&[0x01, 0x00]).await.is_err() {
                        return;
                    }
                } else {
                    if !methods.contains(&0x00) {
                        let _ = stream.write_all(&[0x05, 0xff]).await;
                        return;
                    }
                    if stream.write_all(&[0x05, 0x00]).await.is_err() {
                        return;
                    }
                }
                let mut req_head = [0u8; 4];
                if stream.read_exact(&mut req_head).await.is_err() || req_head[1] != 0x01 {
                    return;
                }
                let host = match req_head[3] {
                    0x01 => {
                        let mut b = [0u8; 4];
                        if stream.read_exact(&mut b).await.is_err() {
                            return;
                        }
                        format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
                    }
                    0x03 => {
                        let mut len = [0u8; 1];
                        if stream.read_exact(&mut len).await.is_err() {
                            return;
                        }
                        let mut b = vec![0u8; usize::from(len[0])];
                        if stream.read_exact(&mut b).await.is_err() {
                            return;
                        }
                        String::from_utf8_lossy(&b).to_string()
                    }
                    0x04 => {
                        let mut b = [0u8; 16];
                        if stream.read_exact(&mut b).await.is_err() {
                            return;
                        }
                        let ip = std::net::Ipv6Addr::from(b);
                        ip.to_string()
                    }
                    _ => return,
                };
                let mut port_bytes = [0u8; 2];
                if stream.read_exact(&mut port_bytes).await.is_err() {
                    return;
                }
                let req_port = u16::from_be_bytes(port_bytes);
                requests.lock().unwrap().push(format!("{host}:{req_port}"));
                let Ok(outbound) = TcpStream::connect(target).await else {
                    let _ = stream
                        .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                        .await;
                    return;
                };
                if stream
                    .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                    .await
                    .is_err()
                {
                    return;
                }
                bridge_tcp(stream, outbound).await;
            });
        }
    });
    TestProxy {
        endpoint: Endpoint::new("127.0.0.1", port),
        requests,
        task,
    }
}

async fn spawn_http_proxy(
    target: SocketAddr,
    expected_auth: Option<(&'static str, &'static str)>,
) -> TestProxy {
    use base64::Engine as _;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_task = requests.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let requests = requests_task.clone();
            tokio::spawn(async move {
                let mut header = Vec::new();
                let mut byte = [0u8; 1];
                loop {
                    match stream.read(&mut byte).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {
                            header.push(byte[0]);
                            if header.ends_with(b"\r\n\r\n") {
                                break;
                            }
                            if header.len() > 16 * 1024 {
                                return;
                            }
                        }
                    }
                }
                let text = String::from_utf8_lossy(&header).to_string();
                let mut lines = text.split("\r\n");
                let Some(first) = lines.next() else {
                    return;
                };
                let mut parts = first.split_whitespace();
                if parts.next() != Some("CONNECT") {
                    let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
                    return;
                }
                let Some(authority) = parts.next() else {
                    return;
                };
                requests.lock().unwrap().push(authority.to_string());
                if let Some((user, pass)) = expected_auth {
                    let expected = format!(
                        "Basic {}",
                        base64::engine::general_purpose::STANDARD
                            .encode(format!("{user}:{pass}").as_bytes())
                    );
                    let authorized = lines.clone().any(|line| {
                        line.split_once(':')
                            .map(|(name, value)| {
                                name.trim().eq_ignore_ascii_case("proxy-authorization")
                                    && value.trim() == expected
                            })
                            .unwrap_or(false)
                    });
                    if !authorized {
                        let _ = stream
                            .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"lilac\"\r\n\r\n")
                            .await;
                        return;
                    }
                }
                let Ok(outbound) = TcpStream::connect(target).await else {
                    let _ = stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                    return;
                };
                if stream
                    .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                bridge_tcp(stream, outbound).await;
            });
        }
    });
    TestProxy {
        endpoint: Endpoint::new("127.0.0.1", port),
        requests,
        task,
    }
}

#[tokio::test]
async fn route_via_socks5_proxy_sends_domain_and_authenticates() {
    let (_dir, kh_path) = temp_known_hosts();
    let server = spawn_test_server(
        TestPolicy {
            expected_user: Some("alice".into()),
            password: Some("pw".into()),
            ..Default::default()
        },
        test_host_key(),
    )
    .await;
    let target_addr: SocketAddr = format!("127.0.0.1:{}", server.endpoint.port)
        .parse()
        .unwrap();
    let proxy = spawn_socks5_proxy(target_addr, Some(("pxuser", "pxpass"))).await;
    // Unresolvable locally: only the proxy resolves/connects it.
    let target = Endpoint::new("ssh.example.invalid", server.endpoint.port);
    let route = Route {
        target,
        jumps: Vec::new(),
        proxy: Some(ProxyConfig {
            kind: ProxyKind::Socks5,
            host: proxy.endpoint.host.clone(),
            port: proxy.endpoint.port,
            username: Some("pxuser".into()),
            password: Some(Zeroizing::new("pxpass".into())),
        }),
        proxy_command: None,
    };
    let prompts = Arc::new(TestPrompts::new(true));
    let mut conn = Connection::connect(route, options(&kh_path), prompts.clone())
        .await
        .unwrap();
    assert_eq!(
        proxy.requests.lock().unwrap().as_slice(),
        &[format!("ssh.example.invalid:{}", server.endpoint.port)]
    );
    let log_text = format!("{:?}", conn.log());
    assert!(!log_text.contains("pxpass"));
    assert!(
        conn.log()
            .iter()
            .any(|e| matches!(e, LogEvent::ProxyConnected { .. }))
    );
    let outcome = conn
        .authenticate(
            "alice",
            &[AuthMethod::Password(Zeroizing::new("pw".into()))],
            prompts,
        )
        .await
        .unwrap();
    assert!(outcome.success);
    assert_eq!(conn.info().host_key.unwrap().key_type, "ssh-ed25519");
    conn.disconnect().await.unwrap();
}

#[tokio::test]
async fn route_via_http_connect_proxy_with_jump_and_basic_auth() {
    let (_dir, kh_path) = temp_known_hosts();
    let target = spawn_test_server(
        TestPolicy {
            expected_user: Some("targetuser".into()),
            password: Some("targetpw".into()),
            ..Default::default()
        },
        test_host_key(),
    )
    .await;
    let jump = spawn_test_server(
        TestPolicy {
            expected_user: Some("jumpuser".into()),
            password: Some("jumppw".into()),
            ..Default::default()
        },
        test_host_key(),
    )
    .await;
    let jump_addr: SocketAddr = format!("127.0.0.1:{}", jump.endpoint.port).parse().unwrap();
    let proxy = spawn_http_proxy(jump_addr, Some(("pxuser", "pxpass"))).await;
    let route = Route {
        target: target.endpoint.clone(),
        jumps: vec![JumpHop {
            endpoint: jump.endpoint.clone(),
            username: "jumpuser".into(),
            auth: vec![AuthMethod::Password(Zeroizing::new("jumppw".into()))],
        }],
        proxy: Some(ProxyConfig {
            kind: ProxyKind::HttpConnect,
            host: proxy.endpoint.host.clone(),
            port: proxy.endpoint.port,
            username: Some("pxuser".into()),
            password: Some(Zeroizing::new("pxpass".into())),
        }),
        proxy_command: None,
    };
    let prompts = Arc::new(TestPrompts::new(true));
    let mut conn = Connection::connect(route, options(&kh_path), prompts.clone())
        .await
        .unwrap();
    // Proxy was only used for the first hop (the jump host), not the target.
    assert_eq!(
        proxy.requests.lock().unwrap().as_slice(),
        &[format!("{}:{}", jump.endpoint.host, jump.endpoint.port)]
    );
    let direct = jump.records.direct_tcpip.lock().unwrap().clone();
    assert_eq!(direct.len(), 1);
    assert_eq!(direct[0].1, u32::from(target.endpoint.port));
    let outcome = conn
        .authenticate(
            "targetuser",
            &[AuthMethod::Password(Zeroizing::new("targetpw".into()))],
            prompts,
        )
        .await
        .unwrap();
    assert!(outcome.success);
    let output = conn.execute("via-proxy-and-jump").await.unwrap();
    assert_eq!(output.stdout, b"hello from exec\n");
    conn.disconnect().await.unwrap();
}

#[tokio::test]
async fn route_rejects_proxy_and_proxy_command_together() {
    let (_dir, kh_path) = temp_known_hosts();
    let route = Route {
        target: Endpoint::new("example.invalid", 22),
        jumps: Vec::new(),
        proxy: Some(ProxyConfig {
            kind: ProxyKind::Socks5,
            host: "127.0.0.1".into(),
            port: 1080,
            username: None,
            password: None,
        }),
        proxy_command: Some("true".into()),
    };
    let err = Connection::connect(route, options(&kh_path), Arc::new(TestPrompts::new(true)))
        .await
        .unwrap_err();
    assert!(matches!(err, lilac_ssh::SshError::InvalidRoute(_)));
}
