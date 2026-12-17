//! `lilac-mem` — user-mode memory hardening for Lilac.
//!
//! * [`DynamicSecret`]: encrypted, sharded, guard-paged, page-locked secret
//!   storage that relocates and rotates its pages automatically.
//! * [`harden_process`]: disable core dumps and mark the process non-dumpable
//!   (Linux) / suppress crash dialogs (Windows).
//!
//! This crate is the user-mode layer. Kernel-assisted handle stripping,
//! page-table/EPT hiding and kernel-side memory integrity checks are a
//! separate future component; see `docs/security.md`.

mod page;
mod process;
mod secret;

pub use process::{HardeningReport, harden_process};
pub use secret::{DynamicSecret, RotationPolicy, SecretError};
