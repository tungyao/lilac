//! 内置文本编辑器的独立弹窗窗口：每个文件一个独立 OS 窗口，
//! 带语法高亮、查找替换、跳转行、自动换行、字号缩放与状态栏。
//! 远程文件复用 SFTP 标签页的工作器连接读写（经 `SftpView` 转发完成事件），
//! 保存时按「传输备份」开关先备份旧文件。

use crate::models::format_size;
use crate::sftp_backend::{EditorFileContent, SftpWorkerCommand};
use crate::sftp_view::text_language_for;
use crate::widgets::icon;
use gpui_kit::assets::IconName;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{
    Editor, EditorState as CodeEditorState, Input, InputEvent, InputState,
};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::mpsc::UnboundedSender;

/// 编辑器窗口事件（由 `SftpView` 订阅后刷新面板并关闭窗口）。
#[derive(Clone, Debug)]
pub enum EditorWindowEvent {
    /// 文件已保存（本地已写盘 / 远端已写回）。
    Saved,
    /// 请求关闭窗口（保存并关闭、干净关闭、放弃修改）。
    Closed,
    /// 远端保存请求已发出（携带 request_id，父级据此转发完成事件）。
    SaveRequested(u64),
}

#[derive(Clone)]
pub(crate) enum EditorSource {
    Local(PathBuf),
    Remote(String),
}

/// 二进制文件十六进制预览最多展示的字节数。
pub(crate) const HEX_PREVIEW_BYTES: usize = 256 * 1024;

/// 编辑器打开计划：任意文件都可打开——UTF-8 文本可编辑；过大文本只读预览开头；
/// 二进制/非 UTF-8 文件以十六进制只读预览，避免把字节当文本保存而毁原文件。
#[derive(Clone, Debug)]
pub struct EditorOpenPlan {
    pub content: String,
    pub editable: bool,
    pub binary: bool,
    pub notice: Option<String>,
}

/// 严格 UTF-8 解码；仅当结尾是被截断的多字节字符时丢弃尾巴再试。
fn strict_utf8_prefix(bytes: &[u8]) -> Option<String> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.to_string()),
        Err(err) if err.error_len().is_none() => std::str::from_utf8(&bytes[..err.valid_up_to()])
            .ok()
            .map(str::to_string),
        Err(_) => None,
    }
}

/// 把原始字节分类为编辑器打开计划（本地与远端共用）。
pub(crate) fn classify_editor_bytes(bytes: &[u8], truncated: bool) -> EditorOpenPlan {
    let probe_nul = bytes[..bytes.len().min(8192)].contains(&0);
    if !probe_nul {
        if let Some(text) = strict_utf8_prefix(bytes) {
            if !truncated {
                return EditorOpenPlan {
                    content: text,
                    editable: true,
                    binary: false,
                    notice: None,
                };
            }
            return EditorOpenPlan {
                content: text,
                editable: false,
                binary: false,
                notice: Some(format!(
                    "文件过大，仅显示开头 {}（只读预览）。",
                    format_size(bytes.len() as u64)
                )),
            };
        }
    }
    let shown = &bytes[..bytes.len().min(HEX_PREVIEW_BYTES)];
    let notice = if truncated {
        format!(
            "该文件为二进制/非 UTF-8 内容且过大，仅显示开头 {} 的十六进制（只读）。",
            format_size(shown.len() as u64)
        )
    } else if bytes.len() > shown.len() {
        format!(
            "二进制文件，仅显示前 {} 的十六进制（只读）。",
            format_size(shown.len() as u64)
        )
    } else {
        "二进制/非 UTF-8 文件，以下为十六进制只读预览（当文本编辑会破坏文件内容）。".to_string()
    };
    EditorOpenPlan {
        content: hex_dump(shown),
        editable: false,
        binary: true,
        notice: Some(notice),
    }
}

/// 经典十六进制转储：偏移 + 16 字节/行十六进制 + ASCII 边栏。
fn hex_dump(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len().saturating_mul(4) + 64);
    for (index, chunk) in bytes.chunks(16).enumerate() {
        let _ = write!(out, "{:08x}  ", index * 16);
        for byte in chunk {
            let _ = write!(out, "{byte:02x} ");
        }
        if chunk.len() < 16 {
            out.push_str(&"   ".repeat(16 - chunk.len()));
        }
        out.push_str(" |");
        for &byte in chunk {
            out.push(if byte.is_ascii_graphic() || byte == b' ' {
                byte as char
            } else {
                '.'
            });
        }
        out.push_str("|\n");
    }
    if bytes.is_empty() {
        out.push_str("(空)\n");
    }
    out
}

static EDITOR_REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);

/// 编辑器读写请求的全局唯一编号（在多个编辑器窗口间分配）。
pub(crate) fn next_editor_request_id() -> u64 {
    EDITOR_REQUEST_SEQ.fetch_add(1, Ordering::SeqCst)
}

struct FindPanel {
    open: bool,
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    sensitive: bool,
    status: Option<String>,
}

pub struct EditorWindowView {
    source: EditorSource,
    name: String,
    path_label: String,
    language: &'static str,
    worker_tx: Option<UnboundedSender<SftpWorkerCommand>>,
    backup_enabled: bool,
    local_dir: PathBuf,
    input: Entity<CodeEditorState>,
    original: String,
    /// 只读预览（二进制十六进制 / 过大文件开头）：禁止保存与编辑标记脏。
    readonly: bool,
    /// 当前内容是二进制十六进制预览（状态栏显示与普通文本区分）。
    binary: bool,
    /// 打开时的提示条（如「文件过大，仅显示开头…」）。
    notice: Option<String>,
    loading: bool,
    load_failed: bool,
    saving: bool,
    save_request_id: Option<u64>,
    close_after_save: bool,
    error: Option<String>,
    confirm_close: bool,
    /// 远端读取完成待注入编辑器的内容（渲染时应用，此时持有 Window）。
    pending_content: Option<String>,
    /// 查找命中后待把焦点还给编辑器的标记（渲染时应用）。
    pending_focus_editor: bool,
    /// OS 关闭拦截是否已注册（首帧渲染时注册一次）。
    close_intercept_registered: bool,
    /// 待跳转的行号（解析后延迟到渲染时应用 set_cursor_position）。
    pending_goto: Option<usize>,
    find: FindPanel,
    goto_open: bool,
    goto_input: Entity<InputState>,
    wrap: bool,
    /// 字号档位：0=XSmall 1=Small 2=Medium(默认) 3=Large。
    zoom: u8,
    focus_handle: FocusHandle,
}

impl EventEmitter<EditorWindowEvent> for EditorWindowView {}

fn language_label(language: &str) -> &'static str {
    match language {
        "rust" => "Rust",
        "python" => "Python",
        "javascript" => "JavaScript",
        "typescript" => "TypeScript",
        "markdown" => "Markdown",
        "bash" => "Shell",
        "json" => "JSON",
        "toml" => "TOML",
        "yaml" => "YAML",
        "html" => "HTML",
        "css" => "CSS",
        "c" => "C",
        "cpp" => "C++",
        "java" => "Java",
        "go" => "Go",
        "sql" => "SQL",
        "xml" => "XML",
        "lua" => "Lua",
        "ruby" => "Ruby",
        "php" => "PHP",
        _ => "纯文本",
    }
}

impl EditorWindowView {
    fn make_input(
        name: &str,
        content: &str,
        wrap: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<CodeEditorState> {
        let language = text_language_for(name).unwrap_or("plaintext");
        cx.new(|cx| {
            CodeEditorState::new(window, cx)
                .language(language)
                .searchable(false)
                .soft_wrap(wrap)
                .default_value(content.to_string())
        })
    }

    fn make_find_panel(window: &mut Window, cx: &mut Context<Self>) -> FindPanel {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("查找内容，回车下一个"));
        let replacement =
            cx.new(|cx| InputState::new(window, cx).placeholder("替换为（留空表示删除匹配）"));
        FindPanel {
            open: false,
            query,
            replacement,
            sensitive: false,
            status: None,
        }
    }

    fn base(
        source: EditorSource,
        name: String,
        plan: EditorOpenPlan,
        worker_tx: Option<UnboundedSender<SftpWorkerCommand>>,
        backup_enabled: bool,
        local_dir: PathBuf,
        loading: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let EditorOpenPlan {
            content,
            editable,
            binary,
            notice,
        } = plan;
        let language = text_language_for(&name).unwrap_or("plaintext");
        let path_label = match &source {
            EditorSource::Local(p) => p.to_string_lossy().into_owned(),
            EditorSource::Remote(p) => p.clone(),
        };
        let input = Self::make_input(&name, &content, true, window, cx);
        let find = Self::make_find_panel(window, cx);
        let goto_input = cx.new(|cx| InputState::new(window, cx).placeholder("行号，回车跳转"));
        // 输入框会消费回车键（root capture 收不到）：订阅 PressEnter 触发查找/跳转。
        let query_sub_target = find.query.clone();
        cx.subscribe(
            &query_sub_target,
            |this, _entity, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { shift, .. } = event {
                    this.find_step_core(*shift, cx);
                }
            },
        )
        .detach();
        let goto_sub_target = goto_input.clone();
        cx.subscribe(&goto_sub_target, |this, _entity, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let raw = this.goto_input.read(cx).value().to_string();
                match raw.trim().parse::<usize>() {
                    Ok(n) if n >= 1 => {
                        this.pending_goto = Some(n);
                        this.error = None;
                    }
                    _ => {
                        this.error = Some("行号必须是正整数。".into());
                    }
                }
                cx.notify();
            }
        })
        .detach();
        Self {
            source,
            path_label,
            language,
            name,
            worker_tx,
            backup_enabled,
            local_dir,
            input,
            original: content,
            readonly: !editable,
            binary,
            notice,
            loading,
            load_failed: false,
            saving: false,
            save_request_id: None,
            close_after_save: false,
            error: None,
            confirm_close: false,
            pending_content: None,
            pending_focus_editor: false,
            close_intercept_registered: false,
            pending_goto: None,
            find,
            goto_open: false,
            goto_input,
            wrap: true,
            zoom: 2,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn new_local(
        path: PathBuf,
        name: String,
        plan: EditorOpenPlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::base(
            EditorSource::Local(path),
            name,
            plan,
            None,
            true,
            PathBuf::new(),
            false,
            window,
            cx,
        )
    }

    pub fn new_remote(
        path: String,
        name: String,
        worker_tx: Option<UnboundedSender<SftpWorkerCommand>>,
        backup_enabled: bool,
        local_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::base(
            EditorSource::Remote(path),
            name,
            EditorOpenPlan {
                content: String::new(),
                editable: true,
                binary: false,
                notice: None,
            },
            worker_tx,
            backup_enabled,
            local_dir,
            true,
            window,
            cx,
        )
    }

    pub fn is_local(&self) -> bool {
        matches!(self.source, EditorSource::Local(_))
    }

    /// 是否有未保存修改（供 OS 关闭窗口时拦截确认）。
    pub fn is_dirty(&self, cx: &App) -> bool {
        !self.readonly
            && !self.loading
            && !self.load_failed
            && self.input.read(cx).value().as_ref() != self.original.as_str()
    }

    /// OS 窗口关闭拦截：有未保存修改时显示确认条并阻止关闭。
    /// 返回是否允许关闭。
    pub fn should_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.is_dirty(cx) {
            self.confirm_close = true;
            cx.notify();
            false
        } else {
            cx.emit(EditorWindowEvent::Closed);
            true
        }
    }

    /// 远端读取完成（由 SftpView 转发）：按字节分类为可编辑文本或只读预览。
    pub fn on_remote_loaded(&mut self, content: EditorFileContent, cx: &mut Context<Self>) {
        let plan = classify_editor_bytes(&content.bytes, content.truncated);
        self.readonly = !plan.editable;
        self.binary = plan.binary;
        self.notice = plan.notice;
        self.original = plan.content.clone();
        self.pending_content = Some(plan.content);
        self.loading = false;
        self.load_failed = false;
        self.error = None;
        cx.notify();
    }

    pub fn on_remote_load_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.loading = false;
        self.load_failed = true;
        self.error = Some(error);
        cx.notify();
    }

    /// 远端保存完成（由 SftpView 转发）。
    pub fn on_remote_saved(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        self.saving = false;
        self.save_request_id = None;
        match result {
            Ok(()) => {
                self.original = self.input.read(cx).value().to_string();
                self.error = None;
                cx.emit(EditorWindowEvent::Saved);
                if self.close_after_save {
                    self.close_after_save = false;
                    cx.emit(EditorWindowEvent::Closed);
                }
            }
            Err(err) => {
                self.error = Some(err);
            }
        }
        cx.notify();
    }

    fn save(&mut self, close_after: bool, cx: &mut Context<Self>) {
        if self.readonly || self.loading || self.saving || self.load_failed {
            return;
        }
        self.error = None;
        self.confirm_close = false;
        let content = self.input.read(cx).value().to_string();
        if content == self.original {
            return;
        }
        match self.source.clone() {
            EditorSource::Local(path) => match std::fs::write(&path, content.as_bytes()) {
                Ok(()) => {
                    self.original = content;
                    cx.emit(EditorWindowEvent::Saved);
                    if close_after {
                        cx.emit(EditorWindowEvent::Closed);
                    }
                }
                Err(e) => {
                    self.error = Some(format!("写入本地文件失败：{e}"));
                }
            },
            EditorSource::Remote(path) => {
                let Some(tx) = self.worker_tx.clone() else {
                    self.error = Some("SFTP 未连接，无法保存。".into());
                    cx.notify();
                    return;
                };
                let request_id = next_editor_request_id();
                self.saving = true;
                self.save_request_id = Some(request_id);
                self.close_after_save = close_after;
                cx.emit(EditorWindowEvent::SaveRequested(request_id));
                let _ = tx.send(SftpWorkerCommand::WriteTextFile {
                    request_id,
                    path,
                    content: content.into_bytes(),
                    backup: self.backup_enabled,
                    local_dir: self.local_dir.clone(),
                });
            }
        }
        cx.notify();
    }

    fn request_close(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.is_dirty(cx) {
            if self.loading {
                cx.emit(EditorWindowEvent::Closed);
            } else {
                self.confirm_close = true;
            }
            cx.notify();
        } else {
            cx.emit(EditorWindowEvent::Closed);
        }
    }

    fn rebuild_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let position = self.input.read(cx).cursor_position();
        let input = Self::make_input(&self.name, &text, self.wrap, window, cx);
        input.update(cx, |state, cx| {
            state.set_cursor_position(position, window, cx);
        });
        self.input = input;
    }

    fn toggle_find(&mut self, replace_mode: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.find.open = !self.find.open || replace_mode;
        if self.find.open {
            self.find.status = None;
            let target = if replace_mode {
                self.find.replacement.clone()
            } else {
                self.find.query.clone()
            };
            let handle = target.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
        cx.notify();
    }

    fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn find_step_core(&mut self, backwards: bool, cx: &mut Context<Self>) {
        let query = self.find.query.read(cx).value().to_string();
        if query.is_empty() {
            self.find.status = Some("请输入查找内容。".into());
            cx.notify();
            return;
        }
        let (text, from) = {
            let state = self.input.read(cx);
            let text = state.value().to_string();
            let from = if backwards {
                state
                    .selections()
                    .first()
                    .map(|(range, _)| range.start)
                    .unwrap_or(0)
            } else {
                state
                    .selections()
                    .first()
                    .map(|(range, _)| range.end)
                    .unwrap_or(0)
            };
            (text, from)
        };
        match find_match(&text, &query, from, self.find.sensitive, backwards) {
            Some(range) => {
                self.find.status = None;
                let input = self.input.clone();
                input.update(cx, |state, cx| {
                    state.set_selections(vec![(range, false)], cx);
                });
                self.pending_focus_editor = true;
            }
            None => {
                self.find.status = Some("未找到匹配。".into());
            }
        }
        cx.notify();
    }

    fn find_step(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.find_step_core(backwards, cx);
        self.focus_editor(window, cx);
    }

    fn replace_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.find.query.read(cx).value().to_string();
        let replacement = self.find.replacement.read(cx).value().to_string();
        if query.is_empty() {
            self.find.status = Some("请输入查找内容。".into());
            cx.notify();
            return;
        }
        let text = self.input.read(cx).value().to_string();
        let from = self
            .input
            .read(cx)
            .selections()
            .first()
            .map(|(range, _)| range.end)
            .unwrap_or(0);
        let Some(range) = find_match(&text, &query, from, self.find.sensitive, false) else {
            self.find.status = Some("未找到可替换的匹配。".into());
            cx.notify();
            return;
        };
        let input = self.input.clone();
        input.update(cx, |state, cx| {
            state.set_selections(vec![(range, false)], cx);
            state.replace(replacement, window, cx);
        });
        self.find.status = None;
        self.focus_editor(window, cx);
        cx.notify();
    }

    fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.find.query.read(cx).value().to_string();
        let replacement = self.find.replacement.read(cx).value().to_string();
        if query.is_empty() {
            self.find.status = Some("请输入查找内容。".into());
            cx.notify();
            return;
        }
        let text = self.input.read(cx).value().to_string();
        let (new_text, count) =
            replace_all_matches(&text, &query, &replacement, self.find.sensitive);
        if count == 0 {
            self.find.status = Some("未找到可替换的匹配。".into());
            cx.notify();
            return;
        }
        let position = self.input.read(cx).cursor_position();
        let input = self.input.clone();
        input.update(cx, |state, cx| {
            state.replace_all(new_text, window, cx);
            state.set_cursor_position(position, window, cx);
        });
        self.find.status = Some(format!("已替换 {count} 处。"));
        self.focus_editor(window, cx);
        cx.notify();
    }

    fn goto_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.goto_input.read(cx).value().to_string();
        let Ok(target) = raw.trim().parse::<usize>() else {
            self.error = Some("行号必须是正整数。".into());
            cx.notify();
            return;
        };
        let text = self.input.read(cx).value().to_string();
        let line_count = text.matches('\n').count() + 1;
        let line = target.clamp(1, line_count.max(1));
        self.error = None;
        let input = self.input.clone();
        input.update(cx, |state, cx| {
            state.set_cursor_position(
                gpui_kit::base::input::Position {
                    line: (line - 1) as u32,
                    character: 0,
                },
                window,
                cx,
            );
        });
        self.goto_open = false;
        self.focus_editor(window, cx);
        cx.notify();
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.to_lowercase();
        let mods = ev.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;
        if ctrl && !mods.alt && key == "s" {
            cx.stop_propagation();
            self.save(false, cx);
            return;
        }
        if ctrl && !mods.alt && key == "f" {
            cx.stop_propagation();
            self.toggle_find(false, window, cx);
            return;
        }
        if ctrl && !mods.alt && key == "h" {
            cx.stop_propagation();
            self.toggle_find(true, window, cx);
            return;
        }
        if ctrl && !mods.alt && key == "g" {
            cx.stop_propagation();
            self.goto_open = !self.goto_open;
            if self.goto_open {
                let handle = self.goto_input.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
            cx.notify();
            return;
        }
        if key == "escape" && !ctrl && !mods.alt {
            cx.stop_propagation();
            if self.goto_open {
                self.goto_open = false;
                self.focus_editor(window, cx);
            } else if self.find.open {
                self.find.open = false;
                self.focus_editor(window, cx);
            } else if self.confirm_close {
                self.confirm_close = false;
            } else {
                self.request_close(cx);
            }
            cx.notify();
            return;
        }
        if key == "enter" && !ctrl && !mods.alt {
            let query_focused = {
                let fh = self.find.query.read(cx).focus_handle(cx);
                window.focused(cx).as_ref() == Some(&fh)
            };
            let goto_focused = {
                let fh = self.goto_input.read(cx).focus_handle(cx);
                window.focused(cx).as_ref() == Some(&fh)
            };
            if goto_focused {
                cx.stop_propagation();
                self.goto_line(window, cx);
            } else if query_focused {
                cx.stop_propagation();
                self.find_step(mods.shift, window, cx);
            }
        }
    }
}

fn byte_eq(a: u8, b: u8, sensitive: bool) -> bool {
    if sensitive {
        a == b
    } else {
        a.eq_ignore_ascii_case(&b)
    }
}

/// 在 `text` 中从字节偏移 `from` 起查找下一个（或上一个）匹配的字节区间。
/// 前向查找包含从 `from` 处开始的匹配并环绕；反向查找取起始位置小于
/// `from` 的最后一个匹配并环绕。大小写不敏感时逐字节 ASCII 折叠比较。
pub(crate) fn find_match(
    text: &str,
    query: &str,
    from: usize,
    sensitive: bool,
    backwards: bool,
) -> Option<Range<usize>> {
    if query.is_empty() || query.len() > text.len() {
        return None;
    }
    let hay = text.as_bytes();
    let needle = query.as_bytes();
    let last_start = hay.len() - needle.len();
    let matches_at = |start: usize| -> bool {
        (0..needle.len()).all(|i| byte_eq(hay[start + i], needle[i], sensitive))
    };
    if backwards {
        if from > 0 {
            let upper = (from - 1).min(last_start);
            for start in (0..=upper).rev() {
                if matches_at(start) {
                    return Some(start..start + needle.len());
                }
            }
        }
        let wrap_from = from.min(last_start + 1);
        for start in (wrap_from..=last_start).rev() {
            if matches_at(start) {
                return Some(start..start + needle.len());
            }
        }
        None
    } else {
        let start0 = from.min(last_start + 1);
        for start in start0..=last_start {
            if matches_at(start) {
                return Some(start..start + needle.len());
            }
        }
        for start in 0..start0.min(last_start + 1) {
            if matches_at(start) {
                return Some(start..start + needle.len());
            }
        }
        None
    }
}

pub(crate) fn replace_all_matches(
    text: &str,
    query: &str,
    replacement: &str,
    sensitive: bool,
) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    let mut count = 0usize;
    while pos < text.len() {
        match find_match(text, query, pos, sensitive, false) {
            Some(range) if range.start >= pos => {
                out.push_str(&text[pos..range.start]);
                out.push_str(replacement);
                pos = range.end;
                count += 1;
                if range.end == range.start {
                    break;
                }
            }
            _ => break,
        }
    }
    out.push_str(&text[pos..]);
    (out, count)
}

impl Render for EditorWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.close_intercept_registered {
            self.close_intercept_registered = true;
            let watched = cx.weak_entity();
            window.on_window_should_close(cx, move |_window, cx| {
                let mut allow = true;
                let _ = watched.update(cx, |view, cx| {
                    allow = view.should_close(cx);
                });
                allow
            });
        }
        let theme = cx.theme().clone();

        if let Some(line) = self.pending_goto.take() {
            let text = self.input.read(cx).value().to_string();
            let line_count = text.matches('\n').count() + 1;
            let clamped = line.clamp(1, line_count.max(1));
            self.goto_open = false;
            let input = self.input.clone();
            input.update(cx, |state, cx| {
                state.set_cursor_position(
                    gpui_kit::base::input::Position {
                        line: (clamped - 1) as u32,
                        character: 0,
                    },
                    window,
                    cx,
                );
            });
        }
        if self.pending_focus_editor {
            self.pending_focus_editor = false;
            let handle = self.input.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
        // 远端内容到达后在此注入编辑器（此时持有 Window）。
        if let Some(content) = self.pending_content.take() {
            let input = self.input.clone();
            input.update(cx, |state, cx| state.set_value(content, window, cx));
            let handle = input.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }

        let current = self.input.read(cx).value().to_string();
        let dirty =
            !self.readonly && !self.loading && !self.load_failed && current != self.original;
        let cursor = self.input.read(cx).cursor_position();
        let line_count = current.matches('\n').count() + usize::from(!current.is_empty());
        let error = self.error.clone();
        let find_status = self.find.status.clone();
        let loading = self.loading;
        let saving = self.saving;
        let load_failed = self.load_failed;
        let readonly = self.readonly;
        let binary = self.binary;
        let notice = self.notice.clone();
        let confirm_close = self.confirm_close;
        let find_open = self.find.open;
        let goto_open = self.goto_open;
        let sensitive = self.find.sensitive;
        let wrap = self.wrap;
        let zoom = self.zoom;
        let name = self.name.clone();
        let path_label = self.path_label.clone();
        let language = language_label(self.language);
        let source_label = if self.is_local() {
            "本地文件"
        } else {
            "远程文件"
        };
        let query_input = self.find.query.clone();
        let replacement_input = self.find.replacement.clone();
        let goto_input = self.goto_input.clone();
        let editor_input = self.input.clone();

        let editor_element = match zoom {
            0 => Editor::new(&editor_input)
                .xsmall()
                .readonly(readonly)
                .h_full(),
            1 => Editor::new(&editor_input)
                .small()
                .readonly(readonly)
                .h_full(),
            3 => Editor::new(&editor_input)
                .large()
                .readonly(readonly)
                .h_full(),
            _ => Editor::new(&editor_input).readonly(readonly).h_full(),
        };

        let header = div()
            .h_flex()
            .items_center()
            .gap_2()
            .px(px(12.))
            .h(px(48.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(30.))
                    .rounded(px(8.))
                    .bg(theme.accent)
                    .child(icon(IconName::FileText, 16., theme.accent_foreground)),
            )
            .child(
                div()
                    .v_flex()
                    .gap(px(1.))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(name.clone()),
                            )
                            .when(dirty, |s| {
                                s.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.))
                                        .text_color(theme.warning)
                                        .child("● 未保存"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(path_label.clone()),
                    ),
            )
            .child(
                Button::new("editor-save")
                    .xsmall()
                    .primary()
                    .icon(IconName::Check)
                    .label(if readonly {
                        "只读预览"
                    } else if saving {
                        "保存中…"
                    } else {
                        "保存 (Ctrl+S)"
                    })
                    .disabled(loading || saving || load_failed || readonly)
                    .on_click(cx.listener(|this, _, _, cx| this.save(false, cx))),
            )
            .child(
                Button::new("editor-find-toggle")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Search)
                    .label("查找替换")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.toggle_find(true, window, cx)),
                    ),
            )
            .child(
                Button::new("editor-goto-toggle")
                    .xsmall()
                    .ghost()
                    .label("跳转行 (Ctrl+G)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.goto_open = !this.goto_open;
                        if this.goto_open {
                            let handle = this.goto_input.read(cx).focus_handle(cx);
                            window.focus(&handle, cx);
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("editor-close")
                    .xsmall()
                    .outline()
                    .label("关闭")
                    .on_click(cx.listener(|this, _, _, cx| this.request_close(cx))),
            );

        let mut panels = div().v_flex().flex_shrink_0();
        if find_open {
            panels = panels.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(12.))
                    .py(px(8.))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.5))
                    .child(div().w(px(300.)).child(Input::new(&query_input).small()))
                    .child(
                        Button::new("editor-find-prev")
                            .xsmall()
                            .outline()
                            .label("上一个")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.find_step(true, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("editor-find-next")
                            .xsmall()
                            .outline()
                            .label("下一个")
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.find_step(false, window, cx)
                                }),
                            ),
                    )
                    .child(
                        div()
                            .w(px(300.))
                            .child(Input::new(&replacement_input).small()),
                    )
                    .child(
                        Button::new("editor-replace-next")
                            .xsmall()
                            .outline()
                            .label("替换")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.replace_next(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("editor-replace-all")
                            .xsmall()
                            .outline()
                            .label("全部替换")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.replace_all(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("editor-find-sensitive")
                            .xsmall()
                            .ghost()
                            .label(if sensitive {
                                "区分大小写：开"
                            } else {
                                "区分大小写：关"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.find.sensitive = !this.find.sensitive;
                                cx.notify();
                            })),
                    ),
            );
            if let Some(status) = &find_status {
                panels = panels.child(
                    div()
                        .px(px(12.))
                        .py(px(4.))
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .text_color(theme.muted_foreground)
                        .child(status.clone()),
                );
            }
        }
        if goto_open {
            panels = panels.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(12.))
                    .py(px(8.))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.5))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child("跳转到行："),
                    )
                    .child(div().w(px(140.)).child(Input::new(&goto_input).small()))
                    .child(
                        Button::new("editor-goto")
                            .xsmall()
                            .primary()
                            .label("跳转")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.goto_line(window, cx)),
                            ),
                    ),
            );
        }

        let body = div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .bg(theme.popover)
            .when_some(error.clone(), |s, err| {
                s.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .mx(px(12.))
                        .mt(px(10.))
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .bg(theme.danger.opacity(0.1))
                        .text_color(theme.danger)
                        .text_size(px(12.))
                        .child(icon(IconName::CircleAlert, 14., theme.danger))
                        .child(err),
                )
            })
            .when_some(notice.clone(), |s, text| {
                s.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .mx(px(12.))
                        .mt(px(10.))
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .bg(theme.warning.opacity(0.14))
                        .text_color(theme.foreground)
                        .text_size(px(12.))
                        .child(icon(IconName::TriangleAlert, 14., theme.warning))
                        .child(text),
                )
            })
            .when(confirm_close, |s| {
                s.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .mx(px(12.))
                        .mt(px(10.))
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .bg(theme.warning.opacity(0.14))
                        .text_color(theme.foreground)
                        .text_size(px(12.))
                        .child(icon(IconName::TriangleAlert, 14., theme.warning))
                        .child(div().flex_1().child("文件有未保存的修改，确定要关闭吗？"))
                        .child(
                            Button::new("editor-close-save")
                                .xsmall()
                                .primary()
                                .label("保存并关闭")
                                .on_click(cx.listener(|this, _, _, cx| this.save(true, cx))),
                        )
                        .child(
                            Button::new("editor-close-discard")
                                .xsmall()
                                .outline()
                                .label("不保存并关闭")
                                .on_click(cx.listener(|_this, _, _, cx| {
                                    cx.emit(EditorWindowEvent::Closed);
                                })),
                        )
                        .child(
                            Button::new("editor-close-cancel")
                                .xsmall()
                                .ghost()
                                .label("继续编辑")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_close = false;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .m(px(12.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .overflow_hidden()
                    .child(editor_element),
            )
            .when(loading, |s| {
                s.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .mx(px(12.))
                        .mb(px(10.))
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(icon(IconName::LoaderCircle, 14., theme.primary))
                        .child("正在读取远端文件…"),
                )
            });

        let status_text = if readonly {
            if binary {
                "二进制 · 只读".to_string()
            } else {
                "只读预览".to_string()
            }
        } else if dirty {
            "● 未保存".to_string()
        } else {
            "已保存".to_string()
        };
        let footer = div()
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(26.))
            .px(px(12.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_size(px(11.))
            .text_color(theme.muted_foreground)
            .child(status_text)
            .child("·")
            .child(format!(
                "Ln {}, Col {}",
                cursor.line + 1,
                cursor.character + 1
            ))
            .child("·")
            .child(format!("{line_count} 行"))
            .child("·")
            .child(format_size(current.len() as u64))
            .child("·")
            .child(if binary {
                "二进制（十六进制）"
            } else {
                language
            })
            .child("·")
            .child(if binary { "二进制" } else { "UTF-8" })
            .child("·")
            .child(source_label)
            .child(div().flex_1())
            .child(
                Button::new("editor-wrap-toggle")
                    .xsmall()
                    .ghost()
                    .label(if wrap {
                        "自动换行：开"
                    } else {
                        "自动换行：关"
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.wrap = !this.wrap;
                        this.rebuild_input(window, cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("editor-zoom-out")
                    .xsmall()
                    .ghost()
                    .label("A−")
                    .disabled(zoom == 0)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.zoom = this.zoom.saturating_sub(1);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("editor-zoom-in")
                    .xsmall()
                    .ghost()
                    .label("A+")
                    .disabled(zoom >= 3)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.zoom = (this.zoom + 1).min(3);
                        cx.notify();
                    })),
            );

        div()
            .id("editor-window-root")
            .v_flex()
            .size_full()
            .min_h_0()
            .bg(theme.background)
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(|this, ev, window, cx| this.on_key_down(ev, window, cx)))
            .child(header)
            .child(panels)
            .child(body)
            .child(footer)
    }
}

/// 在 PATH 目录中查找可执行程序（Windows 额外尝试 PATHEXT 扩展名）。
pub(crate) fn find_in_path_dirs(
    program: &str,
    dirs: &[PathBuf],
    extensions: &[&str],
) -> Option<PathBuf> {
    for dir in dirs {
        for ext in extensions {
            let candidate = if ext.is_empty() {
                dir.join(program)
            } else {
                dir.join(format!("{program}.{ext}"))
            };
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub(crate) fn find_in_path(program: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
    #[cfg(windows)]
    {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| "COM;EXE;BAT;CMD".into());
        let mut exts: Vec<String> = vec![String::new()];
        for part in pathext.split(';') {
            let ext = part.trim().trim_start_matches('.').to_lowercase();
            if !ext.is_empty() {
                exts.push(ext);
            }
        }
        let refs: Vec<&str> = exts.iter().map(|s| s.as_str()).collect();
        find_in_path_dirs(program, &dirs, &refs)
    }
    #[cfg(not(windows))]
    {
        find_in_path_dirs(program, &dirs, &[""])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExternalOpener {
    System,
    VsCode,
}

/// 用外部编辑器打开本地文件：系统默认编辑器或 VS Code（按 PATH 查找）。
pub(crate) fn open_file_with(path: &Path, opener: ExternalOpener) -> Result<(), String> {
    match opener {
        ExternalOpener::System => {
            #[cfg(windows)]
            {
                std::process::Command::new("rundll32")
                    .arg("url.dll,FileProtocolHandler")
                    .arg(path)
                    .spawn()
                    .map_err(|e| format!("打开系统编辑器失败：{e}"))?;
            }
            #[cfg(target_os = "macos")]
            {
                std::process::Command::new("open")
                    .arg(path)
                    .spawn()
                    .map_err(|e| format!("打开系统编辑器失败：{e}"))?;
            }
            #[cfg(all(not(windows), not(target_os = "macos")))]
            {
                std::process::Command::new("xdg-open")
                    .arg(path)
                    .spawn()
                    .map_err(|e| format!("打开系统编辑器失败：{e}"))?;
            }
            Ok(())
        }
        ExternalOpener::VsCode => {
            let code = find_in_path("code")
                .ok_or_else(|| "未在 PATH 中找到 VS Code（code 命令）。".to_string())?;
            let needs_cmd = code
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
            let result = if needs_cmd {
                #[cfg(windows)]
                {
                    std::process::Command::new("cmd")
                        .args(["/C"])
                        .arg(&code)
                        .arg(path)
                        .spawn()
                }
                #[cfg(not(windows))]
                {
                    std::process::Command::new(&code).arg(path).spawn()
                }
            } else {
                std::process::Command::new(&code).arg(path).spawn()
            };
            result.map_err(|e| format!("打开 VS Code 失败：{e}"))?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ExternalOpener, classify_editor_bytes, find_in_path_dirs, find_match, hex_dump,
        replace_all_matches,
    };

    #[test]
    fn find_match_forward_backward_and_wrap() {
        let text = "foo bar Foo baz foo";
        // 前向：从 0 找到首个 foo；从首个之后找到大小写敏感的下一个 foo（末尾）。
        let first = find_match(text, "foo", 0, true, false).unwrap();
        assert_eq!(&text[first.clone()], "foo");
        let second = find_match(text, "foo", first.end, true, false).unwrap();
        assert_eq!(second.start, 16);
        // 大小写不敏感：命中中间的 Foo。
        let ci = find_match(text, "foo", first.end, false, false).unwrap();
        assert_eq!(&text[ci.clone()], "Foo");
        // 环绕：末尾之后再找回到首个。
        let wrapped = find_match(text, "foo", second.end, true, false).unwrap();
        assert_eq!(wrapped.start, 0);
        // 反向：从末尾 foo 处往前找大小写敏感的上一个（首个）。
        let prev = find_match(text, "foo", second.start, true, true).unwrap();
        assert_eq!(prev.start, 0);
        // 反向环绕：从首个处往前回到末尾。
        let prev_wrap = find_match(text, "foo", first.start, true, true).unwrap();
        assert_eq!(prev_wrap.start, 16);
        // 未找到与空查询。
        assert!(find_match(text, "zzz", 0, true, false).is_none());
        assert!(find_match(text, "", 0, true, false).is_none());
    }

    #[test]
    fn replace_all_counts_and_case() {
        let (out, count) = replace_all_matches("a foo b Foo c foo", "foo", "bar", true);
        assert_eq!(out, "a bar b Foo c bar");
        assert_eq!(count, 2);
        let (out, count) = replace_all_matches("a foo b Foo c foo", "foo", "", false);
        assert_eq!(out, "a  b  c ");
        assert_eq!(count, 3);
        let (out, count) = replace_all_matches("nothing here", "x", "y", true);
        assert_eq!(out, "nothing here");
        assert_eq!(count, 0);
    }

    #[test]
    fn classify_any_file_kind() {
        // 无扩展名/任意扩展名的 UTF-8 文本都可编辑。
        let text = classify_editor_bytes(b"all:\n\techo hi\n", false);
        assert!(text.editable && !text.binary && text.notice.is_none());
        assert_eq!(text.content, "all:\n\techo hi\n");
        // 空文件可编辑。
        assert!(classify_editor_bytes(&[], false).editable);
        // 含 NUL 的二进制：十六进制只读预览。
        let bin = classify_editor_bytes(&[0u8, 1, 2, b'A'], false);
        assert!(!bin.editable && bin.binary);
        assert!(bin.content.contains("00 01 02 41"));
        assert!(bin.content.contains("|....A|") || bin.content.contains("A|"));
        assert!(bin.notice.is_some());
        // 非 UTF-8：同样走二进制预览。
        let non_utf8 = classify_editor_bytes(&[0xFF, 0xFE], false);
        assert!(non_utf8.binary && non_utf8.content.contains("ff fe"));
        // 超大文本被截断：只读预览且提示。
        let big = classify_editor_bytes(b"hello world this is a long text", true);
        assert!(!big.editable && !big.binary);
        assert!(big.notice.unwrap().contains("过大"));
        // 截断点落在多字节字符中间：丢弃半个字符而非报错。
        let cut = classify_editor_bytes(&"héllo".as_bytes()[..2], true);
        assert_eq!(cut.content, "h");
        // 十六进制转储格式：第二行偏移 00000010。
        let dump = hex_dump(&[0u8; 17]);
        assert!(dump.starts_with("00000000"));
        assert!(dump.contains("00000010"));
    }

    #[test]
    fn find_in_path_dirs_prefers_first_dir_and_extensions() {
        let dir = std::env::temp_dir().join(crate::runtime::next_id("lilac-path-test"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("code.cmd"), "").unwrap();
        std::fs::write(dir.join("code.exe"), "").unwrap();
        let found = find_in_path_dirs("code", std::slice::from_ref(&dir), &["", "exe", "cmd"])
            .expect("code.exe should be found");
        assert!(found.to_string_lossy().ends_with("code.exe"));
        assert!(find_in_path_dirs("code", std::slice::from_ref(&dir), &["sh"]).is_none());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = ExternalOpener::System;
    }
}
