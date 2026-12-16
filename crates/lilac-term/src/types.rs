//! Public data types for the Lilac terminal core.

use serde::{Deserialize, Serialize};

/// A 24-bit sRGB color, independent of the terminal emulator's own color type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    /// Create a color from its red, green and blue channels.
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Create a color from a `0xRRGGBB` literal.
    pub const fn from_u32(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as u8,
            g: ((hex >> 8) & 0xff) as u8,
            b: (hex & 0xff) as u8,
        }
    }

    /// Convert to a `0xRRGGBB` integer.
    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }
}

impl From<alacritty_terminal::vte::ansi::Rgb> for Rgb {
    fn from(value: alacritty_terminal::vte::ansi::Rgb) -> Self {
        Self {
            r: value.r,
            g: value.g,
            b: value.b,
        }
    }
}

impl From<Rgb> for alacritty_terminal::vte::ansi::Rgb {
    fn from(value: Rgb) -> Self {
        Self {
            r: value.r,
            g: value.g,
            b: value.b,
        }
    }
}

/// A cell color after semantic resolution.
///
/// ANSI palette entries, indexed colors and true colors are resolved to concrete
/// [`Rgb`] values. Cells using the terminal's default foreground/background keep
/// their semantic role so a theme change does not require rewriting cells; use
/// [`CellColor::resolve`] with [`TerminalSnapshot::default_fg`] /
/// [`TerminalSnapshot::default_bg`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CellColor {
    /// A concrete, fully resolved color.
    Rgb(Rgb),
    /// The terminal's default foreground color.
    DefaultFg,
    /// The terminal's default background color.
    DefaultBg,
}

impl CellColor {
    /// Resolve this color to a concrete RGB value.
    pub fn resolve(self, default_fg: Rgb, default_bg: Rgb) -> Rgb {
        match self {
            CellColor::Rgb(rgb) => rgb,
            CellColor::DefaultFg => default_fg,
            CellColor::DefaultBg => default_bg,
        }
    }
}

/// Visual attributes of a [`SnapshotCell`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CellFlags {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub dim: bool,
    pub strikeout: bool,
    pub hidden: bool,
    /// Informational only: the cell's `fg`/`bg` already have inverse applied.
    pub inverse: bool,
    /// Primary cell of a full-width (CJK / emoji) character.
    pub wide: bool,
    /// Trailing spacer cell of a wide character, or a leading wrap spacer.
    pub wide_spacer: bool,
    /// Cell is part of the active selection.
    pub selected: bool,
    /// Cell is part of the current search match.
    pub search_match: bool,
    /// This cell is the last column of a soft-wrapped row.
    pub wrapline: bool,
}

/// A visible terminal cell in a [`TerminalSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotCell {
    /// Primary character plus any zero-width combining characters.
    pub ch: String,
    /// Resolved foreground color (inverse already applied).
    pub fg: CellColor,
    /// Resolved background color (inverse already applied).
    pub bg: CellColor,
    /// Cell attributes and selection/search state.
    pub flags: CellFlags,
    /// OSC 8 hyperlink URI, if this cell belongs to a hyperlink.
    pub hyperlink: Option<String>,
}

impl SnapshotCell {
    /// Resolve the cell's foreground color against a snapshot's defaults.
    pub fn fg_rgb(&self, snapshot: &TerminalSnapshot) -> Rgb {
        self.fg.resolve(snapshot.default_fg, snapshot.default_bg)
    }

    /// Resolve the cell's background color against a snapshot's defaults.
    pub fn bg_rgb(&self, snapshot: &TerminalSnapshot) -> Rgb {
        self.bg.resolve(snapshot.default_fg, snapshot.default_bg)
    }
}

/// Cursor shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Beam,
    HollowBlock,
    Hidden,
}

/// Cursor state in a [`TerminalSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorState {
    /// Viewport row (0-based from the top of the visible screen).
    pub row: usize,
    /// Viewport column (0-based).
    pub col: usize,
    pub shape: CursorShape,
    /// Whether the cursor should be rendered. Hidden when DECTCEM hides it, when
    /// the cursor shape is hidden, or while the viewport is scrolled into history.
    pub visible: bool,
    /// Current cursor blinking setting (DECSCUSR / mode 12).
    pub blinking: bool,
}

/// Terminal modes relevant to rendering and input encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TermModes {
    pub bracketed_paste: bool,
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub alternate_screen: bool,
    pub show_cursor: bool,
    pub line_wrap: bool,
    pub insert: bool,
    pub origin: bool,
    pub mouse_report_click: bool,
    pub mouse_drag: bool,
    pub mouse_motion: bool,
    pub sgr_mouse: bool,
    pub utf8_mouse: bool,
    pub focus_in_out: bool,
    pub alternate_scroll: bool,
    pub line_feed_new_line: bool,
    pub urgency_hints: bool,
    /// True when any Kitty keyboard protocol flag is active.
    pub kitty_keyboard: bool,
    /// Kitty keyboard protocol flags: bit 1 disambiguate, 2 report event types,
    /// 4 report alternate keys, 8 report all keys as escape codes, 16 report
    /// associated text.
    pub kitty_keyboard_flags: u8,
    /// DEC 2026 synchronized output is currently active.
    pub synchronized_output: bool,
}

impl TermModes {
    /// Whether the application asked for any mouse tracking.
    pub fn mouse_tracking(&self) -> bool {
        self.mouse_report_click || self.mouse_drag || self.mouse_motion
    }
}

/// How a selection is expanded from its anchor and cursor points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SelectionKind {
    /// Character-granularity linear selection.
    Simple,
    /// Word-granularity selection (double click / semantic selection).
    Word,
    /// Whole logical line(s) (triple click / line selection).
    Line,
    /// Rectangular block selection.
    Block,
}

/// A selection/search highlight clipped to the visible viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionSpan {
    /// Inclusive start cell, viewport row/column.
    pub start_row: usize,
    pub start_col: usize,
    /// Inclusive end cell, viewport row/column.
    pub end_row: usize,
    pub end_col: usize,
    /// True for rectangular block selections.
    pub block: bool,
    /// Selection granularity (search highlights use `Simple`).
    pub kind: SelectionKind,
}

/// Direction for stepping through search matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SearchDirection {
    /// Next match toward the bottom of the buffer (wraps around).
    Next,
    /// Previous match toward the top of the buffer (wraps around).
    Prev,
}

impl SearchDirection {
    /// Alias for [`SearchDirection::Next`].
    #[allow(non_upper_case_globals)]
    pub const Down: SearchDirection = SearchDirection::Next;
    /// Alias for [`SearchDirection::Prev`].
    #[allow(non_upper_case_globals)]
    pub const Up: SearchDirection = SearchDirection::Prev;
    /// Alias for [`SearchDirection::Next`].
    #[allow(non_upper_case_globals)]
    pub const Forward: SearchDirection = SearchDirection::Next;
    /// Alias for [`SearchDirection::Prev`].
    #[allow(non_upper_case_globals)]
    pub const Backward: SearchDirection = SearchDirection::Prev;
}

/// A search match in terminal grid coordinates.
///
/// `line` uses the emulator's grid coordinate system: line `0` is the top row
/// of the visible viewport when `display_offset == 0`; scrollback lines are
/// negative (`-history_size ..= -1`). Both endpoints are inclusive cells. Use
/// [`SearchMatch::viewport_span`] or `snapshot.search` to obtain viewport-relative
/// highlight coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchMatch {
    pub start_line: i32,
    pub start_col: usize,
    pub end_line: i32,
    pub end_col: usize,
}

impl SearchMatch {
    /// Inclusive start point `(line, col)`.
    pub fn start(&self) -> (i32, usize) {
        (self.start_line, self.start_col)
    }

    /// Inclusive end point `(line, col)`.
    pub fn end(&self) -> (i32, usize) {
        (self.end_line, self.end_col)
    }

    /// Clip this match to the visible viewport for a given `display_offset`.
    pub fn viewport_span(
        &self,
        display_offset: usize,
        rows: usize,
        cols: usize,
    ) -> Option<SelectionSpan> {
        if rows == 0 || cols == 0 {
            return None;
        }
        let top_line = -(display_offset as i32);
        let bottom_line = top_line + rows as i32 - 1;
        if self.end_line < top_line || self.start_line > bottom_line {
            return None;
        }
        let start_row = (self.start_line.max(top_line) - top_line) as usize;
        let end_row = (self.end_line.min(bottom_line) - top_line) as usize;
        let start_col = if self.start_line < top_line {
            0
        } else {
            self.start_col.min(cols - 1)
        };
        let end_col = if self.end_line > bottom_line {
            cols - 1
        } else {
            self.end_col.min(cols - 1)
        };
        Some(SelectionSpan {
            start_row,
            start_col,
            end_row,
            end_col,
            block: false,
            kind: SelectionKind::Simple,
        })
    }
}

/// OSC 52 clipboard policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Osc52Policy {
    /// Ignore OSC 52 entirely.
    Disabled,
    /// Allow applications to write the clipboard, deny clipboard reads. Default.
    #[default]
    OnlyCopy,
    /// Allow applications to read the clipboard (not fulfilled without a clipboard source).
    OnlyPaste,
    /// Allow both reads and writes.
    CopyPaste,
}

impl From<Osc52Policy> for alacritty_terminal::term::Osc52 {
    fn from(policy: Osc52Policy) -> Self {
        match policy {
            Osc52Policy::Disabled => alacritty_terminal::term::Osc52::Disabled,
            Osc52Policy::OnlyCopy => alacritty_terminal::term::Osc52::OnlyCopy,
            Osc52Policy::OnlyPaste => alacritty_terminal::term::Osc52::OnlyPaste,
            Osc52Policy::CopyPaste => alacritty_terminal::term::Osc52::CopyPaste,
        }
    }
}

/// Configuration for a [`TerminalEngine`](crate::TerminalEngine).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalConfig {
    pub cols: usize,
    pub rows: usize,
    pub scrollback: usize,
    pub osc52: Osc52Policy,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            scrollback: 10_000,
            osc52: Osc52Policy::OnlyCopy,
        }
    }
}

/// Events produced by terminal output for the UI / SSH transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    /// OSC 52 write: store this text in the system clipboard.
    ClipboardStore(String),
    /// Window title change (OSC 0 / OSC 2 / title stack).
    Title(String),
    /// Reset the window title to the default.
    ResetTitle,
    /// Terminal bell (BEL).
    Bell,
    /// Desktop notification request from OSC 9 or OSC 777;notify.
    Notification { title: Option<String>, body: String },
    /// New terminal output/content is available.
    Wakeup,
    /// Cursor blinking state changed.
    CursorBlink(bool),
    /// Reply bytes that must be written back to the PTY (DA, DSR, color
    /// queries, mode reports, ...).
    PtyWrite(Vec<u8>),
}

/// A complete snapshot of the visible terminal viewport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub cols: usize,
    pub rows: usize,
    /// Row-major visible cells (`rows * cols` entries).
    pub cells: Vec<SnapshotCell>,
    pub cursor: CursorState,
    /// Number of lines scrolled up into history (`0` = bottom).
    pub display_offset: usize,
    /// Total number of scrollback lines available.
    pub history_size: usize,
    pub modes: TermModes,
    /// Resolved 256-color ANSI palette (OSC 4 overrides applied).
    pub colors: [Rgb; 256],
    /// Active selection clipped to the viewport, if any.
    pub selection: Option<SelectionSpan>,
    /// Current search match clipped to the viewport, if any.
    pub search: Option<SelectionSpan>,
    /// Window title, if set.
    pub title: Option<String>,
    /// Effective default foreground color (OSC 10 override applied).
    pub default_fg: Rgb,
    /// Effective default background color (OSC 11 override applied).
    pub default_bg: Rgb,
    /// Effective default cursor color (OSC 12 override applied).
    pub default_cursor: Rgb,
}

impl TerminalSnapshot {
    /// Resolve a [`CellColor`] using this snapshot's default colors.
    pub fn resolve_color(&self, color: CellColor) -> Rgb {
        color.resolve(self.default_fg, self.default_bg)
    }

    /// Borrow the cell at a viewport position.
    pub fn cell(&self, row: usize, col: usize) -> Option<&SnapshotCell> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        self.cells.get(row * self.cols + col)
    }
}

/// Keyboard modifier state for mouse reporting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub meta: bool,
}

/// Host platform hint for key encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Platform {
    /// Windows / Linux.
    #[default]
    Other,
    /// macOS.
    Mac,
}

/// A key press to encode for the remote terminal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyInput {
    /// Key name: `enter`, `escape`, `tab`, `backspace`, `space`, `up`, `down`,
    /// `left`, `right`, `home`, `end`, `pageup`, `pagedown`, `insert`,
    /// `delete`, `f1`..`f12`, or a single character.
    pub key: String,
    /// Text produced by the key, when available (printable / IME input).
    pub text: Option<String>,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Super / Windows / Command modifier.
    pub meta: bool,
    pub platform: Platform,
}

impl Default for KeyInput {
    fn default() -> Self {
        Self {
            key: String::new(),
            text: None,
            ctrl: false,
            alt: false,
            shift: false,
            meta: false,
            platform: Platform::Other,
        }
    }
}

impl KeyInput {
    /// Create a key input with the given key name and no modifiers.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            ..Self::default()
        }
    }

    /// Create a printable character key input with its text set.
    pub fn char(c: char) -> Self {
        Self {
            key: c.to_string(),
            text: Some(c.to_string()),
            ..Self::default()
        }
    }
}

/// Mouse button for [`MouseInput`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

/// A mouse event to encode for an application that requested mouse tracking.
///
/// `row`/`col` are 0-based viewport cell coordinates. `Move` carries the button
/// currently held (drag), or `None` for hover motion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseInput {
    Down {
        row: usize,
        col: usize,
        button: MouseButton,
        modifiers: Modifiers,
    },
    Up {
        row: usize,
        col: usize,
        button: MouseButton,
        modifiers: Modifiers,
    },
    Move {
        row: usize,
        col: usize,
        button: Option<MouseButton>,
        modifiers: Modifiers,
    },
    Wheel {
        row: usize,
        col: usize,
        up: bool,
        modifiers: Modifiers,
    },
}
