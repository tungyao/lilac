//! Authentication method types, key parsing helpers and the authentication
//! state machine (none / publickey / password / keyboard-interactive+TOTP /
//! SSH agent).

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{Result, SshError};
use crate::known_hosts::fingerprint_public_key;
use crate::log::{LogEvent, LogSink};
use crate::prompts::{
    KeyboardInteractivePrompt, KeyboardInteractiveQuestion, PasswordPrompt, PasswordPromptKind,
    Prompts,
};
use crate::totp::TotpConfig;

/// A configured authentication method.
///
/// `Debug` never reveals passwords, passphrases, key material or TOTP secrets.
#[derive(Clone)]
#[allow(clippy::large_enum_variant)] // public contract keeps PrivateKey inline
pub enum AuthMethod {
    /// Attempt the `none` method.
    None,
    /// Password authentication. `authenticate` prefers keyboard-interactive
    /// auto-answer first and falls back to the `password` method.
    Password(Zeroizing<String>),
    /// Public key authentication. If `key` is still encrypted, `passphrase` is
    /// used to decrypt it; otherwise the user is prompted.
    PrivateKey {
        /// Private key (OpenSSH / PEM / PPK, parsed via [`parse_private_key`]).
        key: russh::keys::PrivateKey,
        /// Optional passphrase for an encrypted private key.
        passphrase: Option<Zeroizing<String>>,
    },
    /// SSH agent authentication (Unix `SSH_AUTH_SOCK`, Windows OpenSSH agent
    /// named pipe or Pageant).
    Agent,
    /// Keyboard-interactive authentication with optional auto-answers for
    /// password prompts and TOTP prompts matched by text.
    KeyboardInteractive {
        /// Password used to auto-answer password prompts (prompted from UI if
        /// `None`).
        password: Option<Zeroizing<String>>,
        /// TOTP configuration used to auto-answer one-time-code prompts.
        totp: Option<TotpConfig>,
    },
}

impl fmt::Debug for AuthMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthMethod::None => f.write_str("None"),
            AuthMethod::Password(_) => f.write_str("Password(<redacted>)"),
            AuthMethod::PrivateKey { passphrase, .. } => f
                .debug_struct("PrivateKey")
                .field("key", &"<redacted>")
                .field("passphrase", &passphrase.as_ref().map(|_| "<redacted>"))
                .finish(),
            AuthMethod::Agent => f.write_str("Agent"),
            AuthMethod::KeyboardInteractive { password, totp } => f
                .debug_struct("KeyboardInteractive")
                .field("password", &password.as_ref().map(|_| "<redacted>"))
                .field("totp", &totp.as_ref().map(|t| format!("{t:?}")))
                .finish(),
        }
    }
}

/// Canonical name of an attempted authentication method.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethodKind {
    /// `none`
    None,
    /// `password`
    Password,
    /// `publickey`
    PublicKey,
    /// `agent` (publickey signed via SSH agent)
    Agent,
    /// `keyboard-interactive`
    KeyboardInteractive,
}

impl AuthMethodKind {
    /// Protocol / log name.
    pub fn as_str(&self) -> &'static str {
        match self {
            AuthMethodKind::None => "none",
            AuthMethodKind::Password => "password",
            AuthMethodKind::PublicKey => "publickey",
            AuthMethodKind::Agent => "agent",
            AuthMethodKind::KeyboardInteractive => "keyboard-interactive",
        }
    }
}

impl fmt::Display for AuthMethodKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Result of one authentication attempt (contains no secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthAttempt {
    /// Method attempted.
    pub method: AuthMethodKind,
    /// Whether this attempt succeeded.
    pub success: bool,
    /// Optional non-secret detail (key fingerprint, remaining methods, ...).
    pub detail: Option<String>,
}

/// Final result of [`crate::Connection::authenticate`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthOutcome {
    /// Whether authentication succeeded.
    pub success: bool,
    /// Effective method on success.
    pub method: Option<AuthMethodKind>,
    /// All attempted methods in order.
    pub attempts: Vec<AuthAttempt>,
    /// Methods suggested by the server on the last failure.
    pub remaining_methods: Vec<String>,
}

impl AuthOutcome {
    /// Whether authentication succeeded.
    pub fn is_success(&self) -> bool {
        self.success
    }
}

/// Parse a private key from text in OpenSSH, PEM (PKCS#1/PKCS#8/EC) or PuTTY
/// PPK (v2/v3) format, decrypting with `passphrase` when necessary.
pub fn parse_private_key(text: &str, passphrase: Option<&str>) -> Result<russh::keys::PrivateKey> {
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return Err(SshError::Key("private key is empty".into()));
    }
    if trimmed.starts_with("PuTTY-User-Key-File-") {
        let encrypted = trimmed
            .lines()
            .find_map(|line| line.strip_prefix("Encryption:"))
            .map(|value| !value.trim().eq_ignore_ascii_case("none"))
            .unwrap_or(true);
        if encrypted && passphrase.is_none() {
            return Err(SshError::PassphraseRequired);
        }
        return russh::keys::PrivateKey::from_ppk(text, passphrase.map(str::to_owned)).map_err(
            |e| {
                if encrypted && passphrase.is_some() {
                    SshError::InvalidPassphrase
                } else {
                    SshError::Key(format!("failed to parse PuTTY key: {e}"))
                }
            },
        );
    }
    let looks_encrypted = is_encrypted_pem(text);
    if looks_encrypted && passphrase.is_none() {
        return Err(SshError::PassphraseRequired);
    }
    match russh::keys::decode_secret_key(text, passphrase) {
        Ok(key) => Ok(key),
        Err(russh::keys::Error::KeyIsEncrypted) => Err(SshError::PassphraseRequired),
        Err(e) => {
            if passphrase.is_some() && looks_encrypted {
                Err(SshError::InvalidPassphrase)
            } else {
                Err(SshError::Key(e.to_string()))
            }
        }
    }
}

fn is_encrypted_pem(text: &str) -> bool {
    text.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----")
        || text.contains("Proc-Type: 4,ENCRYPTED")
        || text.contains("DEK-Info:")
        || russh::keys::PrivateKey::from_openssh(text)
            .map(|key| key.is_encrypted())
            .unwrap_or(false)
}

/// Load a private key from a file in OpenSSH, PEM or PPK format.
pub fn load_private_key(path: &Path, passphrase: Option<&str>) -> Result<russh::keys::PrivateKey> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        SshError::Key(format!(
            "failed to read private key {}: {e}",
            path.display()
        ))
    })?;
    let text = Zeroizing::new(text);
    parse_private_key(&text, passphrase)
}

/// Load a private key from a file, prompting for a passphrase via `prompts`
/// when the key is encrypted.
pub async fn load_private_key_with_prompt(
    path: &Path,
    host: &str,
    port: u16,
    username: &str,
    prompts: &dyn Prompts,
) -> Result<russh::keys::PrivateKey> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        SshError::Key(format!(
            "failed to read private key {}: {e}",
            path.display()
        ))
    })?;
    let text = Zeroizing::new(text);
    match parse_private_key(&text, None) {
        Ok(key) => Ok(key),
        Err(SshError::PassphraseRequired) => {
            let prompt = PasswordPrompt {
                kind: PasswordPromptKind::KeyPassphrase,
                host: host.to_string(),
                port,
                username: username.to_string(),
                message: format!("Enter passphrase for private key {}", path.display()),
            };
            let secret = prompts
                .password(&prompt)
                .await
                .map_err(|e| SshError::Prompt(e.to_string()))?
                .ok_or(SshError::PassphraseRequired)?;
            parse_private_key(&text, Some(secret.as_str()))
        }
        Err(e) => Err(e),
    }
}

fn log_attempt_start(log: &LogSink, host: &str, port: u16, username: &str, kind: AuthMethodKind) {
    log.push(LogEvent::AuthAttempt {
        host: host.to_string(),
        port,
        username: username.to_string(),
        method: kind.as_str().to_string(),
    });
}

fn log_attempt_result(
    log: &LogSink,
    host: &str,
    port: u16,
    username: &str,
    kind: AuthMethodKind,
    success: bool,
    detail: Option<String>,
) {
    log.push(LogEvent::AuthResult {
        host: host.to_string(),
        port,
        username: username.to_string(),
        method: kind.as_str().to_string(),
        success,
        detail,
    });
}

fn method_kind_name(kind: russh::MethodKind) -> String {
    match kind {
        russh::MethodKind::None => "none",
        russh::MethodKind::Password => "password",
        russh::MethodKind::PublicKey => "publickey",
        russh::MethodKind::HostBased => "hostbased",
        russh::MethodKind::KeyboardInteractive => "keyboard-interactive",
        russh::MethodKind::GssapiWithMic => "gssapi-with-mic",
    }
    .to_string()
}

fn remaining_methods(set: &russh::MethodSet) -> Vec<String> {
    set.iter().map(|kind| method_kind_name(*kind)).collect()
}

fn detail_with_remaining(remaining: &[String]) -> Option<String> {
    if remaining.is_empty() {
        None
    } else {
        Some(format!("server suggests: {}", remaining.join(",")))
    }
}

enum KbdOutcome {
    Success,
    Failure { remaining: Vec<String> },
}

fn looks_like_totp(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    const KEYS: &[&str] = &[
        "totp",
        "otp",
        "one-time",
        "one time",
        "verification code",
        "authenticator",
        "2fa",
        "two-factor",
        "two factor",
        "mfa",
        "verification",
        "动态码",
        "动态口令",
        "验证码",
        "令牌",
    ];
    KEYS.iter().any(|k| lower.contains(k)) || prompt.contains("验证码") || prompt.contains("动态")
}

fn looks_like_password(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    lower.contains("password")
        || lower.contains("passphrase")
        || lower.contains("pin")
        || prompt.contains("密码")
        || prompt.contains("口令")
        || prompt.contains("パスワード")
}

fn is_empty_prompt_question(prompt: &str, echo: bool) -> bool {
    prompt.trim().is_empty() && !echo
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuestionKind {
    Empty,
    Totp,
    Password,
    Other,
}

fn classify_question(prompt: &str, echo: bool) -> QuestionKind {
    if is_empty_prompt_question(prompt, echo) {
        QuestionKind::Empty
    } else if looks_like_totp(prompt) {
        QuestionKind::Totp
    } else if !echo || looks_like_password(prompt) {
        QuestionKind::Password
    } else {
        QuestionKind::Other
    }
}

#[allow(clippy::too_many_arguments)]
async fn keyboard_interactive_attempt<H: russh::client::Handler>(
    handle: &mut russh::client::Handle<H>,
    host: &str,
    port: u16,
    username: &str,
    password: Option<&Zeroizing<String>>,
    totp: Option<&TotpConfig>,
    prompts: &Arc<dyn Prompts>,
    allow_ui_prompts: bool,
) -> Result<KbdOutcome> {
    let mut cached_password: Option<Zeroizing<String>> = password.cloned();
    let mut response = handle
        .authenticate_keyboard_interactive_start(username, None::<String>)
        .await?;
    let mut rounds = 0usize;
    loop {
        match response {
            russh::client::KeyboardInteractiveAuthResponse::Success => {
                return Ok(KbdOutcome::Success);
            }
            russh::client::KeyboardInteractiveAuthResponse::Failure {
                remaining_methods: remaining,
                ..
            } => {
                return Ok(KbdOutcome::Failure {
                    remaining: remaining_methods(&remaining),
                });
            }
            russh::client::KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts: questions,
            } => {
                rounds += 1;
                if rounds > 25 {
                    return Err(SshError::Prompt(
                        "too many keyboard-interactive rounds".into(),
                    ));
                }
                let kinds: Vec<QuestionKind> = questions
                    .iter()
                    .map(|q| classify_question(&q.prompt, q.echo))
                    .collect();
                let can_auto = |kind: QuestionKind| match kind {
                    QuestionKind::Empty => true,
                    QuestionKind::Totp => totp.is_some(),
                    QuestionKind::Password => cached_password.is_some(),
                    QuestionKind::Other => !allow_ui_prompts,
                };
                let all_auto = kinds.iter().all(|k| can_auto(*k));
                let mut responses: Vec<String> = Vec::with_capacity(questions.len());
                if all_auto {
                    for kind in &kinds {
                        let answer = match kind {
                            QuestionKind::Empty => String::new(),
                            QuestionKind::Totp => {
                                if let Some(cfg) = totp {
                                    cfg.generate_now()?
                                } else {
                                    // Only reached when !allow_ui_prompts (fallback).
                                    cached_password
                                        .as_ref()
                                        .map(|p| p.as_str().to_owned())
                                        .unwrap_or_default()
                                }
                            }
                            QuestionKind::Password => cached_password
                                .as_ref()
                                .map(|p| p.as_str().to_owned())
                                .unwrap_or_default(),
                            QuestionKind::Other => {
                                if !allow_ui_prompts {
                                    cached_password
                                        .as_ref()
                                        .map(|p| p.as_str().to_owned())
                                        .unwrap_or_default()
                                } else {
                                    String::new()
                                }
                            }
                        };
                        responses.push(answer);
                    }
                } else if allow_ui_prompts {
                    let needs_totp_ui = kinds.contains(&QuestionKind::Totp) && totp.is_none();
                    let needs_other_ui = kinds.contains(&QuestionKind::Other);
                    let needs_password_ui =
                        kinds.contains(&QuestionKind::Password) && cached_password.is_none();
                    if needs_password_ui && !needs_totp_ui && !needs_other_ui {
                        // Every unknown prompt is a password prompt: ask the
                        // dedicated password callback once.
                        let first_prompt = questions
                            .iter()
                            .zip(kinds.iter())
                            .find(|(_, k)| **k == QuestionKind::Password)
                            .map(|(q, _)| q.prompt.clone())
                            .unwrap_or_default();
                        let prompt = PasswordPrompt {
                            kind: PasswordPromptKind::Password,
                            host: host.to_string(),
                            port,
                            username: username.to_string(),
                            message: first_prompt,
                        };
                        let answer = prompts
                            .password(&prompt)
                            .await
                            .map_err(|e| SshError::Prompt(e.to_string()))?
                            .ok_or_else(|| {
                                SshError::Prompt("password prompt was cancelled".into())
                            })?;
                        cached_password = Some(answer);
                        for kind in &kinds {
                            let answer = match kind {
                                QuestionKind::Empty => String::new(),
                                QuestionKind::Totp => {
                                    if let Some(cfg) = totp {
                                        cfg.generate_now()?
                                    } else {
                                        cached_password
                                            .as_ref()
                                            .map(|p| p.as_str().to_owned())
                                            .unwrap_or_default()
                                    }
                                }
                                QuestionKind::Password => cached_password
                                    .as_ref()
                                    .map(|p| p.as_str().to_owned())
                                    .unwrap_or_default(),
                                QuestionKind::Other => cached_password
                                    .as_ref()
                                    .map(|p| p.as_str().to_owned())
                                    .unwrap_or_default(),
                            };
                            responses.push(answer);
                        }
                    } else {
                        // Mixed challenge: hand the complete prompt to the UI.
                        let prompt = KeyboardInteractivePrompt {
                            host: host.to_string(),
                            port,
                            username: username.to_string(),
                            name,
                            instructions,
                            questions: questions
                                .iter()
                                .map(|q| KeyboardInteractiveQuestion {
                                    prompt: q.prompt.clone(),
                                    echo: q.echo,
                                })
                                .collect(),
                        };
                        responses = prompts
                            .keyboard_interactive(&prompt)
                            .await
                            .map_err(|e| SshError::Prompt(e.to_string()))?;
                        if responses.len() != questions.len() {
                            return Err(SshError::Prompt(format!(
                                "keyboard-interactive expected {} responses, got {}",
                                questions.len(),
                                responses.len()
                            )));
                        }
                    }
                } else {
                    // Auto-answer attempted without UI: fill with password or empty.
                    for kind in &kinds {
                        let answer = match kind {
                            QuestionKind::Empty => String::new(),
                            QuestionKind::Totp => {
                                if let Some(cfg) = totp {
                                    cfg.generate_now()?
                                } else {
                                    cached_password
                                        .as_ref()
                                        .map(|p| p.as_str().to_owned())
                                        .unwrap_or_default()
                                }
                            }
                            _ => cached_password
                                .as_ref()
                                .map(|p| p.as_str().to_owned())
                                .unwrap_or_default(),
                        };
                        responses.push(answer);
                    }
                }
                let next = handle
                    .authenticate_keyboard_interactive_respond(responses.clone())
                    .await;
                for response in &mut responses {
                    response.zeroize();
                }
                response = next?;
            }
        }
    }
}

/// Authenticate an open russh handle, trying `methods` in order.
///
/// For [`AuthMethod::Password`], keyboard-interactive with password
/// auto-answer is attempted first and `password` is used as fallback.
pub(crate) async fn authenticate_handle<H: russh::client::Handler>(
    handle: &mut russh::client::Handle<H>,
    host: &str,
    port: u16,
    username: &str,
    methods: &[AuthMethod],
    prompts: &Arc<dyn Prompts>,
    log: &LogSink,
) -> Result<AuthOutcome> {
    let mut attempts: Vec<AuthAttempt> = Vec::new();
    let mut last_remaining: Vec<String> = Vec::new();

    for method in methods {
        match method {
            AuthMethod::None => {
                log_attempt_start(log, host, port, username, AuthMethodKind::None);
                let res = handle.authenticate_none(username).await?;
                if res.success() {
                    log_attempt_result(log, host, port, username, AuthMethodKind::None, true, None);
                    attempts.push(AuthAttempt {
                        method: AuthMethodKind::None,
                        success: true,
                        detail: None,
                    });
                    return Ok(AuthOutcome {
                        success: true,
                        method: Some(AuthMethodKind::None),
                        attempts,
                        remaining_methods: Vec::new(),
                    });
                }
                let remaining = match res {
                    russh::client::AuthResult::Failure {
                        remaining_methods: set,
                        ..
                    } => remaining_methods(&set),
                    russh::client::AuthResult::Success => Vec::new(),
                };
                let detail = detail_with_remaining(&remaining);
                log_attempt_result(
                    log,
                    host,
                    port,
                    username,
                    AuthMethodKind::None,
                    false,
                    detail.clone(),
                );
                attempts.push(AuthAttempt {
                    method: AuthMethodKind::None,
                    success: false,
                    detail,
                });
                last_remaining = remaining;
            }
            AuthMethod::Password(password) => {
                // Prefer keyboard-interactive (many bastions only offer it),
                // auto-answering password prompts, without invoking UI prompts.
                log_attempt_start(
                    log,
                    host,
                    port,
                    username,
                    AuthMethodKind::KeyboardInteractive,
                );
                let kbd = keyboard_interactive_attempt(
                    handle,
                    host,
                    port,
                    username,
                    Some(password),
                    None,
                    prompts,
                    false,
                )
                .await?;
                match kbd {
                    KbdOutcome::Success => {
                        log_attempt_result(
                            log,
                            host,
                            port,
                            username,
                            AuthMethodKind::KeyboardInteractive,
                            true,
                            Some("auto-answered with password".into()),
                        );
                        attempts.push(AuthAttempt {
                            method: AuthMethodKind::KeyboardInteractive,
                            success: true,
                            detail: Some("auto-answered with password".into()),
                        });
                        return Ok(AuthOutcome {
                            success: true,
                            method: Some(AuthMethodKind::KeyboardInteractive),
                            attempts,
                            remaining_methods: Vec::new(),
                        });
                    }
                    KbdOutcome::Failure { remaining } => {
                        let detail = detail_with_remaining(&remaining);
                        log_attempt_result(
                            log,
                            host,
                            port,
                            username,
                            AuthMethodKind::KeyboardInteractive,
                            false,
                            detail.clone(),
                        );
                        attempts.push(AuthAttempt {
                            method: AuthMethodKind::KeyboardInteractive,
                            success: false,
                            detail,
                        });
                    }
                }
                // Fall back to the plain password method.
                log_attempt_start(log, host, port, username, AuthMethodKind::Password);
                let res = handle
                    .authenticate_password(username, password.as_str().to_owned())
                    .await?;
                if res.success() {
                    log_attempt_result(
                        log,
                        host,
                        port,
                        username,
                        AuthMethodKind::Password,
                        true,
                        None,
                    );
                    attempts.push(AuthAttempt {
                        method: AuthMethodKind::Password,
                        success: true,
                        detail: None,
                    });
                    return Ok(AuthOutcome {
                        success: true,
                        method: Some(AuthMethodKind::Password),
                        attempts,
                        remaining_methods: Vec::new(),
                    });
                }
                let remaining = match res {
                    russh::client::AuthResult::Failure {
                        remaining_methods: set,
                        ..
                    } => remaining_methods(&set),
                    russh::client::AuthResult::Success => Vec::new(),
                };
                let detail = detail_with_remaining(&remaining);
                log_attempt_result(
                    log,
                    host,
                    port,
                    username,
                    AuthMethodKind::Password,
                    false,
                    detail.clone(),
                );
                attempts.push(AuthAttempt {
                    method: AuthMethodKind::Password,
                    success: false,
                    detail,
                });
                last_remaining = remaining;
            }
            AuthMethod::PrivateKey { key, passphrase } => {
                log_attempt_start(log, host, port, username, AuthMethodKind::PublicKey);
                let key = if key.is_encrypted() {
                    let pass = match passphrase {
                        Some(pass) => pass.clone(),
                        None => {
                            let prompt = PasswordPrompt {
                                kind: PasswordPromptKind::KeyPassphrase,
                                host: host.to_string(),
                                port,
                                username: username.to_string(),
                                message: "Enter private key passphrase".to_string(),
                            };
                            prompts
                                .password(&prompt)
                                .await
                                .map_err(|e| SshError::Prompt(e.to_string()))?
                                .ok_or(SshError::PassphraseRequired)?
                        }
                    };
                    key.decrypt(pass.as_bytes())
                        .map_err(|_| SshError::InvalidPassphrase)?
                } else {
                    key.clone()
                };
                let key_type = key.algorithm().as_str().to_string();
                let fingerprint = fingerprint_public_key(key.public_key());
                let rsa_hash = if key.algorithm().is_rsa() {
                    handle.best_supported_rsa_hash().await?.flatten()
                } else {
                    None
                };
                let key_with_hash =
                    russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key.clone()), rsa_hash);
                let res = handle
                    .authenticate_publickey(username, key_with_hash)
                    .await?;
                let detail = Some(format!("{key_type} {fingerprint}"));
                if res.success() {
                    log_attempt_result(
                        log,
                        host,
                        port,
                        username,
                        AuthMethodKind::PublicKey,
                        true,
                        detail.clone(),
                    );
                    attempts.push(AuthAttempt {
                        method: AuthMethodKind::PublicKey,
                        success: true,
                        detail,
                    });
                    return Ok(AuthOutcome {
                        success: true,
                        method: Some(AuthMethodKind::PublicKey),
                        attempts,
                        remaining_methods: Vec::new(),
                    });
                }
                let remaining = match res {
                    russh::client::AuthResult::Failure {
                        remaining_methods: set,
                        ..
                    } => remaining_methods(&set),
                    russh::client::AuthResult::Success => Vec::new(),
                };
                let fail_detail = match (detail, detail_with_remaining(&remaining)) {
                    (Some(a), Some(b)) => Some(format!("{a}; {b}")),
                    (Some(a), None) => Some(a),
                    (None, b) => b,
                };
                log_attempt_result(
                    log,
                    host,
                    port,
                    username,
                    AuthMethodKind::PublicKey,
                    false,
                    fail_detail.clone(),
                );
                attempts.push(AuthAttempt {
                    method: AuthMethodKind::PublicKey,
                    success: false,
                    detail: fail_detail,
                });
                last_remaining = remaining;
            }
            AuthMethod::Agent => {
                log_attempt_start(log, host, port, username, AuthMethodKind::Agent);
                match agent_auth(handle, host, port, username, log, &mut attempts).await? {
                    Some(()) => {
                        return Ok(AuthOutcome {
                            success: true,
                            method: Some(AuthMethodKind::Agent),
                            attempts,
                            remaining_methods: Vec::new(),
                        });
                    }
                    None => {
                        last_remaining = attempts
                            .last()
                            .and_then(|a| a.detail.clone())
                            .map(|d| vec![d])
                            .unwrap_or_default();
                    }
                }
            }
            AuthMethod::KeyboardInteractive { password, totp } => {
                log_attempt_start(
                    log,
                    host,
                    port,
                    username,
                    AuthMethodKind::KeyboardInteractive,
                );
                let kbd = keyboard_interactive_attempt(
                    handle,
                    host,
                    port,
                    username,
                    password.as_ref(),
                    totp.as_ref(),
                    prompts,
                    true,
                )
                .await?;
                match kbd {
                    KbdOutcome::Success => {
                        log_attempt_result(
                            log,
                            host,
                            port,
                            username,
                            AuthMethodKind::KeyboardInteractive,
                            true,
                            None,
                        );
                        attempts.push(AuthAttempt {
                            method: AuthMethodKind::KeyboardInteractive,
                            success: true,
                            detail: None,
                        });
                        return Ok(AuthOutcome {
                            success: true,
                            method: Some(AuthMethodKind::KeyboardInteractive),
                            attempts,
                            remaining_methods: Vec::new(),
                        });
                    }
                    KbdOutcome::Failure { remaining } => {
                        let detail = detail_with_remaining(&remaining);
                        log_attempt_result(
                            log,
                            host,
                            port,
                            username,
                            AuthMethodKind::KeyboardInteractive,
                            false,
                            detail.clone(),
                        );
                        attempts.push(AuthAttempt {
                            method: AuthMethodKind::KeyboardInteractive,
                            success: false,
                            detail,
                        });
                        last_remaining = remaining;
                    }
                }
            }
        }
    }
    Ok(AuthOutcome {
        success: false,
        method: None,
        attempts,
        remaining_methods: last_remaining,
    })
}

type BoxAgent = russh::keys::agent::client::AgentClient<
    Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin + 'static>,
>;

#[cfg(unix)]
async fn connect_agent() -> std::result::Result<BoxAgent, String> {
    use russh::keys::agent::client::AgentClient;
    match AgentClient::connect_env().await {
        Ok(client) => Ok(client.dynamic()),
        Err(e) => Err(format!(
            "failed to connect to SSH agent via SSH_AUTH_SOCK: {e}"
        )),
    }
}

#[cfg(windows)]
async fn connect_agent() -> std::result::Result<BoxAgent, String> {
    use russh::keys::agent::client::AgentClient;
    match AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
        Ok(client) => Ok(client.dynamic()),
        Err(pipe_err) => match AgentClient::connect_pageant().await {
            Ok(client) => Ok(client.dynamic()),
            Err(pageant_err) => Err(format!(
                "Windows OpenSSH agent pipe unavailable ({pipe_err}); Pageant unavailable ({pageant_err})"
            )),
        },
    }
}

#[cfg(not(any(unix, windows)))]
async fn connect_agent() -> std::result::Result<BoxAgent, String> {
    Err("SSH agent authentication is not supported on this platform".to_string())
}

async fn agent_auth<H: russh::client::Handler>(
    handle: &mut russh::client::Handle<H>,
    host: &str,
    port: u16,
    username: &str,
    log: &LogSink,
    attempts: &mut Vec<AuthAttempt>,
) -> Result<Option<()>> {
    let mut agent = match connect_agent().await {
        Ok(agent) => agent,
        Err(message) => {
            log_attempt_result(
                log,
                host,
                port,
                username,
                AuthMethodKind::Agent,
                false,
                Some(message.clone()),
            );
            attempts.push(AuthAttempt {
                method: AuthMethodKind::Agent,
                success: false,
                detail: Some(message),
            });
            return Ok(None);
        }
    };
    if let Some(binding) = handle.agent_session_binding().cloned() {
        // Older agents do not support session-bind; ignore its failure.
        let _ = agent.bind_session(&binding, false).await;
    }
    let identities = match agent.request_identities().await {
        Ok(identities) => identities,
        Err(e) => {
            let message = format!("agent request_identities failed: {e}");
            log_attempt_result(
                log,
                host,
                port,
                username,
                AuthMethodKind::Agent,
                false,
                Some(message.clone()),
            );
            attempts.push(AuthAttempt {
                method: AuthMethodKind::Agent,
                success: false,
                detail: Some(message),
            });
            return Ok(None);
        }
    };
    if identities.is_empty() {
        let message = "agent has no identities".to_string();
        log_attempt_result(
            log,
            host,
            port,
            username,
            AuthMethodKind::Agent,
            false,
            Some(message.clone()),
        );
        attempts.push(AuthAttempt {
            method: AuthMethodKind::Agent,
            success: false,
            detail: Some(message),
        });
        return Ok(None);
    }
    let rsa_hash = handle.best_supported_rsa_hash().await?.flatten();
    for identity in &identities {
        let public_key = identity.public_key().into_owned();
        let key_type = public_key.algorithm().as_str().to_string();
        let fingerprint = fingerprint_public_key(&public_key);
        let label = format!(
            "{key_type} {fingerprint}{}",
            if identity.comment().is_empty() {
                String::new()
            } else {
                format!(" ({})", identity.comment())
            }
        );
        let result: std::result::Result<russh::client::AuthResult, String> = match identity {
            russh::keys::agent::AgentIdentity::PublicKey { key, .. } => {
                let hash_alg = if key.algorithm().is_rsa() {
                    rsa_hash
                } else {
                    None
                };
                handle
                    .authenticate_publickey_with(username, key.clone(), hash_alg, &mut agent)
                    .await
                    .map_err(|e| e.to_string())
            }
            russh::keys::agent::AgentIdentity::Certificate { certificate, .. } => {
                let hash_alg = if certificate.algorithm().is_rsa() {
                    rsa_hash
                } else {
                    None
                };
                handle
                    .authenticate_certificate_with(
                        username,
                        certificate.clone(),
                        hash_alg,
                        &mut agent,
                    )
                    .await
                    .map_err(|e| e.to_string())
            }
        };
        match result {
            Ok(res) if res.success() => {
                let detail = Some(label);
                log_attempt_result(
                    log,
                    host,
                    port,
                    username,
                    AuthMethodKind::Agent,
                    true,
                    detail.clone(),
                );
                attempts.push(AuthAttempt {
                    method: AuthMethodKind::Agent,
                    success: true,
                    detail,
                });
                return Ok(Some(()));
            }
            Ok(res) => {
                let remaining = match res {
                    russh::client::AuthResult::Failure {
                        remaining_methods: set,
                        ..
                    } => remaining_methods(&set),
                    russh::client::AuthResult::Success => Vec::new(),
                };
                let detail = match detail_with_remaining(&remaining) {
                    Some(rem) => format!("{label}; {rem}"),
                    None => label,
                };
                log_attempt_result(
                    log,
                    host,
                    port,
                    username,
                    AuthMethodKind::Agent,
                    false,
                    Some(detail.clone()),
                );
                attempts.push(AuthAttempt {
                    method: AuthMethodKind::Agent,
                    success: false,
                    detail: Some(detail),
                });
            }
            Err(e) => {
                let detail = format!("{label}; {e}");
                log_attempt_result(
                    log,
                    host,
                    port,
                    username,
                    AuthMethodKind::Agent,
                    false,
                    Some(detail.clone()),
                );
                attempts.push(AuthAttempt {
                    method: AuthMethodKind::Agent,
                    success: false,
                    detail: Some(detail),
                });
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_secrets() {
        let method = AuthMethod::Password(Zeroizing::new("pw-secret".into()));
        let text = format!("{method:?}");
        assert!(!text.contains("pw-secret"));
        assert!(text.contains("redacted"));

        let totp = TotpConfig::sha1("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap();
        let method = AuthMethod::KeyboardInteractive {
            password: Some(Zeroizing::new("pw-secret".into())),
            totp: Some(totp),
        };
        let text = format!("{method:?}");
        assert!(!text.contains("pw-secret"));
        assert!(!text.contains("GEZDGNBV"));
    }

    #[test]
    fn parse_unencrypted_openssh_key() {
        let key =
            russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)
                .unwrap();
        let pem = key
            .to_openssh(russh::keys::ssh_key::LineEnding::LF)
            .unwrap();
        let parsed = parse_private_key(&pem, None).unwrap();
        assert_eq!(parsed.public_key().key_data(), key.public_key().key_data());
    }

    #[test]
    fn parse_encrypted_openssh_key_requires_passphrase() {
        let key =
            russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)
                .unwrap();
        let encrypted = key.encrypt(&mut rand::rng(), "correct horse").unwrap();
        let pem = encrypted
            .to_openssh(russh::keys::ssh_key::LineEnding::LF)
            .unwrap();
        assert!(matches!(
            parse_private_key(&pem, None),
            Err(SshError::PassphraseRequired)
        ));
        let decrypted = parse_private_key(&pem, Some("correct horse")).unwrap();
        assert_eq!(
            decrypted.public_key().key_data(),
            key.public_key().key_data()
        );
        assert!(parse_private_key(&pem, Some("wrong")).is_err());
    }

    #[test]
    fn parse_encrypted_private_key_with_public_encryption_api() {
        // PKCS#8 encrypted PEM round-trip using russh format helpers.
        let key =
            russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)
                .unwrap();
        let mut out = Vec::new();
        russh::keys::encode_pkcs8_pem_encrypted(&key, b"pass123", 100, &mut out).unwrap();
        let pem = String::from_utf8(out).unwrap();
        assert!(matches!(
            parse_private_key(&pem, None),
            Err(SshError::PassphraseRequired)
        ));
        let parsed = parse_private_key(&pem, Some("pass123")).unwrap();
        assert_eq!(parsed.public_key().key_data(), key.public_key().key_data());
        assert!(parse_private_key(&pem, Some("nope")).is_err());
    }

    #[test]
    fn prompt_classification() {
        assert!(looks_like_totp("One-time password:"));
        assert!(looks_like_totp("Verification code:"));
        assert!(looks_like_totp("请输入验证码"));
        assert!(!looks_like_totp("Password:"));
        assert!(looks_like_password("Password:"));
        assert!(looks_like_password("请输入密码"));
        assert!(!looks_like_password("Username:"));
        assert_eq!(classify_question("", false), QuestionKind::Empty);
        assert_eq!(
            classify_question("Password:", false),
            QuestionKind::Password
        );
        assert_eq!(classify_question("Token:", false), QuestionKind::Password);
        assert_eq!(
            classify_question("One-time password:", false),
            QuestionKind::Totp
        );
        assert_eq!(
            classify_question("Favorite color:", true),
            QuestionKind::Other
        );
    }
}
