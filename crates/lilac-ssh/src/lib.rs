//! `lilac-ssh` — SSH transport core for Lilac.
//!
//! Provides connection routes (direct TCP, SOCKS5 / HTTP CONNECT proxy,
//! ProxyCommand, multi-hop jump hosts), host-key verification against Lilac's
//! own OpenSSH-format `known_hosts`, ordered authentication (none, public key,
//! password, keyboard-interactive with TOTP, SSH agent), PTY shell sessions,
//! command execution, and SFTP channel opening.
//!
//! The crate is UI-agnostic and Windows-first: platform-specific agent access
//! is `cfg`-gated and no code touches `~/.ssh` unless a caller explicitly asks
//! for a path there.

#![forbid(unsafe_code)]

mod auth;
mod connection;
mod error;
mod forward;
mod known_hosts;
mod log;
mod options;
mod prompts;
mod proxy;
mod route;
mod totp;

pub use auth::{
    AuthAttempt, AuthMethod, AuthMethodKind, AuthOutcome, load_private_key,
    load_private_key_with_prompt, parse_private_key,
};
pub use connection::{Connection, ExecOutput, ShellSession};
pub use error::{ProxyError, Result, SshError};
pub use forward::{ForwardHandle, ForwardKind, ForwardSpec, start_forward};
pub use known_hosts::{KnownHosts, fingerprint_public_key};
pub use log::{ConnectionInfo, HostKeyInfo, LogEvent, LogSink, NegotiatedAlgorithms};
pub use options::{AlgorithmPreferences, ConnectOptions, default_known_hosts_path};
pub use prompts::{
    HostKeyStatus, KeyboardInteractivePrompt, KeyboardInteractiveQuestion, NoPrompts,
    PasswordPrompt, PasswordPromptKind, Prompts,
};
pub use proxy::{http_connect_handshake, proxy_handshake, socks5_handshake, spawn_proxy_command};
pub use route::{
    Endpoint, JumpHop, ProxyConfig, ProxyKind, Route, format_authority, format_known_host,
};
pub use totp::{TotpAlgorithm, TotpConfig};
