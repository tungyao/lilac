//! `lilac-terminal-view` — GPUI terminal view component for Lilac.
//!
//! The view renders visible snapshots from [`lilac_term::TerminalEngine`]
//! (owned behind a [`SharedEngine`]) and translates GPUI keyboard, mouse,
//! clipboard and IME events into terminal input bytes.

mod backend;
mod keys;
mod model;
mod options;
mod text;

use std::ops::Range;
use std::sync::MutexGuard;
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use backend::TerminalEngine;
use keys::{MappedKey, Mods, Shortcut};
use model::{
    ViewEvent, ViewMouseButton, ViewMouseModifiers, ViewSearchDirection, ViewSelectionKind,
    ViewSnapshot,
};
use options::DEFAULT_FONT_FAMILIES;
use text::cell_glyph;

pub use backend::{SharedEngine, shared_engine};
pub use options::{
    DEFAULT_ANSI_PALETTE, DEFAULT_FONT_FAMILIES as DEFAULT_TERMINAL_FONT_FAMILIES, Rgb,
    TerminalViewOptions,
};

/// Key context attached to the terminal element (for app-level keybindings).
pub const TERMINAL_KEY_CONTEXT: &str = "Terminal";

gpui_kit::actions!(lilac_terminal_view, [TerminalTab, TerminalBackTab]);

/// Marker global ensuring terminal keybindings are registered once per app.
struct TerminalKeyBindingsRegistered;
impl Global for TerminalKeyBindingsRegistered {}

fn lock(engine: &SharedEngine) -> MutexGuard<'_, TerminalEngine> {
    engine
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Hooks called by the view on the UI thread. Closures must not block; typical
/// implementations forward bytes to a `tokio::sync::mpsc` channel or SSH write
/// handle.
#[derive(Default)]
pub struct TerminalCallbacks {
    /// Bytes the terminal wants to send to the remote shell (keystrokes,
    /// pasted text, mouse reports, query replies).
    pub on_send: Option<Box<dyn FnMut(&[u8]) + 'static>>,
    /// Grid size changed; forward to `session.resize(cols, rows)`.
    pub on_resize: Option<Box<dyn FnMut(usize, usize) + 'static>>,
    /// Window title changed (`None` when reset).
    pub on_title: Option<Box<dyn FnMut(Option<&str>) + 'static>>,
    /// BEL received.
    pub on_bell: Option<Box<dyn FnMut() + 'static>>,
    /// OSC 9 / 777 desktop notification received.
    pub on_notification: Option<Box<dyn FnMut(Option<&str>, &str) + 'static>>,
}

impl TerminalCallbacks {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_send(mut self, f: impl FnMut(&[u8]) + 'static) -> Self {
        self.on_send = Some(Box::new(f));
        self
    }

    pub fn on_resize(mut self, f: impl FnMut(usize, usize) + 'static) -> Self {
        self.on_resize = Some(Box::new(f));
        self
    }

    pub fn on_title(mut self, f: impl FnMut(Option<&str>) + 'static) -> Self {
        self.on_title = Some(Box::new(f));
        self
    }

    pub fn on_bell(mut self, f: impl FnMut() + 'static) -> Self {
        self.on_bell = Some(Box::new(f));
        self
    }

    pub fn on_notification(mut self, f: impl FnMut(Option<&str>, &str) + 'static) -> Self {
        self.on_notification = Some(Box::new(f));
        self
    }
}

#[derive(Clone, Copy, Debug)]
struct Geometry {
    bounds: Bounds<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    cols: usize,
    rows: usize,
}

impl Geometry {
    fn cell_bounds(&self, col: usize, row: usize, span: usize) -> Bounds<Pixels> {
        Bounds::new(
            point(
                self.bounds.origin.x + self.cell_width * col as f32,
                self.bounds.origin.y + self.line_height * row as f32,
            ),
            size(self.cell_width * span as f32, self.line_height),
        )
    }

    /// Cell under `position` if the pointer is inside the terminal bounds.
    fn cell_at(&self, position: Point<Pixels>) -> Option<(usize, usize)> {
        let rel_x = (position.x - self.bounds.origin.x).as_f32();
        let rel_y = (position.y - self.bounds.origin.y).as_f32();
        if rel_x < 0.0
            || rel_y < 0.0
            || rel_x >= self.bounds.size.width.as_f32()
            || rel_y >= self.bounds.size.height.as_f32()
        {
            return None;
        }
        let col = (rel_x / self.cell_width.as_f32().max(1.0)).floor() as usize;
        let row = (rel_y / self.line_height.as_f32().max(1.0)).floor() as usize;
        if col >= self.cols || row >= self.rows {
            return None;
        }
        Some((row, col))
    }

    /// Cell nearest to `position`, clamped to the grid (used while dragging
    /// outside the terminal).
    fn nearest_cell(&self, position: Point<Pixels>) -> (usize, usize) {
        let rel_x = (position.x - self.bounds.origin.x).as_f32();
        let rel_y = (position.y - self.bounds.origin.y).as_f32();
        let col = (rel_x / self.cell_width.as_f32().max(1.0)).floor() as i32;
        let row = (rel_y / self.line_height.as_f32().max(1.0)).floor() as i32;
        let max_col = self.cols.saturating_sub(1) as i32;
        let max_row = self.rows.saturating_sub(1) as i32;
        (
            row.clamp(0, max_row.max(0)) as usize,
            col.clamp(0, max_col.max(0)) as usize,
        )
    }
}

#[derive(Clone, Copy)]
struct Viewport {
    cursor_bounds: Bounds<Pixels>,
}

/// GPUI terminal view entity.
///
/// The view shares a [`SharedEngine`] with the connection/reader side. Feed
/// engine output either through [`TerminalView::feed`] (on the UI thread) or
/// by locking the shared engine directly and then calling
/// [`TerminalView::refresh`].
///
/// ```no_run
/// use std::sync::{Arc, Mutex};
/// use gpui_kit::*;
/// use lilac_term::{TerminalConfig, TerminalEngine};
/// use lilac_terminal_view::{TerminalCallbacks, TerminalView, TerminalViewOptions};
///
/// # fn demo(cx: &mut App, to_session: std::sync::mpsc::Sender<Vec<u8>>) {
/// let engine = Arc::new(Mutex::new(TerminalEngine::new(TerminalConfig::default())));
/// let callbacks = TerminalCallbacks::new()
///     .on_send(move |bytes| { let _ = to_session.send(bytes.to_vec()); })
///     .on_resize(|cols, rows| { /* forward to SSH window-change */ })
///     .on_title(|title| { /* update tab title */ })
///     .on_bell(|| { /* visual bell */ });
/// let view = cx.new(|cx| {
///     TerminalView::with_callbacks(engine.clone(), TerminalViewOptions::default(), callbacks, cx)
/// });
/// // Later, when bytes arrive from SSH:
/// view.update(cx, |view, cx| view.feed(b"hello\r\n", cx));
/// // Or after a background task filled the shared engine:
/// view.update(cx, |view, cx| view.refresh(cx));
/// # let _ = engine;
/// # }
/// ```
pub struct TerminalView {
    engine: SharedEngine,
    options: TerminalViewOptions,
    base_font_size: f32,
    callbacks: TerminalCallbacks,
    focus_handle: FocusHandle,
    element_id: SharedString,
    cached_auto_family: Option<String>,
    focused: bool,
    cursor_visible: bool,
    /// Whether the running program allows cursor blinking (DECSCUSR / mode 12).
    engine_cursor_blink: bool,
    marked_text: String,
    marked_selection: Range<usize>,
    viewport: Option<Viewport>,
    ime_cursor_bounds: Option<Bounds<Pixels>>,
    requested_size: Option<(usize, usize)>,
    selecting: bool,
    reported_button: Option<ViewMouseButton>,
    reported_cell: Option<(usize, usize)>,
    scroll_accumulator: f32,
    search_open: bool,
    search_query: String,
    context_menu: Option<(Entity<PopupMenu>, Point<Pixels>)>,
    context_menu_subscription: Option<Subscription>,
    pending_output: Vec<u8>,
    focus_subscriptions: Option<(Subscription, Subscription)>,
    _blink_task: Task<()>,
}

impl TerminalView {
    /// Create a terminal view sharing `engine` with the connection/reader side.
    pub fn new(engine: SharedEngine, options: TerminalViewOptions, cx: &mut Context<Self>) -> Self {
        Self::with_callbacks(engine, options, TerminalCallbacks::default(), cx)
    }

    /// Create a terminal view with send/resize/title/bell callbacks installed.
    pub fn with_callbacks(
        engine: SharedEngine,
        options: TerminalViewOptions,
        callbacks: TerminalCallbacks,
        cx: &mut Context<Self>,
    ) -> Self {
        // `gpui-base`'s Root binds Tab/Shift-Tab to focus traversal in the
        // `Root` context. Register more specific bindings in the `Terminal`
        // context so Tab/Shift-Tab reach the remote shell (readline/path
        // completion) instead of moving focus to another widget.
        if !cx.has_global::<TerminalKeyBindingsRegistered>() {
            cx.bind_keys([
                KeyBinding::new("tab", TerminalTab, Some(TERMINAL_KEY_CONTEXT)),
                KeyBinding::new("shift-tab", TerminalBackTab, Some(TERMINAL_KEY_CONTEXT)),
            ]);
            cx.set_global(TerminalKeyBindingsRegistered);
        }
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let focus_handle = cx.focus_handle();
        let base_font_size = options.font_size;
        let blink_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(530))
                    .await;
                let alive = this
                    .update(cx, |view, cx| {
                        if view.focused
                            && view.options.cursor_blink
                            && view.engine_cursor_blink
                            && view.marked_text.is_empty()
                        {
                            view.cursor_visible = !view.cursor_visible;
                            cx.notify();
                        } else if !view.cursor_visible {
                            view.cursor_visible = true;
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        Self {
            engine,
            options,
            base_font_size,
            callbacks,
            focus_handle,
            element_id: SharedString::from(format!("lilac-terminal-{id}")),
            cached_auto_family: None,
            focused: false,
            cursor_visible: true,
            engine_cursor_blink: true,
            marked_text: String::new(),
            marked_selection: 0..0,
            viewport: None,
            ime_cursor_bounds: None,
            requested_size: None,
            selecting: false,
            reported_button: None,
            reported_cell: None,
            scroll_accumulator: 0.0,
            search_open: false,
            search_query: String::new(),
            context_menu: None,
            context_menu_subscription: None,
            pending_output: Vec::new(),
            focus_subscriptions: None,
            _blink_task: blink_task,
        }
    }

    /// A clone of the shared engine handle.
    pub fn engine(&self) -> SharedEngine {
        self.engine.clone()
    }

    /// Current options.
    pub fn options(&self) -> &TerminalViewOptions {
        &self.options
    }

    /// Replace callbacks (for example after constructing the SSH session).
    pub fn set_callbacks(&mut self, callbacks: TerminalCallbacks, cx: &mut Context<Self>) {
        self.callbacks = callbacks;
        cx.notify();
    }

    /// Replace all options (theme, font, palette, copy-on-select...).
    pub fn set_options(&mut self, options: TerminalViewOptions, cx: &mut Context<Self>) {
        self.base_font_size = options.font_size;
        self.cached_auto_family = None;
        self.options = options;
        cx.notify();
    }

    /// Change the monospace font family and size.
    pub fn set_font(&mut self, family: impl Into<String>, size: f32, cx: &mut Context<Self>) {
        let family = family.into();
        if self.options.font_family != family || self.options.font_family.is_empty() {
            self.cached_auto_family = None;
        }
        self.options.font_family = family;
        self.options.font_size = size.clamp(6.0, 64.0);
        self.base_font_size = self.options.font_size;
        cx.notify();
    }

    /// Change the font size in logical pixels.
    pub fn set_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let size = size.clamp(6.0, 64.0);
        self.options.font_size = size;
        self.base_font_size = size;
        cx.notify();
    }

    /// Change row height as a multiple of the font size.
    pub fn set_line_height(&mut self, line_height: f32, cx: &mut Context<Self>) {
        self.options.line_height = line_height.clamp(1.0, 3.0);
        cx.notify();
    }

    /// Feed bytes into the shared engine, handle resulting terminal events and
    /// schedule a repaint. Async readers can either call this from a GPUI task
    /// or feed the engine directly and then call [`Self::refresh`].
    pub fn feed(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        {
            let mut engine = lock(&self.engine);
            backend::feed(&mut engine, bytes);
        }
        self.pump_engine(cx);
        cx.notify();
    }

    /// Process pending terminal events and request a repaint. Call this after
    /// a background task fed the shared engine directly.
    pub fn notify_update(&mut self, cx: &mut Context<Self>) {
        self.pump_engine(cx);
        cx.notify();
    }

    /// Alias of [`Self::notify_update`].
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.notify_update(cx);
    }

    /// Output bytes that were produced while no `on_send` callback was set.
    pub fn take_pending_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending_output)
    }

    /// Focus the terminal so keyboard input reaches it.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    /// The terminal's focus handle (for `track_focus` / programmatic focus).
    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    /// Last grid size (columns, rows) requested from the engine, once laid out.
    pub fn grid_size(&self) -> Option<(usize, usize)> {
        self.requested_size
    }

    /// Whether the terminal currently has a non-empty selection.
    pub fn has_selection(&self) -> bool {
        let engine = lock(&self.engine);
        backend::selection_text(&engine)
            .map(|text| !text.is_empty())
            .unwrap_or(false)
    }

    /// Copy the current selection to the system clipboard. Returns `true` if
    /// something was copied.
    pub fn copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let text = {
            let engine = lock(&self.engine);
            backend::selection_text(&engine)
        };
        match text {
            Some(text) if !text.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                true
            }
            _ => false,
        }
    }

    /// Paste the clipboard: text goes through bracketed paste encoding, an
    /// image-only clipboard sends Ctrl+V so local/remote AI CLIs can read it.
    pub fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(item) = cx.read_from_clipboard() {
            self.paste_item(item, cx);
        }
    }

    fn paste_item(&mut self, item: ClipboardItem, cx: &mut Context<Self>) {
        if self.search_open {
            if let Some(text) = item.text() {
                if !text.is_empty() {
                    self.search_query.push_str(&text.replace('\n', " "));
                    self.update_search_after_query_change();
                    cx.notify();
                }
            }
            return;
        }
        let text = item.text().filter(|text| !text.is_empty());
        let bytes = if let Some(text) = text {
            let engine = lock(&self.engine);
            Some(backend::encode_paste(&engine, &text))
        } else if item
            .entries
            .iter()
            .any(|entry| matches!(entry, ClipboardEntry::Image(_)))
        {
            let key = MappedKey {
                key: "v".into(),
                text: None,
                ctrl: true,
                alt: false,
                shift: false,
                meta: false,
                is_mac: cfg!(target_os = "macos"),
            };
            let mut engine = lock(&self.engine);
            let encoded = backend::encode_key(&engine, &key);
            if encoded.is_some() {
                backend::scroll_to_bottom(&mut engine);
            }
            encoded
        } else {
            None
        };
        if let Some(bytes) = bytes {
            self.send_bytes(&bytes);
            self.reset_cursor_blink(cx);
        }
    }

    /// Select all visible text / scrollback (engine-defined).
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        {
            let mut engine = lock(&self.engine);
            backend::select_all(&mut engine);
        }
        cx.notify();
    }

    /// Clear the scrollback history.
    pub fn clear_scrollback(&mut self, cx: &mut Context<Self>) {
        {
            let mut engine = lock(&self.engine);
            backend::clear_scrollback(&mut engine);
        }
        cx.notify();
    }

    /// Open the inline search bar.
    pub fn open_search(&mut self, cx: &mut Context<Self>) {
        self.search_open = true;
        self.search_query.clear();
        {
            let mut engine = lock(&self.engine);
            backend::clear_search(&mut engine);
        }
        cx.notify();
    }

    /// Close the search bar and clear highlights.
    pub fn close_search(&mut self, cx: &mut Context<Self>) {
        self.search_open = false;
        self.search_query.clear();
        {
            let mut engine = lock(&self.engine);
            backend::clear_search(&mut engine);
        }
        cx.notify();
    }

    /// Whether the search bar is open.
    pub fn is_search_open(&self) -> bool {
        self.search_open
    }

    fn run_search(&mut self, direction: ViewSearchDirection) {
        let query = self.search_query.clone();
        let mut engine = lock(&self.engine);
        if query.is_empty() {
            backend::clear_search(&mut engine);
        } else {
            let case_sensitive = query.chars().any(|c| c.is_uppercase());
            backend::search(&mut engine, &query, direction, case_sensitive);
        }
    }

    fn update_search_after_query_change(&mut self) {
        let query = self.search_query.clone();
        let mut engine = lock(&self.engine);
        backend::clear_search(&mut engine);
        if !query.is_empty() {
            let case_sensitive = query.chars().any(|c| c.is_uppercase());
            backend::search(
                &mut engine,
                &query,
                ViewSearchDirection::Next,
                case_sensitive,
            );
        }
    }

    fn send_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Some(callback) = self.callbacks.on_send.as_mut() {
            callback(bytes);
        } else {
            self.pending_output.extend_from_slice(bytes);
        }
    }

    fn reset_cursor_blink(&mut self, cx: &mut Context<Self>) {
        if !self.cursor_visible {
            self.cursor_visible = true;
            cx.notify();
        }
    }

    fn pump_engine(&mut self, cx: &mut Context<Self>) {
        let events = {
            let mut engine = lock(&self.engine);
            backend::drain_events(&mut engine)
        };
        for event in events {
            match event {
                ViewEvent::ClipboardStore(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                ViewEvent::Title(title) => {
                    if let Some(callback) = self.callbacks.on_title.as_mut() {
                        callback(Some(&title));
                    }
                }
                ViewEvent::ResetTitle => {
                    if let Some(callback) = self.callbacks.on_title.as_mut() {
                        callback(None);
                    }
                }
                ViewEvent::Bell => {
                    if let Some(callback) = self.callbacks.on_bell.as_mut() {
                        callback();
                    }
                }
                ViewEvent::Notification { title, body } => {
                    if let Some(callback) = self.callbacks.on_notification.as_mut() {
                        callback(title.as_deref(), &body);
                    }
                }
                ViewEvent::PtyWrite(bytes) => {
                    self.send_bytes(&bytes);
                }
                ViewEvent::CursorBlink(blinking) => {
                    self.engine_cursor_blink = blinking;
                    if !blinking {
                        self.cursor_visible = true;
                    }
                }
            }
        }
    }

    fn apply_grid_size(&mut self, cols: usize, rows: usize, cx: &mut Context<Self>) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if self.requested_size == Some((cols, rows)) {
            return;
        }
        self.requested_size = Some((cols, rows));
        {
            let mut engine = lock(&self.engine);
            backend::resize(&mut engine, cols, rows);
        }
        if let Some(callback) = self.callbacks.on_resize.as_mut() {
            callback(cols, rows);
        }
        self.pump_engine(cx);
        cx.notify();
    }

    fn zoom(&mut self, delta: f32, cx: &mut Context<Self>) {
        let size = (self.options.font_size + delta).clamp(6.0, 48.0);
        if (size - self.options.font_size).abs() > f32::EPSILON {
            self.options.font_size = size;
            cx.notify();
        }
    }

    fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        if (self.options.font_size - self.base_font_size).abs() > f32::EPSILON {
            self.options.font_size = self.base_font_size;
            cx.notify();
        }
    }

    fn effective_family(&mut self, window: &Window) -> SharedString {
        if !self.options.font_family.is_empty() {
            return SharedString::from(self.options.font_family.clone());
        }
        if self.cached_auto_family.is_none() {
            let installed = window.text_system().all_font_names();
            let chosen = DEFAULT_FONT_FAMILIES
                .iter()
                .find(|candidate| {
                    installed
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(candidate))
                })
                .map(|candidate| (*candidate).to_string())
                .unwrap_or_else(|| "monospace".to_string());
            self.cached_auto_family = Some(chosen);
        }
        SharedString::from(self.cached_auto_family.clone().unwrap_or_default())
    }

    fn send_focus_event(&mut self, focused: bool) {
        let encoded = {
            let engine = lock(&self.engine);
            backend::encode_focus(&engine, focused)
        };
        if let Some(bytes) = encoded {
            self.send_bytes(&bytes);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let mods = Mods::from_gpui(keystroke.modifiers);
        let is_mac = cfg!(target_os = "macos");

        if self.search_open {
            self.on_search_key_down(event, cx);
            cx.stop_propagation();
            return;
        }

        if let Some(shortcut) = keys::shortcut_for(&keystroke.key, mods, is_mac) {
            match shortcut {
                Shortcut::Copy => {
                    self.copy_selection(cx);
                    cx.stop_propagation();
                    return;
                }
                Shortcut::CopyIfSelected => {
                    if self.copy_selection(cx) {
                        cx.stop_propagation();
                        return;
                    }
                    // Nothing selected: fall through and send Ctrl+Insert.
                }
                Shortcut::Paste => {
                    self.paste_clipboard(cx);
                    cx.stop_propagation();
                    return;
                }
                Shortcut::SelectAll => {
                    self.select_all(cx);
                    cx.stop_propagation();
                    return;
                }
                Shortcut::Search => {
                    self.open_search(cx);
                    cx.stop_propagation();
                    return;
                }
                Shortcut::ZoomIn => {
                    self.zoom(1.0, cx);
                    cx.stop_propagation();
                    return;
                }
                Shortcut::ZoomOut => {
                    self.zoom(-1.0, cx);
                    cx.stop_propagation();
                    return;
                }
                Shortcut::ZoomReset => {
                    self.reset_zoom(cx);
                    cx.stop_propagation();
                    return;
                }
            }
        }

        // Unhandled platform-modifier chords belong to the application.
        if mods.platform {
            return;
        }

        // AltGr / IME character-preferred input: send the typed text as UTF-8.
        if event.prefer_character_input {
            if let Some(text) = keystroke.key_char.as_deref().filter(|t| !t.is_empty()) {
                self.send_text_input(text, cx);
                cx.stop_propagation();
                return;
            }
        }

        let mapped =
            keys::map_keystroke(&keystroke.key, keystroke.key_char.as_deref(), mods, is_mac);
        if self.send_mapped_key(&mapped, cx) {
            cx.stop_propagation();
        }
    }

    /// Encode and send a mapped key to the remote terminal. Returns whether
    /// bytes were produced.
    fn send_mapped_key(&mut self, mapped: &MappedKey, cx: &mut Context<Self>) -> bool {
        let encoded = {
            let mut engine = lock(&self.engine);
            let encoded = backend::encode_key(&engine, mapped);
            if encoded.is_some() {
                backend::scroll_to_bottom(&mut engine);
            }
            encoded
        };
        if let Some(bytes) = encoded {
            self.reset_cursor_blink(cx);
            self.send_bytes(&bytes);
            true
        } else {
            false
        }
    }

    fn send_action_tab(&mut self, shift: bool, cx: &mut Context<Self>) {
        let mut modifiers = Modifiers::default();
        modifiers.shift = shift;
        let mods = Mods::from_gpui(modifiers);
        let is_mac = cfg!(target_os = "macos");
        let mapped = keys::map_keystroke("tab", None, mods, is_mac);
        let _ = self.send_mapped_key(&mapped, cx);
    }

    fn on_terminal_tab(&mut self, _: &TerminalTab, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_open {
            self.send_action_tab(false, cx);
        }
        cx.stop_propagation();
    }

    fn on_terminal_back_tab(
        &mut self,
        _: &TerminalBackTab,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search_open {
            self.send_action_tab(true, cx);
        }
        cx.stop_propagation();
    }

    fn send_text_input(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        {
            let mut engine = lock(&self.engine);
            backend::scroll_to_bottom(&mut engine);
        }
        self.send_bytes(text.as_bytes());
        self.reset_cursor_blink(cx);
    }

    fn on_search_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let mods = Mods::from_gpui(ks.modifiers);
        let is_mac = cfg!(target_os = "macos");
        match ks.key.as_str() {
            "escape" => {
                self.close_search(cx);
                return;
            }
            "enter" => {
                let direction = if mods.shift {
                    ViewSearchDirection::Previous
                } else {
                    ViewSearchDirection::Next
                };
                self.run_search(direction);
                cx.notify();
                return;
            }
            "backspace" => {
                self.search_query.pop();
                self.update_search_after_query_change();
                cx.notify();
                return;
            }
            "u" if mods.control || mods.platform => {
                self.search_query.clear();
                self.update_search_after_query_change();
                cx.notify();
                return;
            }
            _ => {}
        }
        if keys::shortcut_for(&ks.key, mods, is_mac) == Some(Shortcut::Paste) {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.search_query.push_str(&text.replace('\n', " "));
                self.update_search_after_query_change();
                cx.notify();
            }
            return;
        }
        if !mods.control && !mods.platform && !mods.alt {
            let typed = ks.key_char.as_deref().or_else(|| match ks.key.as_str() {
                "space" => Some(" "),
                _ => None,
            });
            if let Some(text) = typed {
                if text.chars().any(|ch| !ch.is_control()) {
                    self.search_query.push_str(text);
                    self.update_search_after_query_change();
                    cx.notify();
                }
            }
        }
    }

    fn handle_mouse_down(
        &mut self,
        button: ViewMouseButton,
        row: usize,
        col: usize,
        click_count: usize,
        modifiers: Modifiers,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if self.context_menu.take().is_some() {
            self.context_menu_subscription = None;
            cx.notify();
        }
        self.reset_cursor_blink(cx);

        let mouse_mods = ViewMouseModifiers {
            ctrl: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
        };
        // Shift overrides application mouse reporting so text can be selected.
        let local_override = modifiers.shift || self.reported_button.is_some();
        let encoded = if local_override {
            None
        } else {
            let engine = lock(&self.engine);
            backend::encode_mouse_down(&engine, row, col, button, mouse_mods)
        };
        if let Some(bytes) = encoded {
            self.send_bytes(&bytes);
            self.reported_button = Some(button);
            self.reported_cell = Some((row, col));
            return;
        }

        match button {
            ViewMouseButton::Left => {
                let has_selection = {
                    let engine = lock(&self.engine);
                    backend::selection_text(&engine)
                        .map(|text| !text.is_empty())
                        .unwrap_or(false)
                };
                if modifiers.shift && has_selection {
                    self.selecting = true;
                    self.update_selection_point(row, col, cx);
                } else {
                    let kind = if click_count >= 3 {
                        ViewSelectionKind::Line
                    } else if click_count == 2 {
                        ViewSelectionKind::Word
                    } else if modifiers.alt {
                        ViewSelectionKind::Block
                    } else {
                        ViewSelectionKind::Simple
                    };
                    {
                        let mut engine = lock(&self.engine);
                        backend::start_selection(&mut engine, row, col, kind);
                    }
                    self.selecting = true;
                    cx.notify();
                }
            }
            ViewMouseButton::Middle => {
                self.paste_clipboard(cx);
            }
            ViewMouseButton::Right => {
                self.open_context_menu(position, window, cx);
            }
        }
    }

    fn handle_mouse_up(
        &mut self,
        button: ViewMouseButton,
        row: usize,
        col: usize,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        let mouse_mods = ViewMouseModifiers {
            ctrl: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
        };
        if self.reported_button == Some(button) {
            let encoded = {
                let engine = lock(&self.engine);
                backend::encode_mouse_up(&engine, row, col, button, mouse_mods)
            };
            if let Some(bytes) = encoded {
                self.send_bytes(&bytes);
            }
            self.reported_button = None;
            self.reported_cell = None;
        }
        if button == ViewMouseButton::Left && self.selecting {
            self.update_selection_point(row, col, cx);
            self.selecting = false;
            if self.options.copy_on_select {
                self.copy_selection(cx);
            }
            cx.notify();
        }
    }

    fn handle_mouse_move(
        &mut self,
        row: usize,
        col: usize,
        hovered: bool,
        left_down: bool,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        if self.selecting && left_down {
            self.update_selection_point(row, col, cx);
        }
        let mouse_mods = ViewMouseModifiers {
            ctrl: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
        };
        if let Some(button) = self.reported_button {
            if self.reported_cell != Some((row, col)) {
                let encoded = {
                    let engine = lock(&self.engine);
                    backend::encode_mouse_move(&engine, row, col, Some(button), mouse_mods)
                };
                if let Some(bytes) = encoded {
                    self.send_bytes(&bytes);
                    self.reported_cell = Some((row, col));
                }
            }
        } else if hovered && !self.selecting {
            let encoded = {
                let engine = lock(&self.engine);
                backend::encode_mouse_move(&engine, row, col, None, mouse_mods)
            };
            if let Some(bytes) = encoded {
                if self.reported_cell != Some((row, col)) {
                    self.send_bytes(&bytes);
                    self.reported_cell = Some((row, col));
                }
            }
        }
    }

    fn update_selection_point(&mut self, row: usize, col: usize, cx: &mut Context<Self>) {
        {
            let mut engine = lock(&self.engine);
            backend::update_selection(&mut engine, row, col);
        }
        cx.notify();
    }

    fn handle_scroll(
        &mut self,
        delta: ScrollDelta,
        row: usize,
        col: usize,
        line_height: Pixels,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        // GPUI: positive y scrolls up / toward earlier content.
        let mut lines = match delta {
            ScrollDelta::Lines(delta) => {
                self.scroll_accumulator = 0.0;
                delta.y.round() as i32
            }
            ScrollDelta::Pixels(delta) => {
                self.scroll_accumulator += delta.y.as_f32() / line_height.as_f32().max(1.0);
                let complete = self.scroll_accumulator.trunc() as i32;
                self.scroll_accumulator -= complete as f32;
                complete.clamp(-12, 12)
            }
        };
        if lines == 0 {
            return;
        }
        let modes = {
            let engine = lock(&self.engine);
            backend::modes(&engine)
        };
        let mouse_mods = ViewMouseModifiers {
            ctrl: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
        };
        if modes.mouse_mode() && !modifiers.shift {
            lines = lines.clamp(-12, 12);
            let up = lines > 0;
            let mut out = Vec::new();
            {
                let engine = lock(&self.engine);
                for _ in 0..lines.unsigned_abs() {
                    if let Some(bytes) =
                        backend::encode_mouse_wheel(&engine, row, col, up, mouse_mods)
                    {
                        out.extend_from_slice(&bytes);
                    }
                }
            }
            self.send_bytes(&out);
        } else if modes.contains(model::ViewModes::ALT_SCREEN)
            && modes.contains(model::ViewModes::ALTERNATE_SCROLL)
        {
            let sequence: &[u8] = if lines > 0 { b"\x1bOA" } else { b"\x1bOB" };
            let mut out = Vec::with_capacity(lines.unsigned_abs() as usize * sequence.len());
            for _ in 0..lines.unsigned_abs().min(12) {
                out.extend_from_slice(sequence);
            }
            self.send_bytes(&out);
        } else {
            {
                let mut engine = lock(&self.engine);
                backend::scroll(&mut engine, lines);
            }
            cx.notify();
        }
    }

    fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_selection = {
            let engine = lock(&self.engine);
            backend::selection_text(&engine)
                .map(|text| !text.is_empty())
                .unwrap_or(false)
        };
        let weak = cx.weak_entity();
        let copy_weak = weak.clone();
        let paste_weak = weak.clone();
        let select_all_weak = weak.clone();
        let clear_weak = weak.clone();
        let search_weak = weak.clone();
        let action_context = self.focus_handle.clone();
        let menu = PopupMenu::build(window, cx, move |menu, _window, _cx| {
            menu.action_context(action_context)
                .item(
                    PopupMenuItem::new("Copy")
                        .disabled(!has_selection)
                        .on_click(move |_, _, cx| {
                            let _ = copy_weak.update(cx, |view, cx| {
                                view.copy_selection(cx);
                            });
                        }),
                )
                .item(PopupMenuItem::new("Paste").on_click(move |_, _, cx| {
                    let _ = paste_weak.update(cx, |view, cx| {
                        view.paste_clipboard(cx);
                    });
                }))
                .item(PopupMenuItem::new("Select All").on_click(move |_, _, cx| {
                    let _ = select_all_weak.update(cx, |view, cx| {
                        view.select_all(cx);
                    });
                }))
                .separator()
                .item(
                    PopupMenuItem::new("Clear Scrollback").on_click(move |_, _, cx| {
                        let _ = clear_weak.update(cx, |view, cx| {
                            view.clear_scrollback(cx);
                        });
                    }),
                )
                .item(PopupMenuItem::new("Find...").on_click(move |_, _, cx| {
                    let _ = search_weak.update(cx, |view, cx| {
                        view.open_search(cx);
                    });
                }))
        });
        let terminal = cx.weak_entity();
        let subscription = window.subscribe(&menu, cx, move |_, _: &DismissEvent, _, cx| {
            let _ = terminal.update(cx, |terminal, cx| {
                terminal.context_menu = None;
                terminal.context_menu_subscription = None;
                cx.notify();
            });
        });
        menu.focus_handle(cx).focus(window, cx);
        self.context_menu = Some((menu, position));
        self.context_menu_subscription = Some(subscription);
        cx.notify();
    }

    fn render_search_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let has_query = !self.search_query.is_empty();
        let query_text: SharedString = if has_query {
            self.search_query.clone().into()
        } else {
            "Find...".into()
        };
        div()
            .id("lilac-terminal-search-bar")
            .occlude()
            .absolute()
            .top(px(8.))
            .right(px(12.))
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .rounded(px(8.))
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            .text_size(px(13.))
            .text_color(theme.foreground)
            .child(
                div()
                    .min_w(px(150.))
                    .text_color(if has_query {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    })
                    .child(query_text),
            )
            .child(
                div()
                    .id("lilac-terminal-search-prev")
                    .px_1()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .child("‹")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_search(ViewSearchDirection::Previous);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("lilac-terminal-search-next")
                    .px_1()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .child("›")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_search(ViewSearchDirection::Next);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("lilac-terminal-search-close")
                    .px_1()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .child("×")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close_search(cx);
                    })),
            )
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let length = self.marked_text.encode_utf16().count();
        adjusted_range.replace(0..length);
        Some(self.marked_text.clone())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.marked_selection.clone(),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        (!self.marked_text.is_empty()).then(|| 0..self.marked_text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.marked_text.clear();
        self.marked_selection = 0..0;
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, _window: &mut Window, cx: &mut Context<Self>) {
        self.paste_item(item, cx);
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text.clear();
        self.marked_selection = 0..0;
        if self.search_open {
            if !text.is_empty() && !text.chars().all(|c| c.is_control()) {
                self.search_query.push_str(text);
                self.update_search_after_query_change();
            }
            cx.notify();
            return;
        }
        if !text.is_empty() {
            self.send_text_input(text, cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset_cursor_blink(cx);
        self.marked_text = new_text.to_owned();
        let length = new_text.encode_utf16().count();
        self.marked_selection = new_selected_range.unwrap_or(length..length);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.ime_cursor_bounds
            .or_else(|| self.viewport.map(|viewport| viewport.cursor_bounds))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.marked_selection.end)
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.marked_text.encode_utf16().count())
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        true
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_subscriptions.is_none() {
            let focus_in = cx.on_focus(&self.focus_handle, window, |this, _, cx| {
                if !this.focused {
                    this.focused = true;
                    this.cursor_visible = true;
                    this.send_focus_event(true);
                    cx.notify();
                }
            });
            let focus_out = cx.on_blur(&self.focus_handle, window, |this, _, cx| {
                if this.focused {
                    this.focused = false;
                    this.cursor_visible = false;
                    this.selecting = false;
                    this.send_focus_event(false);
                    cx.notify();
                }
            });
            self.focus_subscriptions = Some((focus_in, focus_out));
        }

        let family = self.effective_family(window);
        let mut element_options = self.options.clone();
        element_options.font_family = family.to_string();

        let snapshot = {
            let mut engine = lock(&self.engine);
            backend::snapshot(&mut engine)
        };
        let is_focused = self.focus_handle.is_focused(window);
        if is_focused != self.focused {
            self.focused = is_focused;
            self.cursor_visible = true;
            if !is_focused {
                self.selecting = false;
            }
            self.send_focus_event(is_focused);
        }
        let blink_enabled = self.options.cursor_blink && self.engine_cursor_blink;
        let show_cursor = if blink_enabled {
            self.cursor_visible && is_focused
        } else {
            is_focused
        };

        let view = cx.entity();
        let element = TerminalElement {
            view,
            snapshot,
            focus_handle: self.focus_handle.clone(),
            cursor_visible: show_cursor,
            marked_text: self.marked_text.clone(),
            options: element_options,
            requested_size: self.requested_size,
        };

        let context_menu = self.context_menu.clone();
        let search_open = self.search_open;

        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(self.options.background.to_hsla())
            .text_color(self.options.foreground.to_hsla())
            .child(
                div()
                    .id(self.element_id.clone())
                    .key_context(TERMINAL_KEY_CONTEXT)
                    .track_focus(&self.focus_handle)
                    .size_full()
                    .cursor_text()
                    .on_key_down(cx.listener(Self::on_key_down))
                    .on_action(cx.listener(Self::on_terminal_tab))
                    .on_action(cx.listener(Self::on_terminal_back_tab))
                    .child(element),
            )
            .when(search_open, |root| root.child(self.render_search_bar(cx)))
            .when_some(context_menu, |root, (menu, position)| {
                root.child(
                    deferred(
                        anchored()
                            .position(position)
                            .snap_to_window_with_margin(px(8.))
                            .child(menu),
                    )
                    .with_priority(gpui_kit::base::POPUP_PRIORITY),
                )
            })
    }
}

struct TerminalElement {
    view: Entity<TerminalView>,
    snapshot: ViewSnapshot,
    focus_handle: FocusHandle,
    cursor_visible: bool,
    marked_text: String,
    options: TerminalViewOptions,
    requested_size: Option<(usize, usize)>,
}

struct PreparedRow {
    row: usize,
    line: ShapedLine,
}

struct PrePreedit {
    bounds: Bounds<Pixels>,
    line: ShapedLine,
    background: PaintQuad,
}

struct TerminalPaintState {
    hitbox: Hitbox,
    geometry: Geometry,
    rows: Vec<PreparedRow>,
    backgrounds: Vec<PaintQuad>,
    preedit: Option<PrePreedit>,
    cursor_quad: Option<PaintQuad>,
    ime_cursor_bounds: Bounds<Pixels>,
}

fn measure_cell_width(base_font: &Font, font_size: Pixels, window: &Window) -> Pixels {
    let run = TextRun {
        len: 1,
        font: base_font.clone(),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let width = window
        .text_system()
        .shape_line("M".into(), font_size, &[run], None)
        .width();
    window.pixel_snap(width).max(px(1.0))
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = TerminalPaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let bounds = window.pixel_snap_bounds(bounds);
        let options = self.options.clone();
        let font_size = px(options.font_size.max(1.0));
        let base_font = font(&options.font_family);
        let line_height = window
            .pixel_snap(font_size * options.line_height.max(1.0))
            .max(px(1.0));
        let cell_width = measure_cell_width(&base_font, font_size, window);
        // The engine clamps cols to at least 2; mirror that so the grid we
        // paint matches the snapshot dimensions.
        let cols = ((bounds.size.width / cell_width).floor() as usize).max(2);
        let rows = ((bounds.size.height / line_height).floor() as usize).max(1);

        if self.requested_size != Some((cols, rows)) {
            let view = self.view.clone();
            cx.defer(move |cx| {
                view.update(cx, |view, cx| view.apply_grid_size(cols, rows, cx));
            });
        }

        let geometry = Geometry {
            bounds,
            cell_width,
            line_height,
            cols,
            rows,
        };
        let cursor = self.snapshot.cursor;
        let cursor_on = self.cursor_visible && cursor.visible && self.marked_text.is_empty();
        let block_cursor = cursor_on && matches!(cursor.shape, model::ViewCursorShape::Block);
        let default_bg = options.background;
        let empty_cell = model::ViewCell::default();
        let mut backgrounds: Vec<PaintQuad> = Vec::new();
        let mut prepared_rows: Vec<PreparedRow> = Vec::with_capacity(rows);

        for row in 0..rows {
            let mut text = String::with_capacity(cols * 2);
            let mut runs: Vec<TextRun> = Vec::new();
            let mut has_text = false;
            let mut bg_run_color = default_bg;
            let mut bg_run_start = 0usize;

            for col in 0..cols {
                let cell: &model::ViewCell = self.snapshot.cell(row, col).unwrap_or(&empty_cell);
                let flags = cell.flags;
                let (fg, bg) = options.resolve_cell_colors(cell.fg, cell.bg, flags);
                let selected = flags.contains(model::ViewFlags::SELECTED);
                let highlighted = flags.contains(model::ViewFlags::SEARCH_MATCH);
                let mut display_bg = bg;
                if highlighted {
                    display_bg = options.search_highlight;
                }
                if selected {
                    display_bg = options.selection;
                }
                let is_cursor_block = block_cursor && row == cursor.row && col == cursor.col;
                let mut text_fg = if flags.contains(model::ViewFlags::HIDDEN) {
                    display_bg
                } else {
                    fg
                };
                if is_cursor_block {
                    display_bg = options.cursor;
                    text_fg = options.background;
                }

                if col == 0 {
                    bg_run_color = display_bg;
                    bg_run_start = 0;
                } else if display_bg != bg_run_color {
                    if bg_run_color != default_bg && col > bg_run_start {
                        backgrounds.push(fill(
                            geometry.cell_bounds(bg_run_start, row, col - bg_run_start),
                            bg_run_color.to_hsla(),
                        ));
                    }
                    bg_run_color = display_bg;
                    bg_run_start = col;
                }

                let glyph = cell_glyph(cell);
                if glyph != " " {
                    has_text = true;
                }
                text.push_str(glyph);

                let mut font = base_font.clone();
                if flags.contains(model::ViewFlags::BOLD) {
                    font = font.bold();
                }
                if flags.contains(model::ViewFlags::ITALIC) {
                    font = font.italic();
                }
                let color = text_fg.to_hsla();
                let underline = if flags.underline() {
                    Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(color),
                        wavy: false,
                    })
                } else {
                    None
                };
                let strikethrough = if flags.contains(model::ViewFlags::STRIKEOUT) {
                    Some(StrikethroughStyle {
                        thickness: px(1.0),
                        color: Some(color),
                    })
                } else {
                    None
                };
                let run = TextRun {
                    len: glyph.len(),
                    font,
                    color,
                    background_color: None,
                    underline,
                    strikethrough,
                };
                match runs.last_mut() {
                    Some(last)
                        if last.font == run.font
                            && last.color == run.color
                            && last.underline == run.underline
                            && last.strikethrough == run.strikethrough =>
                    {
                        last.len += run.len;
                    }
                    _ => runs.push(run),
                }
            }

            if bg_run_color != default_bg && cols > bg_run_start {
                backgrounds.push(fill(
                    geometry.cell_bounds(bg_run_start, row, cols - bg_run_start),
                    bg_run_color.to_hsla(),
                ));
            }

            if has_text && !runs.is_empty() {
                let line = window.text_system().shape_line(
                    SharedString::from(text),
                    font_size,
                    &runs,
                    Some(cell_width),
                );
                prepared_rows.push(PreparedRow { row, line });
            }
        }

        let cursor_row = cursor.row.min(rows.saturating_sub(1));
        let cursor_col = cursor.col.min(cols.saturating_sub(1));
        let cursor_bounds = geometry.cell_bounds(cursor_col, cursor_row, 1);
        let cursor_color = options.cursor.to_hsla();
        let cursor_quad = if cursor_on
            && cursor.visible
            && !matches!(cursor.shape, model::ViewCursorShape::Block)
        {
            match cursor.shape {
                model::ViewCursorShape::Bar => {
                    let width = if cell_width < px(2.0) {
                        cell_width
                    } else {
                        px(2.0)
                    };
                    Some(fill(
                        Bounds::new(cursor_bounds.origin, size(width, cursor_bounds.size.height)),
                        cursor_color,
                    ))
                }
                model::ViewCursorShape::Underline => {
                    let thickness = if line_height < px(2.0) {
                        line_height
                    } else {
                        px(2.0)
                    };
                    Some(fill(
                        Bounds::new(
                            point(
                                cursor_bounds.origin.x,
                                cursor_bounds.origin.y + cursor_bounds.size.height - thickness,
                            ),
                            size(cursor_bounds.size.width, thickness),
                        ),
                        cursor_color,
                    ))
                }
                model::ViewCursorShape::HollowBlock => {
                    Some(outline(cursor_bounds, cursor_color, BorderStyle::Solid))
                }
                model::ViewCursorShape::Block => None,
            }
        } else {
            None
        };

        let preedit = if !self.marked_text.is_empty() {
            let line = window.text_system().shape_line(
                SharedString::from(self.marked_text.clone()),
                font_size,
                &[TextRun {
                    len: self.marked_text.len(),
                    font: base_font.clone(),
                    color: options.foreground.to_hsla(),
                    background_color: None,
                    underline: Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(options.cursor.to_hsla()),
                        wavy: false,
                    }),
                    strikethrough: None,
                }],
                None,
            );
            let width = if line.width() > cell_width {
                line.width()
            } else {
                cell_width
            };
            let bg_bounds = Bounds::new(cursor_bounds.origin, size(width, line_height));
            Some(PrePreedit {
                bounds: bg_bounds,
                line,
                background: fill(bg_bounds, options.selection.to_hsla()),
            })
        } else {
            None
        };

        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        TerminalPaintState {
            hitbox,
            geometry,
            rows: prepared_rows,
            backgrounds,
            preedit,
            cursor_quad,
            ime_cursor_bounds: cursor_bounds,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        state: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.handle_input(
            &self.focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        let geometry = state.geometry;
        let viewport = Viewport {
            cursor_bounds: state.ime_cursor_bounds,
        };
        let view = self.view.clone();
        view.update(cx, |view, _| {
            view.viewport = Some(viewport);
            view.ime_cursor_bounds = Some(state.ime_cursor_bounds);
        });

        let background = self.options.background.to_hsla();
        let mask = ContentMask { bounds };
        window.with_content_mask(Some(mask), |window| {
            window.paint_quad(fill(bounds, background));
            for quad in state.backgrounds.drain(..) {
                window.paint_quad(quad);
            }
            for prepared in &state.rows {
                let origin = point(
                    bounds.origin.x,
                    bounds.origin.y + geometry.line_height * prepared.row as f32,
                );
                let _ = prepared.line.paint(
                    origin,
                    geometry.line_height,
                    TextAlign::Left,
                    Some(bounds.size.width),
                    window,
                    cx,
                );
            }
            if let Some(preedit) = state.preedit.take() {
                let origin = preedit.bounds.origin;
                let width = preedit.bounds.size.width;
                window.paint_quad(preedit.background);
                let _ = preedit.line.paint(
                    origin,
                    geometry.line_height,
                    TextAlign::Left,
                    Some(width),
                    window,
                    cx,
                );
            }
            if let Some(quad) = state.cursor_quad.take() {
                window.paint_quad(quad);
            }
        });

        let hitbox = state.hitbox.clone();
        let view = self.view.clone();
        window.on_mouse_event({
            let hitbox = hitbox.clone();
            let view = view.clone();
            move |event: &MouseDownEvent, phase, window, cx| {
                if !phase.bubble() || !hitbox.is_hovered(window) {
                    return;
                }
                let Some((row, col)) = geometry.cell_at(event.position) else {
                    return;
                };
                let button = match event.button {
                    MouseButton::Left => ViewMouseButton::Left,
                    MouseButton::Middle => ViewMouseButton::Middle,
                    MouseButton::Right => ViewMouseButton::Right,
                    _ => return,
                };
                let click_count = event.click_count;
                let modifiers = event.modifiers;
                let position = event.position;
                view.update(cx, |view, cx| {
                    view.handle_mouse_down(
                        button,
                        row,
                        col,
                        click_count,
                        modifiers,
                        position,
                        window,
                        cx,
                    );
                });
                cx.stop_propagation();
            }
        });

        window.on_mouse_event({
            let view = view.clone();
            move |event: &MouseMoveEvent, phase, window, cx| {
                if !phase.bubble() {
                    return;
                }
                let hovered = hitbox.is_hovered(window);
                let left_down = event.dragging();
                if !hovered && event.pressed_button.is_none() {
                    return;
                }
                let (row, col) = match geometry.cell_at(event.position) {
                    Some(cell) => cell,
                    None => geometry.nearest_cell(event.position),
                };
                let modifiers = event.modifiers;
                view.update(cx, |view, cx| {
                    view.handle_mouse_move(row, col, hovered, left_down, modifiers, cx);
                });
            }
        });

        window.on_mouse_event({
            let view = view.clone();
            move |event: &MouseUpEvent, phase, _window, cx| {
                if !phase.capture() {
                    return;
                }
                let button = match event.button {
                    MouseButton::Left => ViewMouseButton::Left,
                    MouseButton::Middle => ViewMouseButton::Middle,
                    MouseButton::Right => ViewMouseButton::Right,
                    _ => return,
                };
                let (row, col) = geometry.nearest_cell(event.position);
                let modifiers = event.modifiers;
                view.update(cx, |view, cx| {
                    view.handle_mouse_up(button, row, col, modifiers, cx);
                });
            }
        });

        window.on_mouse_event({
            let view = view.clone();
            let hitbox = state.hitbox.clone();
            move |event: &ScrollEvent, phase, window, cx| {
                if !phase.bubble() || !hitbox.should_handle_scroll(window) {
                    return;
                }
                let (row, col) = geometry.nearest_cell(event.position);
                let delta = event.delta;
                let modifiers = event.modifiers;
                let line_height = geometry.line_height;
                view.update(cx, |view, cx| {
                    view.handle_scroll(delta, row, col, line_height, modifiers, cx);
                });
                cx.stop_propagation();
            }
        });
    }
}
