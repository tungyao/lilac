use super::*;
use base64::Engine as _;

fn new_engine(cols: usize, rows: usize) -> TerminalEngine {
    TerminalEngine::new(TerminalConfig {
        cols,
        rows,
        scrollback: 200,
        osc52: Osc52Policy::OnlyCopy,
    })
}

fn row_text(snapshot: &TerminalSnapshot, row: usize) -> String {
    let mut text = String::new();
    for col in 0..snapshot.cols {
        let cell = snapshot.cell(row, col).expect("cell in bounds");
        if cell.flags.wide_spacer {
            continue;
        }
        text.push_str(&cell.ch);
    }
    text.trim_end().to_owned()
}

fn cell_text(snapshot: &TerminalSnapshot, row: usize, col: usize) -> String {
    snapshot.cell(row, col).expect("cell in bounds").ch.clone()
}

fn key(name: &str) -> KeyInput {
    KeyInput::new(name)
}

fn drain(engine: &mut TerminalEngine) -> Vec<TerminalEvent> {
    engine.drain_events()
}

fn pty_writes(events: &[TerminalEvent]) -> Vec<Vec<u8>> {
    events
        .iter()
        .filter_map(|event| match event {
            TerminalEvent::PtyWrite(bytes) => Some(bytes.clone()),
            _ => None,
        })
        .collect()
}

fn clipboard_stores(events: &[TerminalEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            TerminalEvent::ClipboardStore(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn engine_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<TerminalEngine>();
}

#[test]
fn basic_text_cursor_clear_and_erase() {
    let mut engine = new_engine(20, 5);
    engine.feed(b"hello");
    let snapshot = engine.snapshot();
    assert_eq!(row_text(&snapshot, 0), "hello");
    assert_eq!(snapshot.cursor.row, 0);
    assert_eq!(snapshot.cursor.col, 5);
    assert!(snapshot.cursor.visible);
    assert_eq!(snapshot.cursor.shape, CursorShape::Block);

    engine.feed(b"\r\nworld");
    let snapshot = engine.snapshot();
    assert_eq!(row_text(&snapshot, 0), "hello");
    assert_eq!(row_text(&snapshot, 1), "world");
    assert_eq!(snapshot.cursor.row, 1);
    assert_eq!(snapshot.cursor.col, 5);

    // Hide and show cursor (DECTCEM).
    engine.feed(b"\x1b[?25l");
    let snapshot = engine.snapshot();
    assert!(!snapshot.modes.show_cursor);
    assert!(!snapshot.cursor.visible);
    engine.feed(b"\x1b[?25h");
    assert!(engine.snapshot().cursor.visible);

    // Cursor position and erase line.
    engine.feed(b"\x1b[2;1H\x1b[2K");
    let snapshot = engine.snapshot();
    assert_eq!(row_text(&snapshot, 1), "");
    assert_eq!(snapshot.cursor.row, 1);
    assert_eq!(snapshot.cursor.col, 0);

    // Clear screen.
    engine.feed(b"\x1b[2J");
    let snapshot = engine.snapshot();
    assert_eq!(row_text(&snapshot, 0), "");
    assert_eq!(row_text(&snapshot, 1), "");

    // Cursor shape (DECSCUSR: blinking underline).
    engine.feed(b"\x1b[3 q");
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.cursor.shape, CursorShape::Underline);
    assert!(snapshot.cursor.blinking);
}

#[test]
fn scrollback_scroll_and_bottom() {
    let mut engine = new_engine(20, 3);
    engine.feed(b"line0\r\nline1\r\nline2\r\nline3\r\nline4");
    let snapshot = engine.snapshot();
    assert!(snapshot.history_size >= 2);
    assert_eq!(snapshot.display_offset, 0);
    assert_eq!(row_text(&snapshot, 2), "line4");
    assert_eq!(snapshot.cells.len(), snapshot.cols * snapshot.rows);

    engine.scroll(1);
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.display_offset, 1);
    assert_eq!(row_text(&snapshot, 0), "line1");
    assert_eq!(row_text(&snapshot, 1), "line2");
    assert_eq!(snapshot.cursor.row, 2);
    assert!(
        !snapshot.cursor.visible,
        "cursor hidden when scrolled into history"
    );

    engine.scroll(1000);
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.display_offset, snapshot.history_size);

    engine.scroll(-1);
    assert_eq!(engine.snapshot().display_offset, snapshot.history_size - 1);

    engine.scroll_to_bottom();
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.display_offset, 0);
    assert_eq!(row_text(&snapshot, 2), "line4");
}

#[test]
fn alternate_screen_isolated_from_primary() {
    let mut engine = new_engine(10, 3);
    engine.feed(b"main");
    assert!(!engine.modes().alternate_screen);

    engine.feed(b"\x1b[?1049h\x1b[H");
    assert!(engine.modes().alternate_screen);
    let snapshot = engine.snapshot();
    assert!(snapshot.modes.alternate_screen);
    assert_eq!(row_text(&snapshot, 0), "");

    engine.feed(b"alt");
    let snapshot = engine.snapshot();
    assert_eq!(row_text(&snapshot, 0), "alt");

    engine.feed(b"\x1b[?1049l");
    let snapshot = engine.snapshot();
    assert!(!snapshot.modes.alternate_screen);
    assert_eq!(row_text(&snapshot, 0), "main");
}

#[test]
fn resize_reflows_and_clamps_dimensions() {
    let mut engine = new_engine(10, 3);
    engine.feed(b"hello\r\nworld");
    engine.resize(5, 2);
    let snapshot = engine.snapshot();
    assert_eq!((snapshot.cols, snapshot.rows), (5, 2));
    assert_eq!(snapshot.cells.len(), 10);

    engine.resize(0, 0);
    let snapshot = engine.snapshot();
    assert_eq!((snapshot.cols, snapshot.rows), (2, 1));
    assert_eq!(snapshot.cells.len(), 2);

    engine.resize(20, 4);
    let snapshot = engine.snapshot();
    assert_eq!((snapshot.cols, snapshot.rows), (20, 4));
    assert_eq!(snapshot.cells.len(), 80);
}

#[test]
fn colors_ansi_256_truecolor_defaults_and_inverse() {
    let mut engine = new_engine(20, 3);
    let default_fg = Rgb::from_u32(0x2A2440);
    let default_bg = Rgb::from_u32(0xFCFAFF);

    engine.feed(b"\x1b[31mA\x1b[0mB");
    let snapshot = engine.snapshot();
    let cell_a = snapshot.cell(0, 0).expect("cell");
    assert_eq!(cell_a.fg, CellColor::Rgb(snapshot.colors[1]));
    assert_eq!(cell_a.fg, CellColor::Rgb(Rgb::from_u32(0xD6455D)));
    assert_eq!(cell_a.bg, CellColor::DefaultBg);
    let cell_b = snapshot.cell(0, 1).expect("cell");
    assert_eq!(cell_b.fg, CellColor::DefaultFg);
    assert_eq!(cell_b.bg, CellColor::DefaultBg);
    assert_eq!(cell_b.fg_rgb(&snapshot), default_fg);
    assert_eq!(cell_b.bg_rgb(&snapshot), default_bg);

    // True color + bold.
    engine.feed(b"\x1b[2J\x1b[H\x1b[1;38;2;12;34;56;48;2;1;2;3mX");
    let snapshot = engine.snapshot();
    let cell = snapshot.cell(0, 0).expect("cell");
    assert_eq!(cell.ch, "X");
    assert_eq!(cell.fg, CellColor::Rgb(Rgb::new(12, 34, 56)));
    assert_eq!(cell.bg, CellColor::Rgb(Rgb::new(1, 2, 3)));
    assert!(cell.flags.bold);

    // 256-color indexed.
    engine.feed(b"\x1b[2J\x1b[H\x1b[38;5;196;48;5;232mX");
    let snapshot = engine.snapshot();
    let cell = snapshot.cell(0, 0).expect("cell");
    assert_eq!(cell.fg, CellColor::Rgb(Rgb::new(255, 0, 0)));
    assert_eq!(cell.bg, CellColor::Rgb(Rgb::new(8, 8, 8)));
    assert_eq!(snapshot.colors[196], Rgb::new(255, 0, 0));
    assert_eq!(snapshot.colors[232], Rgb::new(8, 8, 8));

    // Bright ANSI + flag styles.
    engine.feed(b"\x1b[0m\x1b[2J\x1b[H\x1b[91;3;4;9mY");
    let snapshot = engine.snapshot();
    let cell = snapshot.cell(0, 0).expect("cell");
    assert_eq!(cell.fg, CellColor::Rgb(snapshot.colors[9]));
    assert!(cell.flags.italic);
    assert!(cell.flags.underline);
    assert!(cell.flags.strikeout);

    // Inverse swaps foreground and background.
    engine.feed(b"\x1b[0m\x1b[2J\x1b[H\x1b[7;31mI");
    let snapshot = engine.snapshot();
    let cell = snapshot.cell(0, 0).expect("cell");
    assert!(cell.flags.inverse);
    assert_eq!(cell.fg, CellColor::DefaultBg);
    assert_eq!(cell.bg, CellColor::Rgb(snapshot.colors[1]));
    assert_eq!(cell.fg_rgb(&snapshot), default_bg);

    // OSC 4 palette override and OSC 10/11 default color overrides.
    engine.feed(
        b"\x1b[0m\x1b]4;1;#112233\x07\x1b]10;#010203\x07\x1b]11;#040506\x07\x1b[2J\x1b[H\x1b[31mA",
    );
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.colors[1], Rgb::new(0x11, 0x22, 0x33));
    assert_eq!(snapshot.default_fg, Rgb::new(1, 2, 3));
    assert_eq!(snapshot.default_bg, Rgb::new(4, 5, 6));
    let cell = snapshot.cell(0, 0).expect("cell");
    assert_eq!(cell.fg, CellColor::Rgb(Rgb::new(0x11, 0x22, 0x33)));
    assert_eq!(cell.bg, CellColor::DefaultBg);
    assert_eq!(cell.bg_rgb(&snapshot), Rgb::new(4, 5, 6));
}

#[test]
fn wide_cjk_and_emoji_cells() {
    let mut engine = new_engine(10, 2);
    engine.feed("你好A".as_bytes());
    let snapshot = engine.snapshot();
    let nihao_0 = snapshot.cell(0, 0).expect("cell");
    assert_eq!(nihao_0.ch, "你");
    assert!(nihao_0.flags.wide);
    assert!(!nihao_0.flags.wide_spacer);
    let spacer_1 = snapshot.cell(0, 1).expect("cell");
    assert!(spacer_1.flags.wide_spacer);
    assert_eq!(cell_text(&snapshot, 0, 2), "好");
    assert!(snapshot.cell(0, 2).expect("cell").flags.wide);
    assert!(snapshot.cell(0, 3).expect("cell").flags.wide_spacer);
    assert_eq!(cell_text(&snapshot, 0, 4), "A");
    assert_eq!(snapshot.cursor.col, 5);

    // A wide char that does not fit at the last column wraps to the next line.
    let mut engine = new_engine(5, 2);
    engine.feed("abcd你".as_bytes());
    let snapshot = engine.snapshot();
    assert!(snapshot.cell(0, 4).expect("cell").flags.wide_spacer);
    assert!(snapshot.cell(0, 4).expect("cell").flags.wrapline);
    assert_eq!(cell_text(&snapshot, 1, 0), "你");
    assert!(snapshot.cell(1, 0).expect("cell").flags.wide);
    assert!(snapshot.cell(1, 1).expect("cell").flags.wide_spacer);

    // Emoji wide cell should not panic.
    let mut engine = new_engine(10, 2);
    engine.feed("🙂x".as_bytes());
    let snapshot = engine.snapshot();
    assert_eq!(cell_text(&snapshot, 0, 0), "🙂");
    assert!(snapshot.cell(0, 0).expect("cell").flags.wide);
    assert!(snapshot.cell(0, 1).expect("cell").flags.wide_spacer);
    assert_eq!(cell_text(&snapshot, 0, 2), "x");
}

#[test]
fn title_bell_and_pty_replies() {
    let mut engine = new_engine(20, 3);
    engine.feed(b"\x1b]2;My Title\x07");
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.title.as_deref(), Some("My Title"));
    let events = drain(&mut engine);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TerminalEvent::Title(t) if t == "My Title"))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TerminalEvent::Wakeup))
    );

    // ST-terminated OSC 0 title.
    engine.feed(b"\x1b]0;Second\x1b\\");
    assert_eq!(engine.snapshot().title.as_deref(), Some("Second"));

    // Title stack push/pop and ResetTitle when popping an unset title.
    engine.feed(b"\x1b[22;0t\x1b]2;Temp\x07\x1b[23;0t");
    assert_eq!(engine.snapshot().title.as_deref(), Some("Second"));
    let events = drain(&mut engine);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TerminalEvent::Title(t) if t == "Temp"))
    );

    let mut reset_engine = new_engine(20, 3);
    reset_engine.feed(b"\x1b[22;0t\x1b[23;0t");
    let events = drain(&mut reset_engine);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TerminalEvent::ResetTitle))
    );
    assert_eq!(reset_engine.snapshot().title, None);

    // OSC 8 hyperlink metadata reaches snapshot cells.
    engine.feed(b"\x1b]8;;https://example.com\x1b\\L\x1b]8;;\x1b\\");
    let snapshot = engine.snapshot();
    let link_cell = snapshot.cell(0, 2).expect("some cell");
    let found_link = (0..snapshot.cols)
        .filter_map(|col| snapshot.cell(0, col))
        .any(|cell| cell.ch == "L" && cell.hyperlink.as_deref() == Some("https://example.com"));
    assert!(
        found_link,
        "linked cell not found; sample cell: {link_cell:?}"
    );

    // Bell (the BEL terminating an OSC is not a bell).
    engine.feed(b"a\x07b");
    let events = drain(&mut engine);
    let bells = events
        .iter()
        .filter(|event| matches!(event, TerminalEvent::Bell))
        .count();
    assert_eq!(bells, 1);

    // DA and DSR replies become PtyWrite events.
    engine.feed(b"\x1b[c");
    let writes = pty_writes(&drain(&mut engine));
    assert!(writes.iter().any(|bytes| bytes == b"\x1b[?6c"));
    engine.feed(b"\x1b[2;3H\x1b[6n");
    let writes = pty_writes(&drain(&mut engine));
    assert!(writes.iter().any(|bytes| bytes == b"\x1b[2;3R"));

    // Color queries reply with the effective default colors.
    engine.feed(b"\x1b]10;?\x07\x1b]11;?\x07");
    let writes = pty_writes(&drain(&mut engine));
    assert!(
        writes
            .iter()
            .any(|bytes| bytes == b"\x1b]10;rgb:2a2a/2424/4040\x07")
    );
    assert!(
        writes
            .iter()
            .any(|bytes| bytes == b"\x1b]11;rgb:fcfc/fafa/ffff\x07")
    );

    // Cursor blink reporting.
    engine.feed(b"\x1b[?12h");
    let events = drain(&mut engine);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TerminalEvent::CursorBlink(true)))
    );
    engine.feed(b"\x1b[?12l");
    let events = drain(&mut engine);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TerminalEvent::CursorBlink(false)))
    );
}

#[test]
fn notifications_osc_9_and_777() {
    let mut engine = new_engine(20, 3);
    engine.feed(b"\x1b]9;Hello\x07");
    let events = drain(&mut engine);
    assert!(events.iter().any(|event| matches!(
        event,
        TerminalEvent::Notification { title: None, body } if body == "Hello"
    )));

    engine.feed(b"\x1b]9;a;b\x1b\\");
    let events = drain(&mut engine);
    assert!(events.iter().any(|event| matches!(
        event,
        TerminalEvent::Notification { title: None, body } if body == "a;b"
    )));

    engine.feed("\x1b]777;notify;构建;完成\x07".as_bytes());
    let events = drain(&mut engine);
    assert!(events.iter().any(|event| matches!(
        event,
        TerminalEvent::Notification { title: Some(title), body } if title == "构建" && body == "完成"
    )));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TerminalEvent::Bell))
    );

    // ConEmu numeric OSC 9 commands and empty bodies are not notifications.
    engine.feed(b"\x1b]9;4;1;50\x07\x1b]9;9;/tmp\x07\x1b]9;\x07\x1b]9;   \x07\x1b]777;preexec\x07");
    let events = drain(&mut engine);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TerminalEvent::Notification { .. }))
    );

    // Split across chunks and ST terminated.
    engine.feed(b"\x1b]777;noti");
    engine.feed(b"fy;T;");
    engine.feed(b"B\x1b");
    engine.feed(b"\\");
    let events = drain(&mut engine);
    assert!(events.iter().any(|event| matches!(
        event,
        TerminalEvent::Notification { title: Some(title), body } if title == "T" && body == "B"
    )));
}

#[test]
fn osc52_store_bel_st_long_and_only_copy() {
    let mut engine = new_engine(20, 3);

    engine.feed(b"\x1b]52;c;aGVsbG8=\x07");
    let events = drain(&mut engine);
    assert_eq!(clipboard_stores(&events), vec!["hello".to_owned()]);

    engine.feed(b"\x1b]52;c;d29ybGQ=\x1b\\");
    let events = drain(&mut engine);
    assert_eq!(clipboard_stores(&events), vec!["world".to_owned()]);

    // >1 KiB base64 payload, split across feed chunks.
    let long = "A".repeat(1500);
    let encoded = base64::engine::general_purpose::STANDARD.encode(long.as_bytes());
    assert!(encoded.len() > 1024);
    let sequence = format!("\x1b]52;c;{encoded}\x07");
    let bytes = sequence.as_bytes();
    let midpoint = bytes.len() / 2;
    engine.feed(&bytes[..midpoint]);
    engine.feed(&bytes[midpoint..]);
    let events = drain(&mut engine);
    assert_eq!(clipboard_stores(&events), vec![long]);

    // OSC 52 read must be denied with OnlyCopy (no PtyWrite response).
    engine.feed(b"\x1b]52;c;?\x07");
    let events = drain(&mut engine);
    assert!(clipboard_stores(&events).is_empty());
    assert!(pty_writes(&events).is_empty());

    // Primary selection writes are ignored (clipboard only).
    engine.feed(b"\x1b]52;p;aGVsbG8=\x07");
    let events = drain(&mut engine);
    assert!(clipboard_stores(&events).is_empty());

    // Explicit Disabled policy denies writes.
    let mut disabled = TerminalEngine::new(TerminalConfig {
        cols: 20,
        rows: 3,
        scrollback: 100,
        osc52: Osc52Policy::Disabled,
    });
    disabled.feed(b"\x1b]52;c;aGVsbG8=\x07");
    let events = drain(&mut disabled);
    assert!(clipboard_stores(&events).is_empty());
    assert_eq!(disabled.osc52_policy(), Osc52Policy::Disabled);
}

#[test]
fn paste_encoding_and_bracketed_paste() {
    let mut engine = new_engine(20, 3);
    assert_eq!(engine.encode_paste("a\r\nb\nc\rd\0e"), b"a\rb\rc\rde");
    assert_eq!(engine.encode_paste(""), b"");

    engine.feed(b"\x1b[?2004h");
    assert!(engine.modes().bracketed_paste);
    assert_eq!(engine.encode_paste("x\ny"), b"\x1b[200~x\ry\x1b[201~");
    assert_eq!(engine.encode_paste("a\r\nb"), b"\x1b[200~a\rb\x1b[201~");

    engine.feed(b"\x1b[?2004l");
    assert!(!engine.modes().bracketed_paste);
    assert_eq!(engine.encode_paste("x\ny"), b"x\ry");
}

#[test]
fn legacy_key_table() {
    let mut engine = new_engine(20, 3);

    assert_eq!(engine.encode_key(&key("enter")), Some(b"\r".to_vec()));
    assert_eq!(engine.encode_key(&key("tab")), Some(b"\t".to_vec()));
    let mut shift_tab = key("tab");
    shift_tab.shift = true;
    assert_eq!(engine.encode_key(&shift_tab), Some(b"\x1b[Z".to_vec()));
    assert_eq!(engine.encode_key(&key("escape")), Some(vec![0x1b]));
    assert_eq!(engine.encode_key(&key("space")), Some(b" ".to_vec()));

    assert_eq!(engine.encode_key(&key("backspace")), Some(vec![0x7f]));
    let mut ctrl_backspace = key("backspace");
    ctrl_backspace.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_backspace), Some(vec![0x08]));
    engine.set_backspace_ctrl_h(true);
    assert!(engine.backspace_ctrl_h());
    assert_eq!(engine.encode_key(&key("backspace")), Some(vec![0x08]));
    assert_eq!(engine.encode_key(&ctrl_backspace), Some(vec![0x7f]));
    engine.set_backspace_ctrl_h(false);

    // Arrows, normal and application cursor mode.
    assert_eq!(engine.encode_key(&key("up")), Some(b"\x1b[A".to_vec()));
    assert_eq!(engine.encode_key(&key("down")), Some(b"\x1b[B".to_vec()));
    assert_eq!(engine.encode_key(&key("right")), Some(b"\x1b[C".to_vec()));
    assert_eq!(engine.encode_key(&key("left")), Some(b"\x1b[D".to_vec()));
    engine.feed(b"\x1b[?1h");
    assert!(engine.modes().app_cursor);
    assert_eq!(engine.encode_key(&key("up")), Some(b"\x1bOA".to_vec()));
    assert_eq!(engine.encode_key(&key("left")), Some(b"\x1bOD".to_vec()));
    let mut shift_up = key("up");
    shift_up.shift = true;
    assert_eq!(engine.encode_key(&shift_up), Some(b"\x1b[1;2A".to_vec()));
    let mut ctrl_alt_down = key("down");
    ctrl_alt_down.ctrl = true;
    ctrl_alt_down.alt = true;
    assert_eq!(
        engine.encode_key(&ctrl_alt_down),
        Some(b"\x1b[1;7B".to_vec())
    );
    engine.feed(b"\x1b[?1l");

    // Navigation keys.
    assert_eq!(engine.encode_key(&key("home")), Some(b"\x1b[H".to_vec()));
    assert_eq!(engine.encode_key(&key("end")), Some(b"\x1b[F".to_vec()));
    assert_eq!(engine.encode_key(&key("insert")), Some(b"\x1b[2~".to_vec()));
    assert_eq!(engine.encode_key(&key("delete")), Some(b"\x1b[3~".to_vec()));
    assert_eq!(engine.encode_key(&key("pageup")), Some(b"\x1b[5~".to_vec()));
    assert_eq!(
        engine.encode_key(&key("pagedown")),
        Some(b"\x1b[6~".to_vec())
    );
    let mut shift_delete = key("delete");
    shift_delete.shift = true;
    assert_eq!(
        engine.encode_key(&shift_delete),
        Some(b"\x1b[3;2~".to_vec())
    );
    engine.feed(b"\x1b[?1h");
    assert_eq!(engine.encode_key(&key("home")), Some(b"\x1bOH".to_vec()));
    assert_eq!(engine.encode_key(&key("end")), Some(b"\x1bOF".to_vec()));
    engine.feed(b"\x1b[?1l");

    // Function keys.
    let fkeys: [(&str, &[u8]); 12] = [
        ("f1", b"\x1bOP"),
        ("f2", b"\x1bOQ"),
        ("f3", b"\x1bOR"),
        ("f4", b"\x1bOS"),
        ("f5", b"\x1b[15~"),
        ("f6", b"\x1b[17~"),
        ("f7", b"\x1b[18~"),
        ("f8", b"\x1b[19~"),
        ("f9", b"\x1b[20~"),
        ("f10", b"\x1b[21~"),
        ("f11", b"\x1b[23~"),
        ("f12", b"\x1b[24~"),
    ];
    for (name, expected) in fkeys {
        assert_eq!(
            engine.encode_key(&key(name)),
            Some(expected.to_vec()),
            "{name}"
        );
    }
    let mut shift_f5 = key("f5");
    shift_f5.shift = true;
    assert_eq!(engine.encode_key(&shift_f5), Some(b"\x1b[15;2~".to_vec()));

    // Control combinations.
    let mut ctrl_c = key("c");
    ctrl_c.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_c), Some(vec![0x03]));
    let mut ctrl_a = key("a");
    ctrl_a.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_a), Some(vec![0x01]));
    let mut ctrl_space = key("space");
    ctrl_space.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_space), Some(vec![0x00]));
    let mut ctrl_bracket = key("[");
    ctrl_bracket.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_bracket), Some(vec![0x1b]));
    let mut ctrl_backslash = key("\\");
    ctrl_backslash.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_backslash), Some(vec![0x1c]));

    // Alt as ESC prefix and plain text.
    let mut alt_a = key("a");
    alt_a.alt = true;
    assert_eq!(engine.encode_key(&alt_a), Some(b"\x1ba".to_vec()));
    let mut alt_shift_a = key("a");
    alt_shift_a.alt = true;
    alt_shift_a.shift = true;
    alt_shift_a.text = Some("A".into());
    assert_eq!(engine.encode_key(&alt_shift_a), Some(b"\x1bA".to_vec()));
    let mut shift_a = key("a");
    shift_a.shift = true;
    assert_eq!(engine.encode_key(&shift_a), Some(b"A".to_vec()));

    let mut alt_enter = key("enter");
    alt_enter.alt = true;
    assert_eq!(engine.encode_key(&alt_enter), Some(b"\x1b\r".to_vec()));

    let mut unicode = key("process");
    unicode.text = Some("你好".into());
    assert_eq!(
        engine.encode_key(&unicode),
        Some("你好".as_bytes().to_vec())
    );

    let mut meta_a = key("a");
    meta_a.meta = true;
    assert_eq!(engine.encode_key(&meta_a), None);
}

#[test]
fn kitty_keyboard_protocol_table() {
    let mut engine = new_engine(20, 3);
    engine.feed(b"\x1b[>1u");
    let modes = engine.modes();
    assert!(modes.kitty_keyboard);
    assert_eq!(modes.kitty_keyboard_flags, 1);

    // Report mode query.
    engine.feed(b"\x1b[?u");
    let writes = pty_writes(&drain(&mut engine));
    assert!(writes.iter().any(|bytes| bytes == b"\x1b[?1u"));

    assert_eq!(
        engine.encode_key(&key("escape")),
        Some(b"\x1b[27u".to_vec())
    );
    assert_eq!(engine.encode_key(&key("enter")), Some(b"\r".to_vec()));
    assert_eq!(engine.encode_key(&key("tab")), Some(b"\t".to_vec()));
    assert_eq!(engine.encode_key(&key("backspace")), Some(vec![0x7f]));
    assert_eq!(engine.encode_key(&key("space")), Some(b" ".to_vec()));

    let mut shift_enter = key("enter");
    shift_enter.shift = true;
    assert_eq!(
        engine.encode_key(&shift_enter),
        Some(b"\x1b[13;2u".to_vec())
    );
    let mut ctrl_enter = key("enter");
    ctrl_enter.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_enter), Some(b"\x1b[13;5u".to_vec()));
    let mut alt_enter = key("enter");
    alt_enter.alt = true;
    assert_eq!(engine.encode_key(&alt_enter), Some(b"\x1b[13;3u".to_vec()));
    let mut ctrl_shift_enter = key("enter");
    ctrl_shift_enter.ctrl = true;
    ctrl_shift_enter.shift = true;
    assert_eq!(
        engine.encode_key(&ctrl_shift_enter),
        Some(b"\x1b[13;6u".to_vec())
    );

    let mut shift_tab = key("tab");
    shift_tab.shift = true;
    assert_eq!(engine.encode_key(&shift_tab), Some(b"\x1b[9;2u".to_vec()));
    let mut ctrl_tab = key("tab");
    ctrl_tab.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_tab), Some(b"\x1b[9;5u".to_vec()));

    let mut ctrl_backspace = key("backspace");
    ctrl_backspace.ctrl = true;
    assert_eq!(
        engine.encode_key(&ctrl_backspace),
        Some(b"\x1b[127;5u".to_vec())
    );
    let mut alt_backspace = key("backspace");
    alt_backspace.alt = true;
    assert_eq!(
        engine.encode_key(&alt_backspace),
        Some(b"\x1b[127;3u".to_vec())
    );

    let mut ctrl_space = key("space");
    ctrl_space.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_space), Some(b"\x1b[32;5u".to_vec()));
    let mut alt_space = key("space");
    alt_space.alt = true;
    assert_eq!(engine.encode_key(&alt_space), Some(b"\x1b[32;3u".to_vec()));
    let mut shift_space = key("space");
    shift_space.shift = true;
    assert_eq!(engine.encode_key(&shift_space), Some(b" ".to_vec()));

    let mut ctrl_c = key("c");
    ctrl_c.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_c), Some(b"\x1b[99;5u".to_vec()));
    let mut ctrl_shift_c = key("c");
    ctrl_shift_c.ctrl = true;
    ctrl_shift_c.shift = true;
    ctrl_shift_c.text = Some("C".into());
    assert_eq!(
        engine.encode_key(&ctrl_shift_c),
        Some(b"\x1b[99;6u".to_vec())
    );
    let mut ctrl_upper_a = key("A");
    ctrl_upper_a.ctrl = true;
    assert_eq!(
        engine.encode_key(&ctrl_upper_a),
        Some(b"\x1b[97;5u".to_vec())
    );
    let mut alt_a = key("a");
    alt_a.alt = true;
    assert_eq!(engine.encode_key(&alt_a), Some(b"\x1b[97;3u".to_vec()));
    let mut ctrl_alt_a = key("a");
    ctrl_alt_a.ctrl = true;
    ctrl_alt_a.alt = true;
    assert_eq!(engine.encode_key(&ctrl_alt_a), Some(b"\x1b[97;7u".to_vec()));
    let mut meta_a = key("a");
    meta_a.meta = true;
    assert_eq!(engine.encode_key(&meta_a), Some(b"\x1b[97;9u".to_vec()));

    let mut ctrl_bracket = key("]");
    ctrl_bracket.ctrl = true;
    assert_eq!(
        engine.encode_key(&ctrl_bracket),
        Some(b"\x1b[93;5u".to_vec())
    );

    // Shift+letter without ctrl/alt stays plain text.
    let mut shift_a = key("a");
    shift_a.shift = true;
    shift_a.text = Some("A".into());
    assert_eq!(engine.encode_key(&shift_a), Some(b"A".to_vec()));

    // Functional keys keep their legacy forms.
    let mut shift_up = key("up");
    shift_up.shift = true;
    assert_eq!(engine.encode_key(&shift_up), Some(b"\x1b[1;2A".to_vec()));

    // CSI = flags ; 1 u replaces active flags (stack unchanged); CSI > u
    // pushes and CSI < u pops back to the previous stack entry.
    engine.feed(b"\x1b[=5;1u");
    assert_eq!(engine.modes().kitty_keyboard_flags, 5);
    engine.feed(b"\x1b[>2u");
    assert_eq!(engine.modes().kitty_keyboard_flags, 2);
    engine.feed(b"\x1b[<u");
    assert_eq!(engine.modes().kitty_keyboard_flags, 1);
    engine.feed(b"\x1b[<u");
    assert_eq!(engine.modes().kitty_keyboard_flags, 0);
    assert!(!engine.modes().kitty_keyboard);
    assert_eq!(engine.encode_key(&ctrl_c), Some(vec![0x03]));
}

#[test]
fn sgr_mouse_reporting_table() {
    let mut engine = new_engine(20, 5);
    let down_left = MouseInput::Down {
        row: 0,
        col: 0,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    assert_eq!(engine.encode_mouse(&down_left), None);

    engine.feed(b"\x1b[?1000h\x1b[?1006h");
    let modes = engine.modes();
    assert!(modes.mouse_report_click);
    assert!(modes.sgr_mouse);
    assert!(modes.mouse_tracking());

    assert_eq!(
        engine.encode_mouse(&down_left),
        Some(b"\x1b[<0;1;1M".to_vec())
    );
    let up_left = MouseInput::Up {
        row: 2,
        col: 4,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        engine.encode_mouse(&up_left),
        Some(b"\x1b[<0;5;3m".to_vec())
    );
    let down_middle = MouseInput::Down {
        row: 1,
        col: 1,
        button: MouseButton::Middle,
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        engine.encode_mouse(&down_middle),
        Some(b"\x1b[<1;2;2M".to_vec())
    );
    let down_right = MouseInput::Down {
        row: 1,
        col: 1,
        button: MouseButton::Right,
        modifiers: Modifiers {
            shift: true,
            alt: false,
            ctrl: false,
            meta: false,
        },
    };
    assert_eq!(
        engine.encode_mouse(&down_right),
        Some(b"\x1b[<6;2;2M".to_vec())
    );
    let down_mods = MouseInput::Down {
        row: 1,
        col: 1,
        button: MouseButton::Left,
        modifiers: Modifiers {
            shift: true,
            alt: true,
            ctrl: true,
            meta: false,
        },
    };
    assert_eq!(
        engine.encode_mouse(&down_mods),
        Some(b"\x1b[<28;2;2M".to_vec())
    );

    let wheel_up = MouseInput::Wheel {
        row: 1,
        col: 1,
        up: true,
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        engine.encode_mouse(&wheel_up),
        Some(b"\x1b[<64;2;2M".to_vec())
    );
    let wheel_down = MouseInput::Wheel {
        row: 1,
        col: 1,
        up: false,
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        engine.encode_mouse(&wheel_down),
        Some(b"\x1b[<65;2;2M".to_vec())
    );

    // Hover motion is not reported unless 1003 is active.
    let hover = MouseInput::Move {
        row: 0,
        col: 0,
        button: None,
        modifiers: Modifiers::default(),
    };
    assert_eq!(engine.encode_mouse(&hover), None);
    let drag = MouseInput::Move {
        row: 0,
        col: 1,
        button: Some(MouseButton::Left),
        modifiers: Modifiers::default(),
    };
    assert_eq!(engine.encode_mouse(&drag), None);

    // 1002 = cell motion while a button is held.
    engine.feed(b"\x1b[?1002h");
    assert!(engine.modes().mouse_drag);
    assert_eq!(engine.encode_mouse(&drag), Some(b"\x1b[<32;2;1M".to_vec()));
    assert_eq!(engine.encode_mouse(&hover), None);

    // 1003 = all motion, no button = 3 + 32 motion bit.
    engine.feed(b"\x1b[?1003h");
    assert!(engine.modes().mouse_motion);
    assert_eq!(engine.encode_mouse(&hover), Some(b"\x1b[<35;1;1M".to_vec()));
    let hover_ctrl = MouseInput::Move {
        row: 0,
        col: 0,
        button: None,
        modifiers: Modifiers {
            shift: false,
            alt: false,
            ctrl: true,
            meta: false,
        },
    };
    assert_eq!(
        engine.encode_mouse(&hover_ctrl),
        Some(b"\x1b[<51;1;1M".to_vec())
    );
}

#[test]
fn legacy_mouse_and_focus_encoding() {
    let mut engine = new_engine(20, 5);
    engine.feed(b"\x1b[?1000h");
    let down_left = MouseInput::Down {
        row: 0,
        col: 0,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        engine.encode_mouse(&down_left),
        Some(vec![0x1b, b'[', b'M', 32, 33, 33])
    );
    let up_left = MouseInput::Up {
        row: 0,
        col: 0,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        engine.encode_mouse(&up_left),
        Some(vec![0x1b, b'[', b'M', 35, 33, 33])
    );
    let wheel_up = MouseInput::Wheel {
        row: 0,
        col: 0,
        up: true,
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        engine.encode_mouse(&wheel_up),
        Some(vec![0x1b, b'[', b'M', 96, 33, 33])
    );
    let out_of_range = MouseInput::Down {
        row: 300,
        col: 0,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    assert_eq!(engine.encode_mouse(&out_of_range), None);

    // UTF-8 mouse encoding (1005).
    let mut engine = new_engine(300, 5);
    engine.feed(b"\x1b[?1000h\x1b[?1005h");
    let down_wide = MouseInput::Down {
        row: 0,
        col: 95,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    let encoded = engine.encode_mouse(&down_wide).expect("utf8 mouse report");
    assert_eq!(&encoded[..3], b"\x1b[M");
    assert_eq!(encoded[3], b' ');
    assert_eq!(&encoded[4..6], &[0xC2, 0x80]);
    assert_eq!(encoded[6], b'!');

    // Focus in/out (1004).
    assert_eq!(engine.encode_focus(true), None);
    engine.feed(b"\x1b[?1004h");
    assert!(engine.modes().focus_in_out);
    assert_eq!(engine.encode_focus(true), Some(b"\x1b[I".to_vec()));
    assert_eq!(engine.encode_focus(false), Some(b"\x1b[O".to_vec()));
}

#[test]
fn selection_simple_wrapped_words_lines_block_cjk() {
    // Simple selection and trailing-space trimming.
    let mut engine = new_engine(20, 4);
    engine.feed(b"hello world\r\nsecond line");
    engine.start_selection(0, 0, SelectionKind::Simple);
    engine.update_selection(0, 10);
    assert_eq!(engine.selection_text().as_deref(), Some("hello world"));
    let snapshot = engine.snapshot();
    assert!(snapshot.cell(0, 0).expect("cell").flags.selected);
    assert!(snapshot.cell(0, 10).expect("cell").flags.selected);
    assert!(!snapshot.cell(0, 11).expect("cell").flags.selected);
    let span = snapshot.selection.expect("selection span");
    assert_eq!(
        (span.start_row, span.start_col, span.end_row, span.end_col),
        (0, 0, 0, 10)
    );
    assert!(!span.block);

    engine.start_selection(0, 6, SelectionKind::Simple);
    engine.update_selection(1, 5);
    assert_eq!(engine.selection_text().as_deref(), Some("world\nsecond"));

    engine.clear_selection();
    assert_eq!(engine.selection_text(), None);
    assert_eq!(engine.snapshot().selection, None);

    // Trailing padding is trimmed per line.
    let mut engine = new_engine(20, 3);
    engine.feed(b"abc   \r\ndef");
    engine.start_selection(0, 0, SelectionKind::Simple);
    engine.update_selection(1, 2);
    assert_eq!(engine.selection_text().as_deref(), Some("abc\ndef"));

    // Soft-wrapped lines join without a newline.
    let mut engine = new_engine(5, 3);
    engine.feed(b"abcdefgh");
    engine.start_selection(0, 0, SelectionKind::Simple);
    engine.update_selection(1, 2);
    assert_eq!(engine.selection_text().as_deref(), Some("abcdefgh"));
    engine.start_selection(0, 2, SelectionKind::Simple);
    engine.update_selection(1, 2);
    assert_eq!(engine.selection_text().as_deref(), Some("cdefgh"));

    // CJK / wide cells: selecting a spacer includes the wide character, and
    // the spacer is not emitted twice.
    let mut engine = new_engine(10, 2);
    engine.feed("你好abc".as_bytes());
    engine.start_selection(0, 1, SelectionKind::Simple);
    engine.update_selection(0, 6);
    assert_eq!(engine.selection_text().as_deref(), Some("你好abc"));
    let snapshot = engine.snapshot();
    assert!(snapshot.cell(0, 0).expect("cell").flags.selected);
    assert!(snapshot.cell(0, 1).expect("cell").flags.selected);
    engine.start_selection(0, 0, SelectionKind::Simple);
    engine.update_selection(0, 2);
    assert_eq!(engine.selection_text().as_deref(), Some("你好"));

    // Word selection.
    let mut engine = new_engine(20, 3);
    engine.feed(b"hello big world\r\nfoo_bar.");
    engine.start_selection(0, 8, SelectionKind::Word);
    assert_eq!(engine.selection_text().as_deref(), Some("big"));
    engine.update_selection(0, 2);
    assert_eq!(engine.selection_text().as_deref(), Some("hello big"));
    engine.start_selection(1, 1, SelectionKind::Word);
    assert_eq!(engine.selection_text().as_deref(), Some("foo_bar"));

    let mut engine = new_engine(20, 2);
    engine.feed("你好 world".as_bytes());
    engine.start_selection(0, 1, SelectionKind::Word);
    assert_eq!(engine.selection_text().as_deref(), Some("你好"));

    // Line selection, including a logical wrapped line.
    let mut engine = new_engine(20, 3);
    engine.feed(b"first line\r\nsecond line\r\nthird");
    engine.start_selection(1, 3, SelectionKind::Line);
    assert_eq!(engine.selection_text().as_deref(), Some("second line"));
    engine.update_selection(2, 1);
    assert_eq!(
        engine.selection_text().as_deref(),
        Some("second line\nthird")
    );

    let mut engine = new_engine(5, 3);
    engine.feed(b"abcdefg\r\nxy");
    engine.start_selection(0, 2, SelectionKind::Line);
    assert_eq!(engine.selection_text().as_deref(), Some("abcdefg"));

    // Block selection.
    let mut engine = new_engine(10, 3);
    engine.feed(b"abcdef\r\nghijkl\r\nmnopqr");
    engine.start_selection(0, 1, SelectionKind::Block);
    engine.update_selection(2, 3);
    assert_eq!(engine.selection_text().as_deref(), Some("bcd\nhij\nnop"));
    let snapshot = engine.snapshot();
    let span = snapshot.selection.expect("block span");
    assert!(span.block);
    assert_eq!(span.kind, SelectionKind::Block);
    assert_eq!(
        (span.start_row, span.start_col, span.end_row, span.end_col),
        (0, 1, 2, 3)
    );
    assert!(snapshot.cell(1, 2).expect("cell").flags.selected);
    assert!(!snapshot.cell(1, 4).expect("cell").flags.selected);

    let mut engine = new_engine(10, 2);
    engine.feed("你a好\r\nbcde".as_bytes());
    engine.start_selection(0, 0, SelectionKind::Block);
    engine.update_selection(1, 1);
    assert_eq!(engine.selection_text().as_deref(), Some("你\nbc"));

    // Select all includes scrollback.
    let mut engine = new_engine(20, 2);
    engine.feed(b"one\r\ntwo\r\nthree\r\nfour");
    engine.select_all();
    let snapshot = engine.snapshot();
    let span = snapshot.selection.expect("select all span");
    assert_eq!((span.start_row, span.end_row), (0, 1));
    assert!(snapshot.cells.iter().all(|cell| cell.flags.selected));
    let text = engine.selection_text().expect("selection text");
    assert!(text.contains("one"));
    assert!(text.contains("four"));
    assert!(text.contains('\n'));
}

#[test]
fn search_literal_regex_case_step_and_reveal() {
    let mut engine = new_engine(20, 5);
    engine.feed(b"foo bar\r\nFOO baz\r\nbar foo");

    let first = engine
        .search("foo", SearchDirection::Next, false)
        .expect("first match");
    assert_eq!((first.start_line, first.start_col), (0, 0));
    assert_eq!((first.end_line, first.end_col), (0, 2));
    let snapshot = engine.snapshot();
    assert!(snapshot.cell(0, 0).expect("cell").flags.search_match);
    assert!(snapshot.cell(0, 2).expect("cell").flags.search_match);
    assert!(!snapshot.cell(0, 3).expect("cell").flags.search_match);
    let highlighted = snapshot.search.expect("search span");
    assert_eq!(
        (
            highlighted.start_row,
            highlighted.start_col,
            highlighted.end_row,
            highlighted.end_col
        ),
        (0, 0, 0, 2)
    );

    let second = engine
        .search("foo", SearchDirection::Next, false)
        .expect("second match");
    assert_eq!((second.start_line, second.start_col), (1, 0));
    let third = engine
        .search("foo", SearchDirection::Next, false)
        .expect("third match");
    assert_eq!((third.start_line, third.start_col), (2, 4));
    assert_eq!((third.end_line, third.end_col), (2, 6));
    let wrapped = engine
        .search("foo", SearchDirection::Next, false)
        .expect("wrap to first");
    assert_eq!((wrapped.start_line, wrapped.start_col), (0, 0));

    // Prev starts from the last match for a new query and steps backwards.
    let last = engine
        .search("foo", SearchDirection::Prev, false)
        .expect("prev first");
    assert_eq!((last.start_line, last.start_col), (2, 4));
    let prev = engine
        .search("foo", SearchDirection::Prev, false)
        .expect("prev second");
    assert_eq!((prev.start_line, prev.start_col), (1, 0));
    let prev = engine
        .search("foo", SearchDirection::Prev, false)
        .expect("prev third");
    assert_eq!((prev.start_line, prev.start_col), (0, 0));
    let prev = engine
        .search("foo", SearchDirection::Prev, false)
        .expect("prev wrap");
    assert_eq!((prev.start_line, prev.start_col), (2, 4));

    // Case-sensitive only matches uppercase.
    let upper = engine
        .search("FOO", SearchDirection::Next, true)
        .expect("upper");
    assert_eq!((upper.start_line, upper.start_col), (1, 0));
    let upper_again = engine
        .search("FOO", SearchDirection::Next, true)
        .expect("wrap");
    assert_eq!((upper_again.start_line, upper_again.start_col), (1, 0));

    // Smart-case.
    engine.clear_search();
    assert_eq!(
        engine
            .search_smart("foo", SearchDirection::Next)
            .map(|m| m.start_line),
        Some(0)
    );
    assert_eq!(
        engine
            .search_smart("FOO", SearchDirection::Next)
            .map(|m| m.start_line),
        Some(1)
    );

    // Literal search does not interpret regex metacharacters; regex search does.
    assert_eq!(engine.search("f.o", SearchDirection::Next, false), None);
    assert_eq!(engine.search_match(), None);
    let regex_match = engine
        .search_regex("f.o", SearchDirection::Next, true)
        .expect("regex");
    assert_eq!((regex_match.start_line, regex_match.start_col), (0, 0));
    let regex_match = engine
        .search_regex("f.o", SearchDirection::Next, true)
        .expect("regex next");
    assert_eq!((regex_match.start_line, regex_match.start_col), (2, 4));

    // Invalid regex must not panic.
    assert_eq!(engine.search_regex("[", SearchDirection::Next, true), None);
    assert_eq!(engine.search_match(), None);
    assert!(engine.search("foo", SearchDirection::Next, false).is_some());
    engine.clear_search();
    assert_eq!(engine.search_match(), None);
    assert_eq!(engine.snapshot().search, None);

    // Wrapped match across a soft line break.
    let mut engine = new_engine(10, 3);
    engine.feed(b"hello world");
    let matched = engine
        .search("world", SearchDirection::Next, true)
        .expect("wrapped match");
    assert_eq!((matched.start_line, matched.start_col), (0, 6));
    assert_eq!((matched.end_line, matched.end_col), (1, 0));

    // CJK match coordinates.
    let mut engine = new_engine(10, 2);
    engine.feed("你好世界".as_bytes());
    let matched = engine
        .search("好世", SearchDirection::Next, true)
        .expect("cjk match");
    assert_eq!((matched.start_line, matched.start_col), (0, 2));
    assert_eq!((matched.end_line, matched.end_col), (0, 4));

    // Search scrollback and reveal the match in the viewport.
    let mut engine = new_engine(20, 3);
    engine.feed(b"0\r\n1\r\nneedle x\r\n3\r\n4\r\n5\r\n6");
    assert!(engine.history_size() >= 1);
    let matched = engine
        .search("needle", SearchDirection::Next, true)
        .expect("scrollback match");
    assert!(matched.start_line < 0);
    let snapshot = engine.snapshot();
    assert!(snapshot.display_offset > 0);
    assert!(snapshot.search.is_some());
    assert!(snapshot.cells.iter().any(|cell| cell.flags.search_match));
    let next = engine
        .search("6", SearchDirection::Next, true)
        .expect("later match");
    assert_eq!(next.start_line, 2);
    assert_eq!(engine.snapshot().display_offset, 0);
}

#[test]
fn synchronized_output_deferred_and_flushed() {
    let mut engine = new_engine(20, 3);
    engine.feed(b"\x1b[?2026h");
    assert!(engine.modes().synchronized_output);
    engine.feed(b"hidden");
    let snapshot = engine.snapshot();
    assert!(snapshot.modes.synchronized_output);
    assert_eq!(row_text(&snapshot, 0), "");

    engine.feed(b"\x1b[?2026l");
    let snapshot = engine.snapshot();
    assert!(!snapshot.modes.synchronized_output);
    assert_eq!(row_text(&snapshot, 0), "hidden");

    // A synchronized update that never receives ESU flushes after its timeout.
    engine.feed(b"\x1b[2J\x1b[H\x1b[?2026hzz");
    assert!(engine.modes().synchronized_output);
    assert_eq!(row_text(&engine.snapshot(), 0), "");
    std::thread::sleep(std::time::Duration::from_millis(180));
    let snapshot = engine.snapshot();
    assert!(!snapshot.modes.synchronized_output);
    assert_eq!(row_text(&snapshot, 0), "zz");
}

#[test]
fn opencode_like_smoke() {
    let mut engine = new_engine(40, 8);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"\x1b[?1049h"); // alternate screen
    bytes.extend_from_slice(b"\x1b[?2004h"); // bracketed paste
    bytes.extend_from_slice(b"\x1b[?1000h\x1b[?1006h"); // SGR mouse
    bytes.extend_from_slice(b"\x1b[?1004h"); // focus events
    bytes.extend_from_slice(b"\x1b[>1u"); // Kitty keyboard: disambiguate
    bytes.extend_from_slice(b"\x1b]2;opencode\x07"); // title
    bytes.extend_from_slice(b"\x1b[H\x1b[38;2;109;74;255mhello\x1b[0m"); // truecolor
    let payload = base64::engine::general_purpose::STANDARD.encode(b"opencode");
    bytes.extend_from_slice(format!("\x1b]52;c;{payload}\x07").as_bytes());
    engine.feed(&bytes);

    let snapshot = engine.snapshot();
    assert!(snapshot.modes.alternate_screen);
    assert!(snapshot.modes.bracketed_paste);
    assert!(snapshot.modes.mouse_report_click);
    assert!(snapshot.modes.sgr_mouse);
    assert!(snapshot.modes.focus_in_out);
    assert!(snapshot.modes.kitty_keyboard);
    assert_eq!(snapshot.modes.kitty_keyboard_flags, 1);
    assert_eq!(snapshot.title.as_deref(), Some("opencode"));
    assert_eq!(row_text(&snapshot, 0), "hello");
    assert_eq!(
        snapshot.cell(0, 0).expect("cell").fg,
        CellColor::Rgb(Rgb::new(109, 74, 255))
    );

    let events = drain(&mut engine);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TerminalEvent::Title(title) if title == "opencode"))
    );
    assert_eq!(clipboard_stores(&events), vec!["opencode".to_owned()]);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TerminalEvent::Wakeup))
    );

    // Kitty encoding used by opencode / Claude Code for newline.
    let mut shift_enter = key("enter");
    shift_enter.shift = true;
    assert_eq!(
        engine.encode_key(&shift_enter),
        Some(b"\x1b[13;2u".to_vec())
    );
    let mut ctrl_enter = key("enter");
    ctrl_enter.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_enter), Some(b"\x1b[13;5u".to_vec()));
    assert_eq!(
        engine.encode_key(&key("escape")),
        Some(b"\x1b[27u".to_vec())
    );
    let mut ctrl_c = key("c");
    ctrl_c.ctrl = true;
    assert_eq!(engine.encode_key(&ctrl_c), Some(b"\x1b[99;5u".to_vec()));

    // Bracketed paste wraps and normalizes newlines.
    assert_eq!(
        engine.encode_paste("first line\nsecond line"),
        b"\x1b[200~first line\rsecond line\x1b[201~".to_vec()
    );

    // SGR mouse reporting and focus events.
    let mouse = MouseInput::Down {
        row: 2,
        col: 3,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    assert_eq!(engine.encode_mouse(&mouse), Some(b"\x1b[<0;4;3M".to_vec()));
    assert_eq!(engine.encode_focus(true), Some(b"\x1b[I".to_vec()));

    engine.feed(b"\x1b[?1049l");
    assert!(!engine.modes().alternate_screen);
}
