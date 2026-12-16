//! Lilac terminal core — a thin, GPUI-free wrapper around
//! `alacritty_terminal 0.26`.
//!
//! The crate provides:
//! - [`TerminalEngine`]: VT parsing, scrollback, resizing, event collection,
//!   visible-viewport snapshots, selection and search.
//! - Input encoding: [`KeyInput`] / [`TerminalEngine::encode_key`] (legacy
//!   xterm + Kitty keyboard protocol), [`TerminalEngine::encode_paste`]
//!   (bracketed paste), [`MouseInput`] / [`TerminalEngine::encode_mouse`]
//!   (SGR 1006 + legacy encodings), and focus reports.
//! - OSC 52 support with [`Osc52Policy::OnlyCopy`] by default (applications can
//!   write the clipboard but never read it), OSC 9 / OSC 777 notifications,
//!   title events, bell, and PTY reply bytes.
//!
//! See `docs/architecture.md` §4 for the contract.

mod engine;
mod keys;
mod termscan;
mod types;

pub use engine::TerminalEngine;
pub use types::{
    CellColor, CellFlags, CursorShape, CursorState, KeyInput, Modifiers, MouseButton, MouseInput,
    Osc52Policy, Platform, Rgb, SearchDirection, SearchMatch, SelectionKind, SelectionSpan,
    SnapshotCell, TermModes, TerminalConfig, TerminalEvent, TerminalSnapshot,
};

#[cfg(test)]
mod tests;
