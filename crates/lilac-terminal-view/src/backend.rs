//! Thin adapter around `lilac_term`: converts its snapshots/events into the
//! view's internal model and forwards input encoding to the engine.

use std::sync::{Arc, Mutex};

use lilac_term::{
    CellColor, CellFlags, CursorShape, KeyInput, Modifiers, MouseButton, MouseInput, Platform,
    SearchDirection, SelectionKind, TermModes, TerminalEvent, TerminalSnapshot,
};

pub use lilac_term::TerminalEngine;

use crate::keys::MappedKey;
use crate::model::{
    ViewCell, ViewColor, ViewCursor, ViewCursorShape, ViewEvent, ViewFlags, ViewModes,
    ViewMouseButton, ViewMouseModifiers, ViewSearchDirection, ViewSelectionKind, ViewSnapshot,
};

pub type SharedEngine = Arc<Mutex<TerminalEngine>>;

/// Wrap a `TerminalEngine` in the shared handle used by [`crate::TerminalView`]
/// and the connection/reader side.
pub fn shared_engine(engine: TerminalEngine) -> SharedEngine {
    Arc::new(Mutex::new(engine))
}

fn map_color(color: CellColor, palette16: &[lilac_term::Rgb]) -> ViewColor {
    match color {
        CellColor::DefaultFg => ViewColor::DefaultFg,
        CellColor::DefaultBg => ViewColor::DefaultBg,
        CellColor::Rgb(rgb) => {
            // The engine resolves the 16 named ANSI colours to concrete RGB
            // values; map them back to semantic slots so the view's theme
            // palette applies instead of alacritty's default palette.
            if let Some(index) = palette16.iter().position(|candidate| *candidate == rgb) {
                ViewColor::Named(index as u8)
            } else {
                ViewColor::Rgb(rgb.r, rgb.g, rgb.b)
            }
        }
    }
}

fn map_flags(flags: CellFlags) -> ViewFlags {
    let mut out = ViewFlags::NONE;
    if flags.bold {
        out = out.union(ViewFlags::BOLD);
    }
    if flags.italic {
        out = out.union(ViewFlags::ITALIC);
    }
    if flags.underline {
        out = out.union(ViewFlags::UNDERLINE);
    }
    if flags.strikeout {
        out = out.union(ViewFlags::STRIKEOUT);
    }
    if flags.dim {
        out = out.union(ViewFlags::DIM);
    }
    if flags.hidden {
        out = out.union(ViewFlags::HIDDEN);
    }
    if flags.wide {
        out = out.union(ViewFlags::WIDE);
    }
    if flags.wide_spacer {
        out = out.union(ViewFlags::WIDE_SPACER);
    }
    if flags.selected {
        out = out.union(ViewFlags::SELECTED);
    }
    if flags.search_match {
        out = out.union(ViewFlags::SEARCH_MATCH);
    }
    out
}

fn map_cursor_shape(shape: CursorShape) -> ViewCursorShape {
    match shape {
        CursorShape::Block | CursorShape::Hidden => ViewCursorShape::Block,
        CursorShape::Underline => ViewCursorShape::Underline,
        CursorShape::Beam => ViewCursorShape::Bar,
        CursorShape::HollowBlock => ViewCursorShape::HollowBlock,
    }
}

fn map_modes(modes: TermModes) -> ViewModes {
    let mut out = ViewModes::NONE;
    let mut add = |enabled: bool, flag: ViewModes| {
        if enabled {
            out = out.union(flag);
        }
    };
    add(modes.mouse_report_click, ViewModes::MOUSE_REPORT_CLICK);
    add(modes.mouse_drag, ViewModes::MOUSE_DRAG);
    add(modes.mouse_motion, ViewModes::MOUSE_MOTION);
    add(modes.sgr_mouse, ViewModes::SGR_MOUSE);
    add(modes.alternate_screen, ViewModes::ALT_SCREEN);
    add(modes.alternate_scroll, ViewModes::ALTERNATE_SCROLL);
    add(modes.app_cursor, ViewModes::APP_CURSOR);
    add(modes.bracketed_paste, ViewModes::BRACKETED_PASTE);
    add(modes.focus_in_out, ViewModes::FOCUS_IN_OUT);
    add(modes.kitty_keyboard, ViewModes::KITTY_KEYBOARD);
    out
}

pub(crate) fn snapshot(engine: &mut TerminalEngine) -> ViewSnapshot {
    let TerminalSnapshot {
        cols,
        rows,
        cells: raw_cells,
        cursor,
        colors,
        ..
    } = engine.snapshot();

    let palette16 = &colors[..16];
    let cells = raw_cells
        .into_iter()
        .map(|cell| ViewCell {
            fg: map_color(cell.fg, palette16),
            bg: map_color(cell.bg, palette16),
            ch: cell.ch,
            flags: map_flags(cell.flags),
        })
        .collect();

    ViewSnapshot {
        cols,
        rows,
        cells,
        cursor: ViewCursor {
            row: cursor.row,
            col: cursor.col,
            shape: map_cursor_shape(cursor.shape),
            visible: cursor.visible,
        },
    }
}

pub(crate) fn feed(engine: &mut TerminalEngine, bytes: &[u8]) {
    engine.feed(bytes);
}

pub(crate) fn resize(engine: &mut TerminalEngine, cols: usize, rows: usize) {
    engine.resize(cols, rows);
}

pub(crate) fn drain_events(engine: &mut TerminalEngine) -> Vec<ViewEvent> {
    engine
        .drain_events()
        .into_iter()
        .filter_map(|event| match event {
            TerminalEvent::ClipboardStore(text) => Some(ViewEvent::ClipboardStore(text)),
            TerminalEvent::Title(title) => Some(ViewEvent::Title(title)),
            TerminalEvent::ResetTitle => Some(ViewEvent::ResetTitle),
            TerminalEvent::Bell => Some(ViewEvent::Bell),
            TerminalEvent::Notification { title, body } => {
                Some(ViewEvent::Notification { title, body })
            }
            TerminalEvent::PtyWrite(bytes) => Some(ViewEvent::PtyWrite(bytes)),
            TerminalEvent::CursorBlink(blinking) => Some(ViewEvent::CursorBlink(blinking)),
            TerminalEvent::Wakeup => None,
        })
        .collect()
}

pub(crate) fn scroll(engine: &mut TerminalEngine, lines: i32) {
    engine.scroll(lines);
}

pub(crate) fn scroll_to_bottom(engine: &mut TerminalEngine) {
    engine.scroll_to_bottom();
}

pub(crate) fn start_selection(
    engine: &mut TerminalEngine,
    row: usize,
    col: usize,
    kind: ViewSelectionKind,
) {
    let kind = match kind {
        ViewSelectionKind::Simple => SelectionKind::Simple,
        ViewSelectionKind::Word => SelectionKind::Word,
        ViewSelectionKind::Line => SelectionKind::Line,
        ViewSelectionKind::Block => SelectionKind::Block,
    };
    engine.start_selection(row, col, kind);
}

pub(crate) fn update_selection(engine: &mut TerminalEngine, row: usize, col: usize) {
    engine.update_selection(row, col);
}

pub(crate) fn select_all(engine: &mut TerminalEngine) {
    engine.select_all();
}

pub(crate) fn selection_text(engine: &TerminalEngine) -> Option<String> {
    engine.selection_text()
}

pub(crate) fn search(
    engine: &mut TerminalEngine,
    query: &str,
    direction: ViewSearchDirection,
    case_sensitive: bool,
) {
    let direction = match direction {
        ViewSearchDirection::Next => SearchDirection::Next,
        ViewSearchDirection::Previous => SearchDirection::Prev,
    };
    let _ = engine.search(query, direction, case_sensitive);
}

pub(crate) fn clear_search(engine: &mut TerminalEngine) {
    engine.clear_search();
}

pub(crate) fn encode_key(engine: &TerminalEngine, key: &MappedKey) -> Option<Vec<u8>> {
    let input = KeyInput {
        key: key.key.clone(),
        text: key.text.clone(),
        ctrl: key.ctrl,
        alt: key.alt,
        shift: key.shift,
        meta: key.meta,
        platform: if key.is_mac {
            Platform::Mac
        } else {
            Platform::Other
        },
    };
    engine.encode_key(&input)
}

pub(crate) fn encode_paste(engine: &TerminalEngine, text: &str) -> Vec<u8> {
    engine.encode_paste(text)
}

fn map_mouse_button(button: ViewMouseButton) -> MouseButton {
    match button {
        ViewMouseButton::Left => MouseButton::Left,
        ViewMouseButton::Middle => MouseButton::Middle,
        ViewMouseButton::Right => MouseButton::Right,
    }
}

fn map_mouse_modifiers(modifiers: ViewMouseModifiers) -> Modifiers {
    Modifiers {
        shift: modifiers.shift,
        alt: modifiers.alt,
        ctrl: modifiers.ctrl,
        meta: false,
    }
}

pub(crate) fn encode_mouse_down(
    engine: &TerminalEngine,
    row: usize,
    col: usize,
    button: ViewMouseButton,
    modifiers: ViewMouseModifiers,
) -> Option<Vec<u8>> {
    engine.encode_mouse(&MouseInput::Down {
        row,
        col,
        button: map_mouse_button(button),
        modifiers: map_mouse_modifiers(modifiers),
    })
}

pub(crate) fn encode_mouse_up(
    engine: &TerminalEngine,
    row: usize,
    col: usize,
    button: ViewMouseButton,
    modifiers: ViewMouseModifiers,
) -> Option<Vec<u8>> {
    engine.encode_mouse(&MouseInput::Up {
        row,
        col,
        button: map_mouse_button(button),
        modifiers: map_mouse_modifiers(modifiers),
    })
}

pub(crate) fn encode_mouse_move(
    engine: &TerminalEngine,
    row: usize,
    col: usize,
    button: Option<ViewMouseButton>,
    modifiers: ViewMouseModifiers,
) -> Option<Vec<u8>> {
    engine.encode_mouse(&MouseInput::Move {
        row,
        col,
        button: button.map(map_mouse_button),
        modifiers: map_mouse_modifiers(modifiers),
    })
}

pub(crate) fn encode_mouse_wheel(
    engine: &TerminalEngine,
    row: usize,
    col: usize,
    up: bool,
    modifiers: ViewMouseModifiers,
) -> Option<Vec<u8>> {
    engine.encode_mouse(&MouseInput::Wheel {
        row,
        col,
        up,
        modifiers: map_mouse_modifiers(modifiers),
    })
}

pub(crate) fn encode_focus(engine: &TerminalEngine, focused: bool) -> Option<Vec<u8>> {
    engine.encode_focus(focused)
}

pub(crate) fn modes(engine: &TerminalEngine) -> ViewModes {
    map_modes(engine.modes())
}

pub(crate) fn clear_scrollback(engine: &mut TerminalEngine) {
    // CSI 3 J clears the saved scrollback lines in alacritty_terminal.
    engine.feed(b"\x1b[3J");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{Mods, map_keystroke};
    use crate::model::{ViewColor, ViewFlags};
    use lilac_term::{Osc52Policy, TerminalConfig};

    fn test_engine() -> TerminalEngine {
        TerminalEngine::new(TerminalConfig {
            cols: 20,
            rows: 4,
            scrollback: 100,
            osc52: Osc52Policy::OnlyCopy,
        })
    }

    fn mods(ctrl: bool, alt: bool, shift: bool, platform: bool) -> Mods {
        Mods {
            control: ctrl,
            alt,
            shift,
            platform,
        }
    }

    #[test]
    fn ctrl_c_is_sent_and_shift_enter_uses_kitty_when_enabled() {
        let mut engine = test_engine();
        let ctrl_c = map_keystroke("c", Some("c"), mods(true, false, false, false), false);
        assert_eq!(encode_key(&engine, &ctrl_c), Some(vec![0x03]));

        // Legacy mode: plain Enter is CR, Shift+Enter is also CR.
        let enter = map_keystroke("enter", None, Mods::none(), false);
        assert_eq!(encode_key(&engine, &enter), Some(vec![b'\r']));
        let shift_enter = map_keystroke("enter", None, mods(false, false, true, false), false);
        assert_eq!(encode_key(&engine, &shift_enter), Some(vec![b'\r']));

        // Enable Kitty disambiguate flag: Shift+Enter becomes CSI 13;2 u.
        engine.feed(b"\x1b[>1u");
        assert_eq!(
            encode_key(&engine, &shift_enter),
            Some(b"\x1b[13;2u".to_vec())
        );
        assert_eq!(encode_key(&engine, &enter), Some(vec![b'\r']));
    }

    #[test]
    fn paste_respects_bracketed_paste_mode() {
        let mut engine = test_engine();
        assert_eq!(encode_paste(&engine, "a\nb\r\nc"), b"a\rb\rc".to_vec());
        engine.feed(b"\x1b[?2004h");
        assert_eq!(
            encode_paste(&engine, "a\nb\0c"),
            b"\x1b[200~a\rbc\x1b[201~".to_vec()
        );
    }

    #[test]
    fn snapshot_maps_defaults_flags_and_ansi_palette() {
        let mut engine = test_engine();
        engine.feed(b"Hi\x1b[1;31mX\x1b[0m\x1b[4mU\x1b[0m");
        let snap = snapshot(&mut engine);
        assert_eq!(snap.cols, 20);
        assert_eq!(snap.rows, 4);
        let h = snap.cell(0, 0).unwrap();
        assert_eq!(h.ch, "H");
        assert_eq!(h.fg, ViewColor::DefaultFg);
        assert_eq!(h.bg, ViewColor::DefaultBg);
        assert_eq!(h.flags, ViewFlags::NONE);

        let x = snap.cell(0, 2).unwrap();
        assert_eq!(x.ch, "X");
        assert_eq!(x.fg, ViewColor::Named(1));
        assert!(x.flags.contains(ViewFlags::BOLD));

        // Inverse video is already applied by the core: default fg/bg swap.
        engine.feed(b"\r\n\x1b[7mI\x1b[0m");
        let snap = snapshot(&mut engine);
        let inverse = snap.cell(1, 0).unwrap();
        assert_eq!(inverse.ch, "I");
        assert_eq!(inverse.fg, ViewColor::DefaultBg);
        assert_eq!(inverse.bg, ViewColor::DefaultFg);
    }

    #[test]
    fn snapshot_maps_wide_chars_and_spacers() {
        let mut engine = test_engine();
        engine.feed("你a".as_bytes());
        let snap = snapshot(&mut engine);
        let wide = snap.cell(0, 0).unwrap();
        assert_eq!(wide.ch, "你");
        assert!(wide.flags.contains(ViewFlags::WIDE));
        let spacer = snap.cell(0, 1).unwrap();
        assert!(spacer.flags.contains(ViewFlags::WIDE_SPACER));
        let a = snap.cell(0, 2).unwrap();
        assert_eq!(a.ch, "a");
    }

    #[test]
    fn events_clipboard_title_bell_ptywrite() {
        let mut engine = test_engine();
        engine.feed(b"\x1b]52;c;aGVsbG8=\x07");
        engine.feed(b"\x1b]2;My Title\x07");
        engine.feed(b"\x07");
        engine.feed(b"\x1b[c");
        let events = drain_events(&mut engine);
        assert!(events.contains(&ViewEvent::ClipboardStore("hello".into())));
        assert!(events.contains(&ViewEvent::Title("My Title".into())));
        assert!(events.contains(&ViewEvent::Bell));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ViewEvent::PtyWrite(bytes) if !bytes.is_empty()))
        );
    }

    #[test]
    fn selection_and_search_forward_to_engine() {
        let mut engine = test_engine();
        engine.feed(b"hello world\r\nsecond line");
        start_selection(&mut engine, 0, 0, ViewSelectionKind::Simple);
        update_selection(&mut engine, 0, 4);
        assert_eq!(selection_text(&engine).as_deref(), Some("hello"));

        search(&mut engine, "second", ViewSearchDirection::Next, true);
        let snap = snapshot(&mut engine);
        let row1_has_match = (0..20).any(|col| {
            snap.cell(1, col)
                .is_some_and(|cell| cell.flags.contains(ViewFlags::SEARCH_MATCH))
        });
        assert!(row1_has_match, "expected search_match flags on row 1");
        clear_search(&mut engine);
        let snap = snapshot(&mut engine);
        let any_match = (0..4).any(|row| {
            (0..20).any(|col| {
                snap.cell(row, col)
                    .is_some_and(|cell| cell.flags.contains(ViewFlags::SEARCH_MATCH))
            })
        });
        assert!(!any_match);
    }

    #[test]
    fn mouse_requires_tracking_mode_and_reports_sgr() {
        let mut engine = test_engine();
        let mouse_mods = ViewMouseModifiers::default();
        assert_eq!(
            encode_mouse_down(&engine, 0, 0, ViewMouseButton::Left, mouse_mods),
            None
        );
        assert!(!modes(&engine).mouse_mode());
        engine.feed(b"\x1b[?1000h\x1b[?1006h");
        assert!(modes(&engine).mouse_mode());
        assert!(modes(&engine).contains(ViewModes::SGR_MOUSE));
        let down = encode_mouse_down(&engine, 0, 0, ViewMouseButton::Left, mouse_mods).unwrap();
        assert_eq!(down, b"\x1b[<0;1;1M".to_vec());
        let up = encode_mouse_up(&engine, 0, 0, ViewMouseButton::Left, mouse_mods).unwrap();
        assert_eq!(up, b"\x1b[<0;1;1m".to_vec());
        let wheel = encode_mouse_wheel(&engine, 2, 3, true, mouse_mods).unwrap();
        assert_eq!(wheel, b"\x1b[<64;4;3M".to_vec());
    }

    #[test]
    fn scroll_and_focus_forward_to_engine() {
        let mut engine = test_engine();
        assert_eq!(encode_focus(&engine, true), None);
        engine.feed(b"\x1b[?1004h");
        assert_eq!(encode_focus(&engine, true), Some(b"\x1b[I".to_vec()));
        assert_eq!(encode_focus(&engine, false), Some(b"\x1b[O".to_vec()));

        scroll(&mut engine, 3);
        scroll_to_bottom(&mut engine);
        clear_scrollback(&mut engine);
        resize(&mut engine, 30, 10);
        let snap = snapshot(&mut engine);
        assert_eq!((snap.cols, snap.rows), (30, 10));
    }
}
