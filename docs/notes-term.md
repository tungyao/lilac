# lilac-term notes (term-core)

Public API lives at the crate root (`lilac_term::*`). Everything is plain Rust with
no GPUI dependency; `TerminalEngine` is `Send` and can be wrapped in
`Arc<std::sync::Mutex<TerminalEngine>>`.

## Types

- `TerminalConfig { cols, rows, scrollback, osc52: Osc52Policy }` (`Default`: 80x24,
  10000 scrollback, `Osc52Policy::OnlyCopy`). `cols`/`rows` are clamped to >=2/>=1.
- `Osc52Policy { Disabled, OnlyCopy, OnlyPaste, CopyPaste }` — `OnlyCopy` is default:
  OSC 52 writes produce `TerminalEvent::ClipboardStore`, reads (`?`) are denied with
  no reply. `CopyPaste`/`OnlyPaste` clipboard *load* requests cannot be answered
  synchronously and are currently ignored.
- `Rgb { r, g, b }` (serde) with `new`, `from_u32(0xRRGGBB)`, `to_u32`.
- `CellColor { Rgb(Rgb), DefaultFg, DefaultBg }` — palette/indexed/truecolor/named
  colors are resolved to concrete `Rgb`; defaults stay semantic and resolve through
  `CellColor::resolve(default_fg, default_bg)` or `SnapshotCell::fg_rgb(&snapshot)` /
  `bg_rgb(&snapshot)`. Inverse is already applied to cell `fg`/`bg` (the
  `flags.inverse` bit is informational only).
- `CellFlags { bold, italic, underline, dim, strikeout, hidden, inverse, wide,
  wide_spacer, selected, search_match, wrapline }`.
- `SnapshotCell { ch: String, fg: CellColor, bg: CellColor, flags: CellFlags,
  hyperlink: Option<String> }` (`ch` includes zero-width combining chars; wide
  spacer cells keep `" "` and have `wide_spacer = true`).
- `TerminalSnapshot { cols, rows, cells (row-major cols*rows), cursor, display_offset,
  history_size, modes, colors: [Rgb;256], selection: Option<SelectionSpan>,
  search: Option<SelectionSpan>, title, default_fg, default_bg, default_cursor }`.
  `colors` is the resolved ANSI palette (built-in Lavender Light palette + OSC 4
  overrides); `default_fg/bg/cursor` include OSC 10/11/12 overrides. Cell lookup helper:
  `snapshot.cell(row, col)`.
- `CursorState { row, col, shape: CursorShape, visible, blinking }`; `visible` is
  false while `display_offset > 0` (scrolled into history).
- `TermModes { bracketed_paste, app_cursor, app_keypad, alternate_screen, show_cursor,
  line_wrap, insert, origin, mouse_report_click, mouse_drag, mouse_motion, sgr_mouse,
  utf8_mouse, focus_in_out, alternate_scroll, line_feed_new_line, urgency_hints,
  kitty_keyboard, kitty_keyboard_flags: u8, synchronized_output }`.
  `kitty_keyboard_flags` bits: 1 disambiguate, 2 report event types, 4 alternate keys,
  8 all keys as escape codes, 16 associated text.
- `SelectionKind { Simple, Word, Line, Block }`.
- `SelectionSpan { start_row, start_col, end_row, end_col, block, kind }` — inclusive,
  viewport-relative and clipped to the visible viewport.
- `SearchDirection { Next, Prev }` with associated constants `Down`/`Up`/`Forward`/
  `Backward` aliases.
- `SearchMatch { start_line, start_col, end_line, end_col }` — inclusive terminal grid
  coordinates: line 0 is the top visible row when `display_offset == 0`, scrollback is
  negative. `viewport_span(display_offset, rows, cols)` converts to `SelectionSpan`.
- `KeyInput { key, text, ctrl, alt, shift, meta, platform }` (`Platform::Mac` /
  `Platform::Other`; `meta` is Super/Win/Cmd and maps to Kitty modifier bit 8).
  Constructors: `KeyInput::new("enter")`, `KeyInput::char('a')`.
- `Modifiers { shift, alt, ctrl, meta }`.
- `MouseButton { Left, Middle, Right, WheelUp, WheelDown }`.
- `MouseInput::Down/Up { row, col, button, modifiers }`, `Move { row, col,
  button: Option<MouseButton>, modifiers }` (`Some` = drag, `None` = hover),
  `Wheel { row, col, up, modifiers }` — row/col are 0-based viewport cells.
- `TerminalEvent { ClipboardStore(String), Title(String), ResetTitle, Bell,
  Notification { title: Option<String>, body: String }, Wakeup, CursorBlink(bool),
  PtyWrite(Vec<u8>) }`.
  - `ClipboardStore` only forwards clipboard-type OSC 52 writes (`c`); primary (`p`)
    selection writes are ignored.
  - `Notification` comes from OSC 9 (`9;body`, excluding ConEmu numeric commands) and
    OSC 777 (`777;notify;title;body`), including BELL and ST terminators and split
    chunks.
  - `PtyWrite` includes DA/DSR replies, mode reports, Kitty mode queries, and OSC
    4/10/11/12 color query replies resolved from the effective palette/defaults.
  - `Wakeup` is emitted once per non-empty `feed()`.
  - `CursorBlink(bool)` reports the current blinking state after mode/DECSCUSR
    changes.

## TerminalEngine methods

- `new(TerminalConfig)`
- `feed(&mut self, bytes: &[u8])`
- `resize(&mut self, cols, rows)`
- `snapshot(&mut self) -> TerminalSnapshot` — visible cells only; flushes an expired
  synchronized-output buffer.
- `drain_events(&mut self) -> Vec<TerminalEvent>`
- `scroll(&mut self, lines: i32)` — positive scrolls up into history; negative scrolls
  toward the bottom.
- `scroll_to_bottom(&mut self)`
- `start_selection(&mut self, row, col, kind)` / `update_selection(&mut self, row, col)`
  — row/col are viewport cells (0-based, top-left of current display); a wide-char
  spacer column maps to its wide cell. Selection anchors are stored in grid
  coordinates so scrolling the viewport does not move the selected text.
- `clear_selection(&mut self)`
- `select_all(&mut self)` — entire buffer including scrollback.
- `selection_text(&self) -> Option<String>` — `None` if no selection; joins soft-wrapped
  rows without newlines, preserves CJK wide chars without duplicating spacers, trims
  trailing spaces/tabs per line, joins block lines / logical lines with `\n` (no
  trailing newline).
- `search(&mut self, query, direction, case_sensitive) -> Option<SearchMatch>` — literal
  substring; repeated calls with the same query/options step and wrap. Scrolls the
  viewport to reveal off-screen matches.
- `search_regex(&mut self, pattern, direction, case_sensitive) -> Option<SearchMatch>` —
  regex search; invalid regex returns `None` without panicking.
- `search_smart(&mut self, query, direction) -> Option<SearchMatch>` — smart-case literal
  (case-sensitive iff query has an uppercase char).
- `search_match(&self) -> Option<SearchMatch>`
- `clear_search(&mut self)`
- `encode_key(&self, &KeyInput) -> Option<Vec<u8>>`
- `encode_paste(&self, &str) -> Vec<u8>` — NUL stripped, `\r\n`/`\n` normalized to
  `\r`, wrapped in `ESC[200~ ... ESC[201~` when bracketed paste (2004) is active.
- `encode_mouse(&self, &MouseInput) -> Option<Vec<u8>>` — returns `None` when the
  application has not enabled mouse tracking (perform local selection/scrollback).
  SGR 1006 preferred; legacy X10 and UTF-8 (1005) encodings supported.
- `encode_focus(&self, focused: bool) -> Option<Vec<u8>>` — `ESC[I` / `ESC[O` when
  focus reporting (1004) is active, else `None`.
- `modes(&self) -> TermModes`
- `history_size(&self)`, `display_offset(&self)`, `cols(&self)`, `rows(&self)`,
  `osc52_policy(&self)`
- `set_backspace_ctrl_h(&mut self, bool)` / `backspace_ctrl_h(&self)` — default false
  sends DEL (`0x7f`) for Backspace; true sends Ctrl+H (`0x08`). Ctrl+Backspace sends
  the opposite byte.

## Keyboard encoding notes

- Legacy: xterm sequences, `APP_CURSOR` arrows/Home/End (`ESC O ...`), modified named
  keys with `CSI 1;mX` / `CSI n;m~` (modifier = 1+Shift+2*Alt+4*Ctrl), F1–F12,
  Shift+Tab `ESC[Z`, Ctrl+letters, Ctrl+Space -> NUL, Alt-as-ESC prefix, printable
  UTF-8 text. Super/Cmd-only chords return `None`.
- Kitty (any Kitty flag active, e.g. after `CSI > 1 u`, `CSI = flags;1 u`):
  - Esc -> `CSI 27 u` (or `CSI 27;m u`).
  - Enter/Tab/Backspace/Space/characters with Ctrl/Alt/Super (or all keys when flag 8
    is active) -> `CSI code u` / `CSI code;m u`; `;1` is omitted when modifier == 1.
  - Modifier bits: 1 + Shift(1) + Alt(2) + Ctrl(4) + Super(8). Lowercase ASCII letters
    use the lowercase codepoint (Ctrl+C -> `CSI 99;5u`).
  - Unmodified Enter/Tab/Backspace/Space/characters and functional keys remain
    legacy-compatible (Shift+Enter -> `CSI 13;2u`, Ctrl+Enter -> `CSI 13;5u`).

## Limitations / TODOs

- Sixel/Kitty graphics are not supported by `alacritty_terminal` 0.26 (not needed for
  opencode/Claude Code).
- OSC 52 primary-selection writes are ignored to avoid clobbering the clipboard.
- OSC 52 clipboard reads (`CopyPaste`/`OnlyPaste`) are not fulfilled (no synchronous
  clipboard source); the default `OnlyCopy` rejects reads outright.
- `CSI 14 t` (text area size in pixels) replies are not emitted because the engine has
  no cell pixel size; `CSI 18 t` works through alacritty_terminal.
- Mouse tracking mode-off quirk (tmux turning off only 1000 while 1003 remains) is not
  patched; `alacritty_terminal` semantics are used as-is.
