//! Plain data model the view renders from.
//!
//! `backend` converts `lilac_term` types into these structures so the rendering
//! and input code stays independent from the terminal core's exact vocabulary.

/// Colour of a cell as reported by the terminal core.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ViewColor {
    /// The terminal's default foreground colour.
    #[default]
    DefaultFg,
    /// The terminal's default background colour.
    DefaultBg,
    /// One of the 16 ANSI palette colours (0..=15), resolved through the
    /// view's theme palette.
    Named(u8),
    /// A 24-bit true colour.
    Rgb(u8, u8, u8),
}

/// Per-cell style flags (mirrors the subset of alacritty `Flags` we render).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ViewFlags(pub(crate) u32);

impl ViewFlags {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const BOLD: Self = Self(1 << 0);
    pub(crate) const ITALIC: Self = Self(1 << 1);
    pub(crate) const UNDERLINE: Self = Self(1 << 2);
    pub(crate) const STRIKEOUT: Self = Self(1 << 3);
    pub(crate) const DIM: Self = Self(1 << 4);
    pub(crate) const HIDDEN: Self = Self(1 << 5);
    pub(crate) const WIDE: Self = Self(1 << 6);
    pub(crate) const WIDE_SPACER: Self = Self(1 << 7);
    pub(crate) const SELECTED: Self = Self(1 << 8);
    pub(crate) const SEARCH_MATCH: Self = Self(1 << 9);

    pub(crate) const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub(crate) const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(crate) const fn underline(self) -> bool {
        self.contains(Self::UNDERLINE)
    }

    pub(crate) const fn hidden_or_spacer(self) -> bool {
        self.intersects(Self::HIDDEN.union(Self::WIDE_SPACER))
    }
}

impl std::ops::BitOr for ViewFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

/// Terminal modes that influence view input/mouse behaviour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ViewModes(pub(crate) u32);

impl ViewModes {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const MOUSE_REPORT_CLICK: Self = Self(1 << 0);
    pub(crate) const MOUSE_DRAG: Self = Self(1 << 1);
    pub(crate) const MOUSE_MOTION: Self = Self(1 << 2);
    pub(crate) const SGR_MOUSE: Self = Self(1 << 3);
    pub(crate) const ALT_SCREEN: Self = Self(1 << 4);
    pub(crate) const ALTERNATE_SCROLL: Self = Self(1 << 5);
    pub(crate) const APP_CURSOR: Self = Self(1 << 6);
    pub(crate) const BRACKETED_PASTE: Self = Self(1 << 7);
    pub(crate) const FOCUS_IN_OUT: Self = Self(1 << 8);
    pub(crate) const KITTY_KEYBOARD: Self = Self(1 << 9);

    pub(crate) const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub(crate) const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(crate) const fn mouse_mode(self) -> bool {
        self.intersects(
            Self::MOUSE_REPORT_CLICK
                .union(Self::MOUSE_DRAG)
                .union(Self::MOUSE_MOTION),
        )
    }
}

/// Visual cursor shape reported by the terminal engine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ViewCursorShape {
    #[default]
    Block,
    Underline,
    Bar,
    HollowBlock,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ViewCursor {
    /// Visible screen row (0 = top row of the viewport).
    pub row: usize,
    pub col: usize,
    pub shape: ViewCursorShape,
    pub visible: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ViewCell {
    /// The character(s) in this cell. Empty or hidden cells are drawn as space.
    pub ch: String,
    pub fg: ViewColor,
    pub bg: ViewColor,
    pub flags: ViewFlags,
}

/// An immutable snapshot of the visible viewport, converted for painting.
#[derive(Clone, Debug, Default)]
pub(crate) struct ViewSnapshot {
    pub cols: usize,
    pub rows: usize,
    /// Row-major cells, `cols * rows` entries (may be shorter if the engine
    /// shrank between resize and snapshot; rendering reads defensively).
    pub cells: Vec<ViewCell>,
    pub cursor: ViewCursor,
}

impl ViewSnapshot {
    pub(crate) fn cell(&self, row: usize, col: usize) -> Option<&ViewCell> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        self.cells.get(row * self.cols + col)
    }
}

/// Events surfaced by the engine to the view (clipboard/title/bell/pty write).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ViewEvent {
    ClipboardStore(String),
    Title(String),
    ResetTitle,
    Bell,
    Notification { title: Option<String>, body: String },
    PtyWrite(Vec<u8>),
    CursorBlink(bool),
}

/// Selection granularity for mouse selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewSelectionKind {
    Simple,
    Word,
    Line,
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewMouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ViewMouseModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewSearchDirection {
    Next,
    Previous,
}
