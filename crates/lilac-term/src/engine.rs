//! The terminal engine: owns `alacritty_terminal::Term` and the VTE processor.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Grid, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::{COUNT, Colors};
use alacritty_terminal::term::{ClipboardType, Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    Color, CursorShape as VteCursorShape, NamedColor, Processor, Rgb as VteRgb,
};
use regex::RegexBuilder;

use crate::keys::{
    encode_focus_impl, encode_key_impl, encode_mouse_impl, encode_paste_impl, kitty_flags,
};
use crate::termscan::NoticeScanner;
use crate::types::{
    CellColor, CellFlags, CursorShape, CursorState, KeyInput, MouseInput, Osc52Policy, Rgb,
    SearchDirection, SearchMatch, SelectionKind, SelectionSpan, SnapshotCell, TermModes,
    TerminalConfig, TerminalEvent, TerminalSnapshot,
};

/// Lavender Light terminal defaults (see docs/research.md §5.6).
const DEFAULT_FG: Rgb = Rgb::from_u32(0x2A2440);
const DEFAULT_BG: Rgb = Rgb::from_u32(0xFCFAFF);
const DEFAULT_CURSOR: Rgb = Rgb::from_u32(0x6D4AFF);

const ANSI_BASE: [Rgb; 16] = [
    Rgb::from_u32(0x2A2440), // black
    Rgb::from_u32(0xD6455D), // red
    Rgb::from_u32(0x2E9E6B), // green
    Rgb::from_u32(0xC7831A), // yellow
    Rgb::from_u32(0x4B6BFB), // blue
    Rgb::from_u32(0xA24BD8), // magenta
    Rgb::from_u32(0x1E9AA8), // cyan
    Rgb::from_u32(0xB8B0CC), // white
    Rgb::from_u32(0x5A5370), // bright black
    Rgb::from_u32(0xE85A72), // bright red
    Rgb::from_u32(0x3BB57D), // bright green
    Rgb::from_u32(0xE09A2E), // bright yellow
    Rgb::from_u32(0x6684FF), // bright blue
    Rgb::from_u32(0xB663E8), // bright magenta
    Rgb::from_u32(0x2CB8C8), // bright cyan
    Rgb::from_u32(0xFFFFFF), // bright white
];

fn default_palette() -> [Rgb; 256] {
    let mut palette = [Rgb::new(0, 0, 0); 256];
    palette[..16].copy_from_slice(&ANSI_BASE);

    let levels = [0u8, 95, 135, 175, 215, 255];
    let mut index = 16;
    for &r in &levels {
        for &g in &levels {
            for &b in &levels {
                palette[index] = Rgb::new(r, g, b);
                index += 1;
            }
        }
    }

    for i in 0..24usize {
        let value = (8 + i * 10) as u8;
        palette[232 + i] = Rgb::new(value, value, value);
    }
    palette
}

fn dim_rgb(color: Rgb) -> Rgb {
    Rgb::new(
        ((color.r as u16) * 2 / 3) as u8,
        ((color.g as u16) * 2 / 3) as u8,
        ((color.b as u16) * 2 / 3) as u8,
    )
}

fn map_cursor_shape(shape: VteCursorShape) -> CursorShape {
    match shape {
        VteCursorShape::Block => CursorShape::Block,
        VteCursorShape::Underline => CursorShape::Underline,
        VteCursorShape::Beam => CursorShape::Beam,
        VteCursorShape::HollowBlock => CursorShape::HollowBlock,
        VteCursorShape::Hidden => CursorShape::Hidden,
    }
}

fn cell_text(cell: &Cell) -> String {
    let mut text = String::new();
    text.push(cell.c);
    if let Some(zerowidth) = cell.zerowidth() {
        for c in zerowidth {
            text.push(*c);
        }
    }
    text
}

fn extract_row_text(
    grid: &Grid<Cell>,
    line: i32,
    start_col: usize,
    end_col: usize,
    cols: usize,
) -> String {
    if cols == 0 {
        return String::new();
    }
    let last = cols - 1;
    let mut start = start_col.min(last);
    let end = end_col.min(last);
    if start > end {
        return String::new();
    }
    let row = &grid[Line(line)];
    if start > 0 && row[Column(start)].flags.contains(Flags::WIDE_CHAR_SPACER) {
        start -= 1;
    }
    let mut text = String::new();
    for col in start..=end {
        let cell = &row[Column(col)];
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        text.push(cell.c);
        if let Some(zerowidth) = cell.zerowidth() {
            for c in zerowidth {
                text.push(*c);
            }
        }
    }
    text
}

fn trim_trailing_blanks(text: &str) -> &str {
    text.trim_end_matches([' ', '\t'])
}

fn char_class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

type ColorRequestFormatter = Arc<dyn Fn(VteRgb) -> String + Sync + Send + 'static>;

enum RawEvent {
    Title(String),
    ResetTitle,
    ClipboardStore(String),
    Bell,
    Notification { title: Option<String>, body: String },
    PtyWrite(Vec<u8>),
    ColorRequest(usize, ColorRequestFormatter),
    CursorBlinkChanged,
    Wakeup,
}

#[derive(Default)]
struct SharedState {
    events: Vec<RawEvent>,
    title: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct Listener {
    shared: Arc<Mutex<SharedState>>,
}

impl Listener {
    fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SharedState> {
        self.shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn push(&self, event: RawEvent) {
        self.lock().events.push(event);
    }

    fn push_notification(&self, title: Option<String>, body: String) {
        self.lock()
            .events
            .push(RawEvent::Notification { title, body });
    }

    fn title(&self) -> Option<String> {
        self.lock().title.clone()
    }

    fn take_events(&self) -> Vec<RawEvent> {
        std::mem::take(&mut self.lock().events)
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Title(title) => {
                let mut state = self.lock();
                state.title = Some(title.clone());
                state.events.push(RawEvent::Title(title));
            }
            Event::ResetTitle => {
                let mut state = self.lock();
                state.title = None;
                state.events.push(RawEvent::ResetTitle);
            }
            Event::ClipboardStore(ClipboardType::Clipboard, text) => {
                self.push(RawEvent::ClipboardStore(text));
            }
            Event::ClipboardStore(_, _) | Event::ClipboardLoad(_, _) => {}
            Event::Bell => self.push(RawEvent::Bell),
            Event::PtyWrite(text) => self.push(RawEvent::PtyWrite(text.into_bytes())),
            Event::ColorRequest(index, formatter) => {
                self.push(RawEvent::ColorRequest(index, formatter));
            }
            Event::CursorBlinkingChange => self.push(RawEvent::CursorBlinkChanged),
            Event::Wakeup => self.push(RawEvent::Wakeup),
            Event::TextAreaSizeRequest(_)
            | Event::MouseCursorDirty
            | Event::Exit
            | Event::ChildExit(_) => {}
        }
    }
}

struct EngineSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for EngineSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Clone, Copy, Debug)]
struct Geometry {
    cols: usize,
    rows: usize,
    history: usize,
    display_offset: usize,
}

impl Geometry {
    fn top_line(&self) -> i32 {
        -(self.history as i32)
    }

    fn bottom_line(&self) -> i32 {
        self.rows as i32 - 1
    }

    fn last_col(&self) -> usize {
        self.cols.saturating_sub(1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CellPoint {
    line: i32,
    col: usize,
}

#[derive(Clone, Copy, Debug)]
struct SelectionState {
    kind: SelectionKind,
    anchor: CellPoint,
    cursor: CellPoint,
}

#[derive(Clone, Copy, Debug)]
enum SelectionShape {
    Linear {
        start: CellPoint,
        end: CellPoint,
    },
    Block {
        start_line: i32,
        end_line: i32,
        start_col: usize,
        end_col: usize,
    },
}

impl SelectionShape {
    fn contains_point(&self, point: CellPoint) -> bool {
        match *self {
            SelectionShape::Linear { start, end } => point >= start && point <= end,
            SelectionShape::Block {
                start_line,
                end_line,
                start_col,
                end_col,
            } => {
                point.line >= start_line
                    && point.line <= end_line
                    && point.col >= start_col
                    && point.col <= end_col
            }
        }
    }

    fn contains_line_col(&self, line: i32, col: usize) -> bool {
        self.contains_point(CellPoint { line, col })
    }

    fn contains_cell(&self, line: i32, col: usize, flags: Flags) -> bool {
        if self.contains_line_col(line, col) {
            return true;
        }
        if flags.contains(Flags::WIDE_CHAR) && self.contains_line_col(line, col + 1) {
            return true;
        }
        if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            && col > 0
            && self.contains_line_col(line, col - 1)
        {
            return true;
        }
        false
    }

    fn viewport_span(&self, kind: SelectionKind, geom: &Geometry) -> Option<SelectionSpan> {
        if geom.rows == 0 || geom.cols == 0 {
            return None;
        }
        let top = -(geom.display_offset as i32);
        let bottom = top + geom.rows as i32 - 1;
        let last = geom.last_col();
        match *self {
            SelectionShape::Linear { start, end } => {
                if end.line < top || start.line > bottom {
                    return None;
                }
                let start_row = (start.line.max(top) - top) as usize;
                let end_row = (end.line.min(bottom) - top) as usize;
                let start_col = if start.line < top {
                    0
                } else {
                    start.col.min(last)
                };
                let end_col = if end.line > bottom {
                    last
                } else {
                    end.col.min(last)
                };
                Some(SelectionSpan {
                    start_row,
                    start_col,
                    end_row,
                    end_col,
                    block: false,
                    kind,
                })
            }
            SelectionShape::Block {
                start_line,
                end_line,
                start_col,
                end_col,
            } => {
                if end_line < top || start_line > bottom {
                    return None;
                }
                let start_row = (start_line.max(top) - top) as usize;
                let end_row = (end_line.min(bottom) - top) as usize;
                Some(SelectionSpan {
                    start_row,
                    start_col: start_col.min(last),
                    end_row,
                    end_col: end_col.min(last),
                    block: true,
                    kind: SelectionKind::Block,
                })
            }
        }
    }
}

struct SearchHit {
    byte_start: usize,
    byte_end: usize,
    public: SearchMatch,
}

#[derive(Default)]
struct SearchState {
    query: String,
    regex_mode: bool,
    case_sensitive: bool,
    current: Option<SearchHit>,
}

struct FlatChar {
    byte_offset: usize,
    point: Option<CellPoint>,
}

struct FlatText {
    text: String,
    chars: Vec<FlatChar>,
}

impl FlatText {
    fn new() -> Self {
        Self {
            text: String::new(),
            chars: Vec::new(),
        }
    }

    fn push(&mut self, c: char, point: Option<CellPoint>) {
        let byte_offset = self.text.len();
        self.text.push(c);
        self.chars.push(FlatChar { byte_offset, point });
    }

    fn match_to_public(&self, byte_start: usize, byte_end: usize) -> Option<SearchMatch> {
        if byte_start >= byte_end {
            return None;
        }
        let start_index = self
            .chars
            .partition_point(|entry| entry.byte_offset < byte_start);
        let end_index = self
            .chars
            .partition_point(|entry| entry.byte_offset < byte_end);
        if start_index >= end_index {
            return None;
        }
        let start = self.chars[start_index..end_index]
            .iter()
            .find_map(|entry| entry.point)?;
        let end = self.chars[start_index..end_index]
            .iter()
            .rev()
            .find_map(|entry| entry.point)?;
        Some(SearchMatch {
            start_line: start.line,
            start_col: start.col,
            end_line: end.line,
            end_col: end.col,
        })
    }
}

/// Terminal emulation engine (no GPUI dependency).
///
/// Owns an `alacritty_terminal::Term` plus the VTE `Processor`, collects
/// terminal events, produces cheap visible-viewport snapshots, and encodes
/// keyboard / paste / mouse input according to the active terminal modes.
pub struct TerminalEngine {
    term: Term<Listener>,
    processor: Processor,
    listener: Listener,
    scanner: NoticeScanner,
    config: TerminalConfig,
    palette: [Rgb; 256],
    default_fg: Rgb,
    default_bg: Rgb,
    default_cursor: Rgb,
    selection: Option<SelectionState>,
    search: SearchState,
    backspace_ctrl_h: bool,
}

impl TerminalEngine {
    /// Create a new terminal engine with the given configuration.
    ///
    /// `cols` is clamped to at least 2 and `rows` to at least 1.
    pub fn new(config: TerminalConfig) -> Self {
        let cols = config.cols.max(2);
        let rows = config.rows.max(1);
        let listener = Listener::new();
        let term_config = Config {
            scrolling_history: config.scrollback,
            osc52: config.osc52.into(),
            kitty_keyboard: true,
            ..Config::default()
        };
        let term = Term::new(term_config, &EngineSize { cols, rows }, listener.clone());
        let mut config = config;
        config.cols = cols;
        config.rows = rows;
        Self {
            term,
            processor: Processor::new(),
            listener,
            scanner: NoticeScanner::default(),
            config,
            palette: default_palette(),
            default_fg: DEFAULT_FG,
            default_bg: DEFAULT_BG,
            default_cursor: DEFAULT_CURSOR,
            selection: None,
            search: SearchState::default(),
            backspace_ctrl_h: false,
        }
    }

    /// Feed terminal output bytes (as received from the SSH channel / PTY).
    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.flush_overdue_sync();
        self.processor.advance(&mut self.term, bytes);
        let notices = self.scanner.scan(bytes);
        for (title, body) in notices {
            self.listener.push_notification(title, body);
        }
        self.listener.push(RawEvent::Wakeup);
    }

    fn flush_overdue_sync(&mut self) {
        if let Some(deadline) = self.processor.sync_timeout().sync_timeout()
            && Instant::now() >= deadline
        {
            self.processor.stop_sync(&mut self.term);
        }
    }

    fn sync_active(&self) -> bool {
        self.processor
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|deadline| Instant::now() < deadline)
    }

    /// Resize the terminal grid. `cols` is clamped to at least 2, `rows` to at least 1.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(2);
        let rows = rows.max(1);
        if cols == self.config.cols && rows == self.config.rows {
            return;
        }
        let old_cols = self.config.cols;
        self.flush_overdue_sync();
        self.term.resize(EngineSize { cols, rows });
        self.config.cols = cols;
        self.config.rows = rows;
        if old_cols != cols {
            self.selection = None;
        }
        self.search.current = None;
    }

    /// Produce a snapshot of the visible viewport (never copies scrollback).
    pub fn snapshot(&mut self) -> TerminalSnapshot {
        self.flush_overdue_sync();
        let geom = self.geom();
        let modes = self.compute_modes();
        let palette = self.effective_palette();
        let defaults = self.effective_defaults();
        let title = self.listener.title();
        let selection_kind = self.selection.as_ref().map(|selection| selection.kind);
        let selection_shape = self.selection_shape();
        let selection_span = selection_shape.as_ref().and_then(|shape| {
            shape.viewport_span(selection_kind.unwrap_or(SelectionKind::Simple), &geom)
        });
        let search_hit = self.search.current.as_ref().map(|hit| hit.public);
        let search_span =
            search_hit.and_then(|hit| hit.viewport_span(geom.display_offset, geom.rows, geom.cols));

        let colors = self.term.colors();
        let palette_ref = &palette;
        let mut cells = Vec::with_capacity(geom.cols.saturating_mul(geom.rows));
        for row in 0..geom.rows {
            let line = row as i32 - geom.display_offset as i32;
            for col in 0..geom.cols {
                let cell = &self.term.grid()[Line(line)][Column(col)];
                let cell_flags = cell.flags;
                let mut fg = resolve_cell_color(cell.fg, palette_ref, colors, defaults);
                let mut bg = resolve_cell_color(cell.bg, palette_ref, colors, defaults);
                if cell_flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let selected = selection_shape
                    .as_ref()
                    .is_some_and(|shape| shape.contains_cell(line, col, cell_flags));
                let search_match =
                    search_hit.is_some_and(|hit| match_contains_cell(hit, line, col, cell_flags));
                let flags = CellFlags {
                    bold: cell_flags.contains(Flags::BOLD),
                    italic: cell_flags.contains(Flags::ITALIC),
                    underline: cell_flags.intersects(Flags::ALL_UNDERLINES),
                    dim: cell_flags.contains(Flags::DIM),
                    strikeout: cell_flags.contains(Flags::STRIKEOUT),
                    hidden: cell_flags.contains(Flags::HIDDEN),
                    inverse: cell_flags.contains(Flags::INVERSE),
                    wide: cell_flags.contains(Flags::WIDE_CHAR),
                    wide_spacer: cell_flags
                        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER),
                    selected,
                    search_match,
                    wrapline: cell_flags.contains(Flags::WRAPLINE),
                };
                let hyperlink = cell.hyperlink().map(|link| link.uri().to_owned());
                cells.push(SnapshotCell {
                    ch: cell_text(cell),
                    fg,
                    bg,
                    flags,
                    hyperlink,
                });
            }
        }

        let cursor_style = self.term.cursor_style();
        let grid = self.term.grid();
        let mut cursor_point = grid.cursor.point;
        if cursor_point.column.0 > 0 && grid[cursor_point].flags.contains(Flags::WIDE_CHAR_SPACER) {
            cursor_point.column = Column(cursor_point.column.0 - 1);
        }
        let shape = map_cursor_shape(cursor_style.shape);
        let visible = self.term.mode().contains(TermMode::SHOW_CURSOR)
            && shape != CursorShape::Hidden
            && geom.display_offset == 0;
        let cursor = CursorState {
            row: cursor_point
                .line
                .0
                .clamp(0, geom.rows.saturating_sub(1) as i32) as usize,
            col: cursor_point.column.0.min(geom.last_col()),
            shape,
            visible,
            blinking: cursor_style.blinking,
        };

        TerminalSnapshot {
            cols: geom.cols,
            rows: geom.rows,
            cells,
            cursor,
            display_offset: geom.display_offset,
            history_size: geom.history,
            modes,
            colors: palette,
            selection: selection_span,
            search: search_span,
            title,
            default_fg: defaults.0,
            default_bg: defaults.1,
            default_cursor: defaults.2,
        }
    }

    /// Drain accumulated terminal events.
    pub fn drain_events(&mut self) -> Vec<TerminalEvent> {
        self.flush_overdue_sync();
        let raw = self.listener.take_events();
        let mut events = Vec::with_capacity(raw.len());
        for event in raw {
            match event {
                RawEvent::Title(title) => events.push(TerminalEvent::Title(title)),
                RawEvent::ResetTitle => events.push(TerminalEvent::ResetTitle),
                RawEvent::ClipboardStore(text) => events.push(TerminalEvent::ClipboardStore(text)),
                RawEvent::Bell => events.push(TerminalEvent::Bell),
                RawEvent::Notification { title, body } => {
                    events.push(TerminalEvent::Notification { title, body });
                }
                RawEvent::PtyWrite(bytes) => events.push(TerminalEvent::PtyWrite(bytes)),
                RawEvent::Wakeup => events.push(TerminalEvent::Wakeup),
                RawEvent::CursorBlinkChanged => {
                    let blinking = self.term.cursor_style().blinking;
                    events.push(TerminalEvent::CursorBlink(blinking));
                }
                RawEvent::ColorRequest(index, formatter) => {
                    let color = self.resolve_color_index(index);
                    let text = formatter(VteRgb {
                        r: color.r,
                        g: color.g,
                        b: color.b,
                    });
                    events.push(TerminalEvent::PtyWrite(text.into_bytes()));
                }
            }
        }
        events
    }

    /// Scroll the display: positive `lines` scrolls up into history (increments
    /// `display_offset`), negative scrolls toward the bottom.
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    /// Scroll the display back to the active screen bottom.
    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// Current terminal modes.
    pub fn modes(&self) -> TermModes {
        self.compute_modes()
    }

    /// Current scrollback history size in lines.
    pub fn history_size(&self) -> usize {
        self.geom().history
    }

    /// Current display scroll offset (0 = bottom).
    pub fn display_offset(&self) -> usize {
        self.geom().display_offset
    }

    /// Current column count.
    pub fn cols(&self) -> usize {
        self.config.cols
    }

    /// Current row count.
    pub fn rows(&self) -> usize {
        self.config.rows
    }

    /// OSC 52 policy in effect.
    pub fn osc52_policy(&self) -> Osc52Policy {
        self.config.osc52
    }

    /// Configure whether Backspace sends Ctrl+H (`0x08`) instead of DEL (`0x7f`).
    pub fn set_backspace_ctrl_h(&mut self, enabled: bool) {
        self.backspace_ctrl_h = enabled;
    }

    /// Whether Backspace is configured as Ctrl+H.
    pub fn backspace_ctrl_h(&self) -> bool {
        self.backspace_ctrl_h
    }

    /// Encode a key press according to the active terminal modes (Kitty keyboard
    /// protocol if enabled, otherwise legacy xterm sequences).
    pub fn encode_key(&self, key: &KeyInput) -> Option<Vec<u8>> {
        encode_key_impl(key, *self.term.mode(), self.backspace_ctrl_h)
    }

    /// Encode pasted text, normalizing newlines to CR and wrapping in bracketed
    /// paste markers when mode 2004 is active.
    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        encode_paste_impl(text, *self.term.mode())
    }

    /// Encode a mouse event for SGR 1006 or legacy reporting. Returns `None`
    /// when the application has not requested mouse tracking (the UI should
    /// perform local selection/scrollback instead).
    pub fn encode_mouse(&self, mouse: &MouseInput) -> Option<Vec<u8>> {
        encode_mouse_impl(mouse, *self.term.mode())
    }

    /// Encode a focus-in/focus-out event if mode 1004 is enabled.
    pub fn encode_focus(&self, focused: bool) -> Option<Vec<u8>> {
        encode_focus_impl(focused, *self.term.mode())
    }

    // ---- Selection ----

    /// Start a selection at a viewport cell (0-based `row`, `col`).
    pub fn start_selection(&mut self, row: usize, col: usize, kind: SelectionKind) {
        let point = self.point_from_viewport(row, col);
        self.selection = Some(SelectionState {
            kind,
            anchor: point,
            cursor: point,
        });
    }

    /// Move the selection cursor to a viewport cell (0-based `row`, `col`).
    pub fn update_selection(&mut self, row: usize, col: usize) {
        let point = self.point_from_viewport(row, col);
        if let Some(selection) = self.selection.as_mut() {
            selection.cursor = point;
        }
    }

    /// Clear the active selection.
    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Select the entire buffer (scrollback and visible screen).
    pub fn select_all(&mut self) {
        let geom = self.geom();
        self.selection = Some(SelectionState {
            kind: SelectionKind::Simple,
            anchor: CellPoint {
                line: geom.top_line(),
                col: 0,
            },
            cursor: CellPoint {
                line: geom.bottom_line(),
                col: geom.last_col(),
            },
        });
    }

    /// Extract the selected text, or `None` when nothing is selected.
    pub fn selection_text(&self) -> Option<String> {
        self.selection.as_ref()?;
        let shape = self.selection_shape()?;
        let geom = self.geom();
        let grid = self.term.grid();
        let top = geom.top_line();
        let bottom = geom.bottom_line();
        let last = geom.last_col();

        match shape {
            SelectionShape::Linear { start, end } => {
                let start_line = start.line.max(top);
                let end_line = end.line.min(bottom);
                if start_line > end_line {
                    return Some(String::new());
                }
                let mut out = String::new();
                for line in start_line..=end_line {
                    let start_col = if line == start.line {
                        start.col.min(last)
                    } else {
                        0
                    };
                    let end_col = if line == end.line {
                        end.col.min(last)
                    } else {
                        last
                    };
                    let raw = extract_row_text(grid, line, start_col, end_col, geom.cols);
                    let wrapped = grid[Line(line)][Column(last)]
                        .flags
                        .contains(Flags::WRAPLINE);
                    if line < end_line && wrapped {
                        out.push_str(&raw);
                    } else {
                        out.push_str(trim_trailing_blanks(&raw));
                        if line < end_line {
                            out.push('\n');
                        }
                    }
                }
                Some(out)
            }
            SelectionShape::Block {
                start_line,
                end_line,
                start_col,
                end_col,
            } => {
                let start_line = start_line.max(top);
                let end_line = end_line.min(bottom);
                if start_line > end_line {
                    return Some(String::new());
                }
                let mut out = String::new();
                for line in start_line..=end_line {
                    let raw = extract_row_text(grid, line, start_col, end_col, geom.cols);
                    out.push_str(trim_trailing_blanks(&raw));
                    if line < end_line {
                        out.push('\n');
                    }
                }
                Some(out)
            }
        }
    }

    fn geom(&self) -> Geometry {
        let grid = self.term.grid();
        Geometry {
            cols: grid.columns(),
            rows: grid.screen_lines(),
            history: grid.history_size(),
            display_offset: grid.display_offset(),
        }
    }

    fn point_from_viewport(&self, row: usize, col: usize) -> CellPoint {
        let geom = self.geom();
        let row = row.min(geom.rows.saturating_sub(1));
        let mut col = col.min(geom.last_col());
        let line = row as i32 - geom.display_offset as i32;
        let grid = self.term.grid();
        if col > 0
            && grid[Line(line)][Column(col)]
                .flags
                .contains(Flags::WIDE_CHAR_SPACER)
        {
            col -= 1;
        }
        CellPoint { line, col }
    }

    fn logical_line_bounds(&self, line: i32) -> (i32, i32) {
        let geom = self.geom();
        let grid = self.term.grid();
        let last = geom.last_col();
        let line = line.clamp(geom.top_line(), geom.bottom_line());
        let mut start = line;
        while start > geom.top_line()
            && grid[Line(start - 1)][Column(last)]
                .flags
                .contains(Flags::WRAPLINE)
        {
            start -= 1;
        }
        let mut end = line;
        while end < geom.bottom_line()
            && grid[Line(end)][Column(last)]
                .flags
                .contains(Flags::WRAPLINE)
        {
            end += 1;
        }
        (start, end)
    }

    fn word_bounds(&self, point: CellPoint) -> (CellPoint, CellPoint) {
        let geom = self.geom();
        let line = point.line.clamp(geom.top_line(), geom.bottom_line());
        let col = point.col.min(geom.last_col());
        let clipped = CellPoint { line, col };
        let grid = self.term.grid();
        let (start_line, end_line) = self.logical_line_bounds(line);
        let mut entries: Vec<(CellPoint, char)> = Vec::new();
        for current_line in start_line..=end_line {
            for current_col in 0..geom.cols {
                let cell = &grid[Line(current_line)][Column(current_col)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                entries.push((
                    CellPoint {
                        line: current_line,
                        col: current_col,
                    },
                    cell.c,
                ));
                if let Some(zerowidth) = cell.zerowidth() {
                    for c in zerowidth {
                        entries.push((
                            CellPoint {
                                line: current_line,
                                col: current_col,
                            },
                            *c,
                        ));
                    }
                }
            }
        }
        if entries.is_empty() {
            return (clipped, clipped);
        }
        // Find the entry at (or just after) the target cell, skipping empty padding.
        let mut index = entries.partition_point(|(entry, _)| *entry < clipped);
        if index >= entries.len() {
            index = entries.len() - 1;
        }
        if entries[index].1 == ' ' {
            // Clicking trailing blank padding selects that single cell.
            return (clipped, clipped);
        }
        let class = char_class(entries[index].1);
        let mut left = index;
        while left > 0 && char_class(entries[left - 1].1) == class {
            left -= 1;
        }
        let mut right = index;
        while right + 1 < entries.len() && char_class(entries[right + 1].1) == class {
            right += 1;
        }
        (entries[left].0, entries[right].0)
    }

    fn selection_shape(&self) -> Option<SelectionShape> {
        let selection = self.selection.as_ref()?;
        let geom = self.geom();
        let top = geom.top_line();
        let bottom = geom.bottom_line();
        let last = geom.last_col();
        match selection.kind {
            SelectionKind::Simple => {
                let (start, end) = ordered(selection.anchor, selection.cursor);
                Some(SelectionShape::Linear { start, end })
            }
            SelectionKind::Word => {
                let (anchor_start, anchor_end) = self.word_bounds(selection.anchor);
                let (cursor_start, cursor_end) = self.word_bounds(selection.cursor);
                let start = anchor_start.min(cursor_start);
                let end = anchor_end.max(cursor_end);
                Some(SelectionShape::Linear { start, end })
            }
            SelectionKind::Line => {
                let (anchor_start, anchor_end) =
                    self.logical_line_bounds(selection.anchor.line.clamp(top, bottom));
                let (cursor_start, cursor_end) =
                    self.logical_line_bounds(selection.cursor.line.clamp(top, bottom));
                let start_line = anchor_start.min(cursor_start);
                let end_line = anchor_end.max(cursor_end);
                Some(SelectionShape::Linear {
                    start: CellPoint {
                        line: start_line,
                        col: 0,
                    },
                    end: CellPoint {
                        line: end_line,
                        col: last,
                    },
                })
            }
            SelectionKind::Block => {
                let a = selection.anchor;
                let b = selection.cursor;
                let start_line = a.line.min(b.line).clamp(top, bottom);
                let end_line = a.line.max(b.line).clamp(top, bottom);
                let start_col = a.col.min(b.col).min(last);
                let end_col = a.col.max(b.col).min(last);
                Some(SelectionShape::Block {
                    start_line,
                    end_line,
                    start_col,
                    end_col,
                })
            }
        }
    }

    // ---- Search ----

    /// Search for a literal substring, stepping in `direction`.
    ///
    /// The current match is remembered across calls with the same query/options
    /// so repeated calls step through matches (wrapping around). The viewport is
    /// scrolled to reveal an off-screen match. Invalid regexes in
    /// [`search_regex`](Self::search_regex) return `None` without panicking.
    pub fn search(
        &mut self,
        query: &str,
        direction: SearchDirection,
        case_sensitive: bool,
    ) -> Option<SearchMatch> {
        self.run_search(query, direction, case_sensitive, false)
    }

    /// Search using a regular expression.
    pub fn search_regex(
        &mut self,
        pattern: &str,
        direction: SearchDirection,
        case_sensitive: bool,
    ) -> Option<SearchMatch> {
        self.run_search(pattern, direction, case_sensitive, true)
    }

    /// Smart-case literal search: case-sensitive when `query` contains an
    /// uppercase character, otherwise case-insensitive.
    pub fn search_smart(&mut self, query: &str, direction: SearchDirection) -> Option<SearchMatch> {
        let case_sensitive = query.chars().any(char::is_uppercase);
        self.run_search(query, direction, case_sensitive, false)
    }

    /// Forget the current search query and highlight.
    pub fn clear_search(&mut self) {
        self.search = SearchState::default();
    }

    /// The current search match, if any.
    pub fn search_match(&self) -> Option<SearchMatch> {
        self.search.current.as_ref().map(|hit| hit.public)
    }

    fn run_search(
        &mut self,
        query: &str,
        direction: SearchDirection,
        case_sensitive: bool,
        regex_mode: bool,
    ) -> Option<SearchMatch> {
        if query.is_empty() {
            self.search = SearchState::default();
            return None;
        }
        let mut builder = if regex_mode {
            RegexBuilder::new(query)
        } else {
            RegexBuilder::new(&regex::escape(query))
        };
        let regex = match builder.case_insensitive(!case_sensitive).build() {
            Ok(regex) => regex,
            Err(_) => {
                self.search = SearchState {
                    query: query.to_owned(),
                    regex_mode,
                    case_sensitive,
                    current: None,
                };
                return None;
            }
        };

        let same_query = self.search.query == query
            && self.search.regex_mode == regex_mode
            && self.search.case_sensitive == case_sensitive;
        let previous = if same_query {
            self.search.current.take()
        } else {
            None
        };

        let flat = self.build_search_text();
        let matches: Vec<(usize, usize)> = regex
            .find_iter(&flat.text)
            .filter(|m| m.start() < m.end())
            .map(|m| (m.start(), m.end()))
            .collect();
        if matches.is_empty() {
            self.search = SearchState {
                query: query.to_owned(),
                regex_mode,
                case_sensitive,
                current: None,
            };
            return None;
        }

        let chosen_index = match previous {
            Some(previous) => {
                let found = matches.iter().position(|(start, end)| {
                    *start == previous.byte_start && *end == previous.byte_end
                });
                match found {
                    Some(index) => match direction {
                        SearchDirection::Next => (index + 1) % matches.len(),
                        SearchDirection::Prev => (index + matches.len() - 1) % matches.len(),
                    },
                    None => match direction {
                        SearchDirection::Next => matches
                            .iter()
                            .position(|(start, _)| *start >= previous.byte_start)
                            .unwrap_or(0),
                        SearchDirection::Prev => matches
                            .iter()
                            .rposition(|(_, end)| *end <= previous.byte_start)
                            .unwrap_or(matches.len() - 1),
                    },
                }
            }
            None => match direction {
                SearchDirection::Next => 0,
                SearchDirection::Prev => matches.len() - 1,
            },
        };

        let (byte_start, byte_end) = matches[chosen_index];
        let public = match flat.match_to_public(byte_start, byte_end) {
            Some(public) => public,
            None => {
                self.search = SearchState {
                    query: query.to_owned(),
                    regex_mode,
                    case_sensitive,
                    current: None,
                };
                return None;
            }
        };
        self.search = SearchState {
            query: query.to_owned(),
            regex_mode,
            case_sensitive,
            current: Some(SearchHit {
                byte_start,
                byte_end,
                public,
            }),
        };
        self.reveal_line(public.start_line);
        Some(public)
    }

    fn reveal_line(&mut self, line: i32) {
        let geom = self.geom();
        let top = -(geom.display_offset as i32);
        let bottom = top + geom.rows as i32 - 1;
        if line >= top && line <= bottom {
            return;
        }
        let history = geom.history as i32;
        let target_offset = if line < top {
            (-line).clamp(0, history)
        } else {
            (geom.rows as i32 - 1 - line).clamp(0, history)
        };
        let delta = target_offset - geom.display_offset as i32;
        if delta != 0 {
            self.term.scroll_display(Scroll::Delta(delta));
        }
    }

    fn build_search_text(&self) -> FlatText {
        let geom = self.geom();
        let grid = self.term.grid();
        let top = geom.top_line();
        let bottom = geom.bottom_line();
        let last = geom.last_col();
        let mut flat = FlatText::new();
        for line in top..=bottom {
            if line > top {
                let previous = line - 1;
                let previous_wrapped = grid[Line(previous)][Column(last)]
                    .flags
                    .contains(Flags::WRAPLINE);
                if !previous_wrapped {
                    flat.push('\n', None);
                }
            }
            let wrapped = grid[Line(line)][Column(last)]
                .flags
                .contains(Flags::WRAPLINE);
            let mut row_chars: Vec<(CellPoint, char)> = Vec::new();
            for col in 0..geom.cols {
                let cell = &grid[Line(line)][Column(col)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let point = CellPoint { line, col };
                row_chars.push((point, cell.c));
                if let Some(zerowidth) = cell.zerowidth() {
                    for c in zerowidth {
                        row_chars.push((point, *c));
                    }
                }
            }
            if !wrapped {
                while let Some((_, c)) = row_chars.last() {
                    if *c == ' ' || *c == '\t' {
                        row_chars.pop();
                    } else {
                        break;
                    }
                }
            }
            for (point, c) in row_chars {
                flat.push(c, Some(point));
            }
        }
        flat
    }

    // ---- Mode / color helpers ----

    fn compute_modes(&self) -> TermModes {
        let mode = *self.term.mode();
        let flags = kitty_flags(mode);
        TermModes {
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            app_keypad: mode.contains(TermMode::APP_KEYPAD),
            alternate_screen: mode.contains(TermMode::ALT_SCREEN),
            show_cursor: mode.contains(TermMode::SHOW_CURSOR),
            line_wrap: mode.contains(TermMode::LINE_WRAP),
            insert: mode.contains(TermMode::INSERT),
            origin: mode.contains(TermMode::ORIGIN),
            mouse_report_click: mode.contains(TermMode::MOUSE_REPORT_CLICK),
            mouse_drag: mode.contains(TermMode::MOUSE_DRAG),
            mouse_motion: mode.contains(TermMode::MOUSE_MOTION),
            sgr_mouse: mode.contains(TermMode::SGR_MOUSE),
            utf8_mouse: mode.contains(TermMode::UTF8_MOUSE),
            focus_in_out: mode.contains(TermMode::FOCUS_IN_OUT),
            alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
            line_feed_new_line: mode.contains(TermMode::LINE_FEED_NEW_LINE),
            urgency_hints: mode.contains(TermMode::URGENCY_HINTS),
            kitty_keyboard: flags != 0,
            kitty_keyboard_flags: flags,
            synchronized_output: self.sync_active(),
        }
    }

    fn effective_palette(&self) -> [Rgb; 256] {
        let mut palette = self.palette;
        let colors = self.term.colors();
        for (index, entry) in palette.iter_mut().enumerate() {
            if let Some(rgb) = colors[index] {
                *entry = Rgb::from(rgb);
            }
        }
        palette
    }

    fn effective_defaults(&self) -> (Rgb, Rgb, Rgb) {
        let colors = self.term.colors();
        let fg = colors[NamedColor::Foreground as usize]
            .map(Rgb::from)
            .unwrap_or(self.default_fg);
        let bg = colors[NamedColor::Background as usize]
            .map(Rgb::from)
            .unwrap_or(self.default_bg);
        let cursor = colors[NamedColor::Cursor as usize]
            .map(Rgb::from)
            .unwrap_or(self.default_cursor);
        (fg, bg, cursor)
    }

    fn resolve_color_index(&self, index: usize) -> Rgb {
        let colors = self.term.colors();
        if index < COUNT
            && let Some(rgb) = colors[index]
        {
            return Rgb::from(rgb);
        }
        let palette = self.effective_palette();
        let defaults = self.effective_defaults();
        match index {
            0..=255 => palette[index],
            256 | 267 => defaults.0,
            257 => defaults.1,
            258 => defaults.2,
            259..=266 => dim_rgb(palette[index - 259]),
            268 => dim_rgb(defaults.0),
            _ => defaults.0,
        }
    }
}

fn ordered(a: CellPoint, b: CellPoint) -> (CellPoint, CellPoint) {
    if a <= b { (a, b) } else { (b, a) }
}

fn resolve_cell_color(
    color: Color,
    palette: &[Rgb; 256],
    colors: &Colors,
    defaults: (Rgb, Rgb, Rgb),
) -> CellColor {
    match color {
        Color::Spec(rgb) => CellColor::Rgb(Rgb::from(rgb)),
        Color::Indexed(index) => CellColor::Rgb(palette[index as usize]),
        Color::Named(NamedColor::Foreground) => CellColor::DefaultFg,
        Color::Named(NamedColor::Background) => CellColor::DefaultBg,
        Color::Named(named) => {
            let index = named as usize;
            if index < COUNT
                && let Some(rgb) = colors[index]
            {
                return CellColor::Rgb(Rgb::from(rgb));
            }
            let rgb = match index {
                0..=255 => palette[index],
                256 | 267 => defaults.0,
                257 => defaults.1,
                258 => defaults.2,
                259..=266 => dim_rgb(palette[index - 259]),
                268 => dim_rgb(defaults.0),
                _ => defaults.0,
            };
            CellColor::Rgb(rgb)
        }
    }
}

fn match_contains_linear(hit: SearchMatch, line: i32, col: usize) -> bool {
    let point = CellPoint { line, col };
    let start = CellPoint {
        line: hit.start_line,
        col: hit.start_col,
    };
    let end = CellPoint {
        line: hit.end_line,
        col: hit.end_col,
    };
    point >= start && point <= end
}

fn match_contains_cell(hit: SearchMatch, line: i32, col: usize, flags: Flags) -> bool {
    if match_contains_linear(hit, line, col) {
        return true;
    }
    if flags.contains(Flags::WIDE_CHAR) && match_contains_linear(hit, line, col + 1) {
        return true;
    }
    if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        && col > 0
        && match_contains_linear(hit, line, col - 1)
    {
        return true;
    }
    false
}
