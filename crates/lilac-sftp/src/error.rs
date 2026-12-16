//! Typed error model for the SFTP client and transfer engine.

use std::io;

use russh_sftp::client::error::Error as SftpLibError;
use russh_sftp::protocol::StatusCode;
use thiserror::Error;

/// Errors returned by [`crate::SftpClient`] and [`crate::TransferManager`].
#[derive(Debug, Error)]
pub enum SftpError {
    /// SSH authentication failed. Authentication normally happens in the
    /// connection layer, but the variant is kept here so callers can present
    /// one unified error type.
    #[error("authentication failed: {0}")]
    Auth(String),

    /// Protocol-level failure (unexpected packet, malformed response, ...).
    #[error("SFTP protocol error: {0}")]
    Protocol(String),

    /// The remote server denied permission. The message includes the path when known.
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// A local or remote path does not exist.
    #[error("not found: {0}")]
    NotFound(String),

    /// The transport/session was closed or the connection was lost.
    #[error("connection lost: {0}")]
    ConnectionLost(String),

    /// The request timed out.
    #[error("operation timed out: {0}")]
    Timeout(String),

    /// A server-advertised `limits@openssh.com` limit was exceeded.
    #[error("server limit exceeded: {0}")]
    LimitExceeded(String),

    /// The remote endpoint returned an SFTP status code that has no more
    /// specific variant.
    #[error("SFTP status error ({code}): {message}")]
    Status {
        /// SFTP status code.
        code: StatusCode,
        /// Server-provided error message (and path context when available).
        message: String,
    },

    /// A non-network I/O error (typically local disk I/O).
    #[error("I/O error: {message}")]
    Io {
        /// Human-readable description including path context when available.
        message: String,
        /// Standard I/O error kind.
        kind: io::ErrorKind,
    },

    /// Invalid configuration or an invalid transfer request.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// A path exists but is not a directory where a directory is required.
    #[error("not a directory: {0}")]
    NotADirectory(String),

    /// A transfer-level failure without a more specific classification.
    #[error("transfer error: {0}")]
    Transfer(String),

    /// Reading or writing the resume journal failed.
    #[error("resume journal error: {0}")]
    Journal(String),

    /// The operation was cancelled by the caller.
    #[error("transfer cancelled")]
    Cancelled,
}

impl SftpError {
    /// Returns `true` when retrying the operation might succeed (connection
    /// loss or timeout). Permission, not-found, protocol and cancellation
    /// errors are never retried.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::ConnectionLost(_) | Self::Timeout(_))
    }

    /// Returns `true` for [`SftpError::Cancelled`].
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// Returns `true` when this error represents a missing path.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_))
            || matches!(
                self,
                Self::Status {
                    code: StatusCode::NoSuchFile,
                    ..
                }
            )
    }

    /// Returns `true` when this error represents a permission failure.
    pub fn is_permission_denied(&self) -> bool {
        matches!(self, Self::PermissionDenied(_))
            || matches!(
                self,
                Self::Status {
                    code: StatusCode::PermissionDenied,
                    ..
                }
            )
    }

    /// Returns `true` when this error represents a lost connection.
    pub fn is_connection_lost(&self) -> bool {
        matches!(self, Self::ConnectionLost(_))
    }

    /// Create an I/O error with optional path context, classifying network-ish
    /// standard I/O errors as connection loss / timeout.
    pub(crate) fn from_io(path: Option<&str>, err: io::Error) -> Self {
        let kind = err.kind();
        let raw = err.to_string();
        let message = match path {
            Some(p) if !p.is_empty() => format!("{p}: {raw}"),
            _ => raw,
        };
        match kind {
            io::ErrorKind::NotFound => Self::NotFound(message),
            io::ErrorKind::PermissionDenied => Self::PermissionDenied(message),
            io::ErrorKind::TimedOut => Self::Timeout(message),
            io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::NotConnected
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionRefused => Self::ConnectionLost(message),
            _ => Self::Io { message, kind },
        }
    }

    /// Map a `russh-sftp` client error, adding optional path context.
    pub(crate) fn from_sftp(err: SftpLibError, path: Option<&str>) -> Self {
        let with_path = |msg: &str| match path {
            Some(p) if !p.is_empty() && !msg.is_empty() => format!("{p}: {msg}"),
            Some(p) if !p.is_empty() => p.to_string(),
            _ => msg.to_string(),
        };
        match err {
            SftpLibError::Status(status) => {
                let msg = if status.error_message.is_empty() {
                    status.status_code.to_string()
                } else {
                    format!("{}: {}", status.status_code, status.error_message)
                };
                match status.status_code {
                    StatusCode::NoSuchFile => Self::NotFound(with_path(&msg)),
                    StatusCode::PermissionDenied => Self::PermissionDenied(with_path(&msg)),
                    StatusCode::ConnectionLost | StatusCode::NoConnection => {
                        Self::ConnectionLost(with_path(&msg))
                    }
                    code => Self::Status {
                        code,
                        message: with_path(&msg),
                    },
                }
            }
            SftpLibError::IO(msg) => {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("timed out") || lower.contains("timeout") {
                    Self::Timeout(with_path(&msg))
                } else if lower.contains("eof")
                    || lower.contains("closed")
                    || lower.contains("connection")
                    || lower.contains("broken pipe")
                    || lower.contains("reset")
                    || lower.contains("not connected")
                {
                    Self::ConnectionLost(with_path(&msg))
                } else {
                    Self::Io {
                        message: with_path(&msg),
                        kind: io::ErrorKind::Other,
                    }
                }
            }
            SftpLibError::Timeout => Self::Timeout(with_path("SFTP request timed out")),
            SftpLibError::Limited(msg) => Self::LimitExceeded(with_path(&msg)),
            SftpLibError::UnexpectedPacket => {
                Self::Protocol(with_path("unexpected packet from server"))
            }
            SftpLibError::UnexpectedBehavior(msg) => {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("session closed")
                    || lower.contains("sender dropped")
                    || lower.contains("eof")
                    || lower.contains("connection")
                {
                    Self::ConnectionLost(with_path(&msg))
                } else {
                    Self::Protocol(with_path(&msg))
                }
            }
        }
    }
}

impl From<io::Error> for SftpError {
    fn from(err: io::Error) -> Self {
        Self::from_io(None, err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh_sftp::protocol::Status;

    fn status(code: StatusCode, msg: &str) -> SftpLibError {
        SftpLibError::Status(Status {
            id: 1,
            status_code: code,
            error_message: msg.to_string(),
            language_tag: "en-US".to_string(),
        })
    }

    #[test]
    fn maps_status_codes_to_typed_errors() {
        let e = SftpError::from_sftp(status(StatusCode::NoSuchFile, "gone"), Some("/a"));
        assert!(e.is_not_found());
        assert!(e.to_string().contains("/a"));
        assert!(!e.is_retryable());

        let e = SftpError::from_sftp(status(StatusCode::PermissionDenied, "no"), Some("/b"));
        assert!(e.is_permission_denied());
        assert!(!e.is_retryable());

        let e = SftpError::from_sftp(status(StatusCode::ConnectionLost, "bye"), None);
        assert!(e.is_connection_lost());
        assert!(e.is_retryable());

        let e = SftpError::from_sftp(status(StatusCode::Failure, "nope"), None);
        assert!(matches!(
            e,
            SftpError::Status {
                code: StatusCode::Failure,
                ..
            }
        ));
        assert!(!e.is_retryable());
    }

    #[test]
    fn classifies_transport_and_timeout_errors() {
        let e = SftpError::from_sftp(SftpLibError::IO("connection reset by peer".into()), None);
        assert!(e.is_connection_lost() && e.is_retryable());

        let e = SftpError::from_sftp(SftpLibError::Timeout, None);
        assert!(matches!(e, SftpError::Timeout(_)) && e.is_retryable());

        let e = SftpError::from_sftp(SftpLibError::Limited("too big".into()), None);
        assert!(matches!(e, SftpError::LimitExceeded(_)));
        assert!(!e.is_retryable());

        let e = SftpError::from_sftp(
            SftpLibError::UnexpectedBehavior("session closed".into()),
            None,
        );
        assert!(e.is_connection_lost());

        let e = SftpError::from_sftp(SftpLibError::UnexpectedPacket, None);
        assert!(matches!(e, SftpError::Protocol(_)));
    }

    #[test]
    fn maps_io_kinds() {
        let e = SftpError::from(io::Error::new(io::ErrorKind::NotFound, "missing"));
        assert!(matches!(e, SftpError::NotFound(_)));
        let e = SftpError::from(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        assert!(matches!(e, SftpError::PermissionDenied(_)));
        let e = SftpError::from(io::Error::new(io::ErrorKind::TimedOut, "slow"));
        assert!(matches!(e, SftpError::Timeout(_)) && e.is_retryable());
        let e = SftpError::from(io::Error::new(io::ErrorKind::BrokenPipe, "pipe"));
        assert!(matches!(e, SftpError::ConnectionLost(_)) && e.is_retryable());
        let e = SftpError::from_io(Some("/x"), io::Error::new(io::ErrorKind::Other, "disk"));
        assert!(matches!(e, SftpError::Io { .. }));
        assert!(!e.is_retryable());
    }
}
