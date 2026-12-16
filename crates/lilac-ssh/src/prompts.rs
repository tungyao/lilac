//! Interactive callbacks for host-key confirmation, missing secrets and
//! keyboard-interactive challenges.

use async_trait::async_trait;
use zeroize::Zeroizing;

/// Result of checking a server host key against `known_hosts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyStatus {
    /// Host key matches the recorded key.
    Match {
        /// SHA256 fingerprint of the key.
        fingerprint: String,
    },
    /// Host is known, but the presented key differs from the recorded one.
    Mismatch {
        /// Fingerprint of the recorded key.
        expected: String,
        /// Fingerprint of the key presented by the server.
        actual: String,
    },
    /// Host has no recorded key of this type.
    Unknown {
        /// SHA256 fingerprint of the presented key.
        fingerprint: String,
        /// SSH key algorithm name (e.g. `ssh-ed25519`).
        key_type: String,
    },
}

/// Kind of secret requested via [`Prompts::password`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordPromptKind {
    /// Account password for SSH authentication.
    Password,
    /// Passphrase to decrypt a private key.
    KeyPassphrase,
}

/// Description of a missing secret prompt.
#[derive(Clone, Debug)]
pub struct PasswordPrompt {
    /// What kind of secret is needed.
    pub kind: PasswordPromptKind,
    /// Target host.
    pub host: String,
    /// Target port.
    pub port: u16,
    /// User name.
    pub username: String,
    /// Prompt text (e.g. the server's keyboard-interactive prompt).
    pub message: String,
}

/// One keyboard-interactive question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyboardInteractiveQuestion {
    /// Prompt text from the server.
    pub prompt: String,
    /// Whether the response is echoed back to the terminal.
    pub echo: bool,
}

/// Batch of keyboard-interactive questions from the server.
#[derive(Clone, Debug)]
pub struct KeyboardInteractivePrompt {
    /// Target host.
    pub host: String,
    /// Target port.
    pub port: u16,
    /// User name.
    pub username: String,
    /// Challenge name.
    pub name: String,
    /// Challenge instructions.
    pub instructions: String,
    /// Individual questions; return one response per question, in order.
    pub questions: Vec<KeyboardInteractiveQuestion>,
}

/// Async UI callbacks used during connection and authentication.
///
/// Implementations must not log or persist returned secrets unless the user
/// explicitly asked to remember them. The trait is object-safe and works on
/// any async runtime.
#[async_trait]
pub trait Prompts: Send + Sync {
    /// Ask the user to confirm an unknown or changed host key.
    async fn confirm_host_key(
        &self,
        host: &str,
        port: u16,
        status: &HostKeyStatus,
    ) -> anyhow::Result<bool>;

    /// Ask for a missing password or private-key passphrase.
    async fn password(&self, prompt: &PasswordPrompt) -> anyhow::Result<Option<Zeroizing<String>>>;

    /// Ask the user to answer keyboard-interactive questions.
    async fn keyboard_interactive(
        &self,
        prompt: &KeyboardInteractivePrompt,
    ) -> anyhow::Result<Vec<String>>;
}

/// A [`Prompts`] implementation that denies host keys and provides no secrets.
///
/// Useful for tests and headless callers that do not support interaction.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPrompts;

#[async_trait]
impl Prompts for NoPrompts {
    async fn confirm_host_key(
        &self,
        _host: &str,
        _port: u16,
        _status: &HostKeyStatus,
    ) -> anyhow::Result<bool> {
        Ok(false)
    }

    async fn password(
        &self,
        _prompt: &PasswordPrompt,
    ) -> anyhow::Result<Option<Zeroizing<String>>> {
        Ok(None)
    }

    async fn keyboard_interactive(
        &self,
        prompt: &KeyboardInteractivePrompt,
    ) -> anyhow::Result<Vec<String>> {
        Ok(vec![String::new(); prompt.questions.len()])
    }
}
