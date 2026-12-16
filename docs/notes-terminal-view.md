# lilac-terminal-view notes

`lilac-terminal-view` is the GPUI terminal component for Lilac (GPUI Kit 1.0 /
GPUI 0.3 + `lilac-term`). Public API lives at the crate root.

## Public API

- `pub type SharedEngine = Arc<std::sync::Mutex<lilac_term::TerminalEngine>>`
- `pub fn shared_engine(TerminalEngine) -> SharedEngine`
- `pub const TERMINAL_KEY_CONTEXT: &str = "Terminal"`
- `pub struct TerminalView` (GPUI entity; implements `Render`, `Focusable`, `EntityInputHandler`)
  - `TerminalView::new(engine: SharedEngine, options: TerminalViewOptions, cx) -> Self`
  - `TerminalView::with_callbacks(engine, options, callbacks: TerminalCallbacks, cx) -> Self`
  - `set_callbacks(&mut self, callbacks, cx)`, `set_options(&mut self, options, cx)`
  - `set_font(&mut self, family: impl Into<String>, size: f32, cx)`, `set_size(&mut self, size: f32, cx)`
  - `set_line_height(&mut self, line_height: f32, cx)`
  - `feed(&mut self, bytes: &[u8], cx)` — feed + drain events + notify
  - `notify_update(&mut self, cx)` / `refresh(&mut self, cx)` — drain engine events + notify (call after background tasks filled `SharedEngine` directly)
  - `engine() -> SharedEngine`, `options() -> &TerminalViewOptions`, `grid_size() -> Option<(usize, usize)>`
  - `focus(&mut self, window, cx)`, `focus_handle() -> FocusHandle`
  - `has_selection() -> bool`, `copy_selection(&mut self, cx) -> bool`, `paste_clipboard(&mut self, cx)`
  - `select_all(&mut self, cx)`, `clear_scrollback(&mut self, cx)`
  - `open_search(&mut self, cx)`, `close_search(&mut self, cx)`, `is_search_open() -> bool`
  - `take_pending_output(&mut self) -> Vec<u8>` — fallback when no `on_send` callback is installed
- `pub struct TerminalCallbacks` with `Default`/`new()` and builder methods
  `on_send(FnMut(&[u8]))`, `on_resize(FnMut(usize, usize))`, `on_title(FnMut(Option<&str>))`,
  `on_bell(FnMut())`, `on_notification(FnMut(Option<&str>, &str))`.
  Callbacks run on the UI thread; forward bytes to SSH via `tokio::sync::mpsc::UnboundedSender` etc.
  `TerminalEvent::PtyWrite` replies are also sent through `on_send`.
- `pub struct TerminalViewOptions { font_family: String, font_size: f32, line_height: f32,
  foreground: Rgb, background: Rgb, cursor: Rgb, selection: Rgb, search_highlight: Rgb,
  palette: Option<[Rgb; 16]>, copy_on_select: bool, cursor_blink: bool }`
  - Defaults: Cascadia Mono/Consolas/JetBrains Mono auto-detect (`font_family = ""`),
    14px, line height 1.4x, foreground `#1E1A2E`, background `#FAF8FF`, cursor `#6D4AFF`,
    selection `#DCD1FF`, Lavender Light 16-colour palette (`DEFAULT_ANSI_PALETTE`).
  - `pub struct Rgb { r, g, b }` with `new`, `from_hex`, `to_hex`, `blend`, `luminance`,
    `From<u32>`, `From<[u8;3]>`, `From<lilac_term::Rgb>` and vice versa.
- `DEFAULT_ANSI_PALETTE`, `DEFAULT_TERMINAL_FONT_FAMILIES`.

## App-shell integration

```rust
let engine = lilac_terminal_view::shared_engine(lilac_term::TerminalEngine::new(
    lilac_term::TerminalConfig { cols: 120, rows: 32, scrollback: 10_000, ..Default::default() },
));
let view = cx.new(|cx| {
    lilac_terminal_view::TerminalView::with_callbacks(
        engine.clone(),
        lilac_terminal_view::TerminalViewOptions::default(),
        lilac_terminal_view::TerminalCallbacks::new()
            .on_send(move |bytes| { let _ = tx.send(bytes.to_vec()); })
            .on_resize(move |cols, rows| { /* SSH window-change */ })
            .on_title(move |title| { /* update tab label */ })
            .on_bell(|| { /* bell */ }),
        cx,
    )
});
// render: view.clone().into_any_element()
// focus:  view.update(cx, |v, cx| v.focus(window, cx));
// SSH reader task (UI task): view.update(cx, |v, cx| v.feed(&bytes, cx));
// Background thread path: lock engine, feed bytes; then on UI:
//   view.update(cx, |v, cx| v.refresh(cx));
```

Events handled inside the view: `ClipboardStore` → `cx.write_to_clipboard`, `Title`/`ResetTitle`,
`Bell`, `Notification`, `PtyWrite` → `on_send`, `CursorBlink` (disables blinking when program
asks), `Wakeup` ignored. OSC 52 remote copies work automatically.

## Input / mouse behaviour

- Keys: GPUI keydown → `lilac_term::KeyInput` → `engine.encode_key` → `on_send`. Plain Ctrl+C
  sends `0x03`; Kitty protocol (Shift+Enter etc.) handled by `lilac-term`.
- Shortcuts (not sent to shell): macOS ⌘C/⌘V/⌘A/⌘F, ⌘=/⌘-/⌘0; Windows/Linux
  Ctrl+Shift+C/V/A/F, Shift+Insert (paste), Ctrl+Insert (copy if selected),
  Ctrl+=/Ctrl+-/Ctrl+0 (font zoom).
- Paste: text → `engine.encode_paste` (bracketed paste, CR normalization); image-only clipboard
  → Ctrl+V through `engine.encode_key` (so Kitty encodings and local/remote AI CLIs work).
- IME: `EntityInputHandler` implemented; `replace_text_in_range` commits text as UTF-8,
  `replace_and_mark_text_in_range` shows an inline preedit at the cursor.
- Mouse: left drag char selection, double-click word, triple-click line, Alt/Option block
  selection, Shift+click extend, optional copy-on-select; right-click local menu
  (Copy/Paste/Select All/Clear Scrollback/Find) unless app mouse tracking (Shift overrides);
  middle-click paste unless app tracking; wheel scrollback or reported to app (SGR 1006/legacy
  handled by `lilac-term`); Shift+wheel always scrolls locally; focus in/out reported when mode
  1004 is on.
- Search bar (Ctrl+Shift+F / ⌘F): inline overlay; type to search, Enter/Shift+Enter next/prev,
  Esc close; matches highlighted from engine `search_match` flags; typing/paste routed to query.

## Known TODOs / limitations

- No drag edge auto-scroll while selecting past viewport edges.
- Cursor blink is a simple 530 ms timer; no reduced-motion / focus-loss suspend beyond hiding
  cursor when unfocused (program CursorBlink(false) is respected).
- OSC 8 hyperlink click-to-open is not wired (engine provides hyperlink in snapshot; future).
- No Kitty graphics/Sixel (engine does not support them).
- Underline styles are single straight lines (alacritty flag set collapsed by engine).
- The 16 ANSI colours are themed from `TerminalViewOptions::palette`; OSC 4 overrides for
  indices 0..15 are superseded by the view palette.
