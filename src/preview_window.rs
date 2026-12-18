//! 图片 / Markdown 只读预览独立窗口：双击图片或 `.md` 文件时打开（与内置
//! 编辑器窗口同构）。图片优先按比例适配，支持缩放；Markdown 做轻量渲染
//! （标题/段落/强调/代码块/列表/引用/表格/分割线）。其余文件仍走编辑器。

use crate::models::format_size;
use crate::sftp_backend::{EditorFileContent, MAX_PREVIEW_FILE_BYTES};
use crate::widgets::{icon, pill};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable, StyledExt as _, Theme};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::Arc;

/// 预览窗口事件（由 `SftpView` 订阅后关闭窗口）。
#[derive(Clone, Debug)]
pub enum PreviewWindowEvent {
    /// 请求关闭窗口。
    Closed,
}

/// 可预览的文件类型（按扩展名判定，与内容无关）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Markdown,
}

/// 按文件名后缀判定是否可预览；不可预览返回 `None`（调用方回退编辑器）。
pub fn preview_kind_for(name: &str) -> Option<PreviewKind> {
    let lower = name.to_lowercase();
    const IMAGE_EXTS: [&str; 6] = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"];
    if IMAGE_EXTS.iter().any(|ext| lower.ends_with(ext)) {
        return Some(PreviewKind::Image);
    }
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        return Some(PreviewKind::Markdown);
    }
    None
}

/// 图片固有信息（由文件头解析，供状态栏与缩放计算）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    pub format: &'static str,
    pub width: u32,
    pub height: u32,
}

fn be16(bytes: &[u8], at: usize) -> u32 {
    u16::from_be_bytes([
        bytes.get(at).copied().unwrap_or(0),
        bytes.get(at + 1).copied().unwrap_or(0),
    ]) as u32
}

fn le16(bytes: &[u8], at: usize) -> u32 {
    u16::from_le_bytes([
        bytes.get(at).copied().unwrap_or(0),
        bytes.get(at + 1).copied().unwrap_or(0),
    ]) as u32
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    let mut buf = [0u8; 4];
    for (i, slot) in buf.iter_mut().enumerate() {
        *slot = bytes.get(at + i).copied().unwrap_or(0);
    }
    u32::from_be_bytes(buf)
}

fn le24(bytes: &[u8], at: usize) -> u32 {
    let b0 = bytes.get(at).copied().unwrap_or(0) as u32;
    let b1 = bytes.get(at + 1).copied().unwrap_or(0) as u32;
    let b2 = bytes.get(at + 2).copied().unwrap_or(0) as u32;
    b0 | (b1 << 8) | (b2 << 16)
}

/// 内部格式标记（魔数识别结果），再映射到 GPUI 的 `ImageFormat`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DetectedFormat {
    Png,
    Jpeg,
    Gif,
    WebP,
    Bmp,
}

impl DetectedFormat {
    fn gpui_format(self) -> gpui_kit::ImageFormat {
        match self {
            DetectedFormat::Png => gpui_kit::ImageFormat::Png,
            DetectedFormat::Jpeg => gpui_kit::ImageFormat::Jpeg,
            DetectedFormat::Gif => gpui_kit::ImageFormat::Gif,
            DetectedFormat::WebP => gpui_kit::ImageFormat::Webp,
            DetectedFormat::Bmp => gpui_kit::ImageFormat::Bmp,
        }
    }
}

/// 由魔数识别图片格式并取固有尺寸；无法识别返回 `None`。
pub(crate) fn detect_image(bytes: &[u8]) -> Option<(DetectedFormat, ImageInfo)> {
    // PNG：签名 8 字节后 IHDR 的宽高各 4 字节大端。
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) && bytes.len() >= 24 {
        return Some((
            DetectedFormat::Png,
            ImageInfo {
                format: "PNG",
                width: be32(bytes, 16),
                height: be32(bytes, 20),
            },
        ));
    }
    // GIF：逻辑屏幕宽高小端。
    if bytes.starts_with(b"GIF8") && bytes.len() >= 10 {
        return Some((
            DetectedFormat::Gif,
            ImageInfo {
                format: "GIF",
                width: le16(bytes, 6),
                height: le16(bytes, 8),
            },
        ));
    }
    // BMP：DIB 头宽高（有符号小端，高度可负表示自底向上）。
    if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]) as u32;
        let height =
            (i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]])).unsigned_abs();
        return Some((
            DetectedFormat::Bmp,
            ImageInfo {
                format: "BMP",
                width,
                height,
            },
        ));
    }
    // WebP：VP8X 画布 / 有损 VP8 帧 / 无损 VP8L 打包尺寸。
    if bytes.len() >= 21 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        match &bytes[12..16] {
            b"VP8X" if bytes.len() >= 30 => {
                return Some((
                    DetectedFormat::WebP,
                    ImageInfo {
                        format: "WebP",
                        width: le24(bytes, 24) + 1,
                        height: le24(bytes, 27) + 1,
                    },
                ));
            }
            b"VP8 " if bytes.len() >= 30 => {
                return Some((
                    DetectedFormat::WebP,
                    ImageInfo {
                        format: "WebP",
                        width: le16(bytes, 26) & 0x3fff,
                        height: le16(bytes, 28) & 0x3fff,
                    },
                ));
            }
            b"VP8L" if bytes.len() >= 25 => {
                let packed = le24(bytes, 21) | ((bytes[24] as u32) << 24);
                return Some((
                    DetectedFormat::WebP,
                    ImageInfo {
                        format: "WebP",
                        width: (packed & 0x3fff) + 1,
                        height: ((packed >> 14) & 0x3fff) + 1,
                    },
                ));
            }
            _ => {}
        }
    }
    // JPEG：扫描段找 SOF（C0/C1/C2…，排除 DHT(C4)/JPG(C8)/DAC(CC)）。
    if bytes.starts_with(&[0xff, 0xd8]) {
        let mut pos = 2usize;
        while pos + 1 < bytes.len() {
            if bytes[pos] != 0xff {
                pos += 1;
                continue;
            }
            let marker = bytes[pos + 1];
            if marker == 0xff || marker == 0x00 {
                pos += 1;
                continue;
            }
            // 无长度段：SOI/EOI/TEM/RSTn。
            if marker == 0xd8 || marker == 0xd9 || marker == 0x01 || (0xd0..=0xd7).contains(&marker)
            {
                pos += 2;
                continue;
            }
            if pos + 3 >= bytes.len() {
                break;
            }
            let seg_len = be16(bytes, pos + 2) as usize;
            let is_sof = matches!(
                marker,
                0xc0 | 0xc1
                    | 0xc2
                    | 0xc3
                    | 0xc5
                    | 0xc6
                    | 0xc7
                    | 0xc9
                    | 0xca
                    | 0xcb
                    | 0xcd
                    | 0xce
                    | 0xcf
            );
            if is_sof && pos + 9 <= bytes.len() {
                return Some((
                    DetectedFormat::Jpeg,
                    ImageInfo {
                        format: "JPEG",
                        width: be16(bytes, pos + 7),
                        height: be16(bytes, pos + 5),
                    },
                ));
            }
            if marker == 0xda || seg_len < 2 {
                break;
            }
            pos += 2 + seg_len;
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Markdown 轻量解析（块级 + 行内强调）
// ---------------------------------------------------------------------------

/// Markdown 块（够日常 README/笔记预览用，非完整 CommonMark）。
#[derive(Clone, Debug, PartialEq)]
pub enum MdBlock {
    Heading { level: u8, text: String },
    Paragraph(String),
    CodeBlock { lang: String, code: String },
    Quote(String),
    ListItem { ordered: Option<u64>, text: String },
    Table { rows: Vec<Vec<String>> },
    HorizontalRule,
}

/// 行内片段（加粗/斜体/行内代码/链接）。
#[derive(Clone, Debug, PartialEq)]
pub struct MdSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link: bool,
}

fn is_table_separator(line: &str) -> bool {
    let cells: Vec<&str> = line.trim().trim_matches('|').split('|').collect();
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            !t.is_empty()
                && t.trim_matches(':').chars().all(|ch| ch == '-')
                && t.trim_matches(':').len() >= 2
        })
}

fn split_table_row(line: &str) -> Vec<String> {
    let t = line.trim().trim_start_matches('|').trim_end_matches('|');
    t.split('|').map(|c| c.trim().to_string()).collect()
}

fn heading_level(line: &str) -> Option<(u8, &str)> {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.is_empty() || rest.starts_with(' ') {
            return Some((hashes as u8, rest.trim()));
        }
    }
    None
}

fn is_horizontal_rule(line: &str) -> bool {
    let t: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    t.len() >= 3
        && (t.chars().all(|c| c == '-')
            || t.chars().all(|c| c == '*')
            || t.chars().all(|c| c == '_'))
}

fn list_item(line: &str) -> Option<(Option<u64>, &str)> {
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(marker) {
            return Some((None, rest));
        }
    }
    let digits: usize = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 {
        let head = &line[..digits];
        let rest = &line[digits..];
        if let Some(after) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            if let Ok(n) = head.parse::<u64>() {
                return Some((Some(n), after));
            }
        }
    }
    None
}

/// 把 Markdown 文本解析为块序列。
pub fn parse_markdown(text: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut paragraph = String::new();
    let mut quote = String::new();
    let mut i = 0usize;

    macro_rules! flush_para {
        () => {
            if !paragraph.trim().is_empty() {
                blocks.push(MdBlock::Paragraph(std::mem::take(&mut paragraph)));
            }
        };
    }
    macro_rules! flush_quote {
        () => {
            if !quote.trim().is_empty() {
                blocks.push(MdBlock::Quote(std::mem::take(&mut quote)));
            }
        };
    }

    while i < lines.len() {
        let raw = lines[i].trim_end_matches('\r');
        let line = raw.trim();
        i += 1;
        if line.is_empty() {
            flush_para!();
            flush_quote!();
            continue;
        }
        // 代码围栏。
        if let Some(lang) = line.strip_prefix("```") {
            flush_para!();
            flush_quote!();
            let mut code = String::new();
            while i < lines.len() {
                let inner = lines[i].trim_end_matches('\r');
                i += 1;
                if inner.trim_start().starts_with("```") {
                    break;
                }
                if !code.is_empty() {
                    code.push('\n');
                }
                code.push_str(inner);
            }
            blocks.push(MdBlock::CodeBlock {
                lang: lang.trim().to_string(),
                code,
            });
            continue;
        }
        if let Some((level, text)) = heading_level(line) {
            flush_para!();
            flush_quote!();
            blocks.push(MdBlock::Heading {
                level,
                text: text.to_string(),
            });
            continue;
        }
        if is_horizontal_rule(line) {
            flush_para!();
            flush_quote!();
            blocks.push(MdBlock::HorizontalRule);
            continue;
        }
        // 表格：含管道的连续行（含表头与分隔行）。
        if line.starts_with('|') && line.matches('|').count() >= 2 {
            flush_para!();
            flush_quote!();
            let mut rows = Vec::new();
            rows.push(split_table_row(line));
            while i < lines.len() {
                let next = lines[i].trim_end_matches('\r').trim();
                if next.is_empty() || !next.starts_with('|') {
                    break;
                }
                i += 1;
                if is_table_separator(next) {
                    continue;
                }
                rows.push(split_table_row(next));
            }
            blocks.push(MdBlock::Table { rows });
            continue;
        }
        if let Some(rest) = line.strip_prefix("> ") {
            flush_para!();
            if !quote.is_empty() {
                quote.push(' ');
            }
            quote.push_str(rest.trim());
            continue;
        }
        if line == ">" {
            flush_para!();
            continue;
        }
        flush_quote!();
        if let Some((ordered, text)) = list_item(line) {
            flush_para!();
            blocks.push(MdBlock::ListItem {
                ordered,
                text: text.to_string(),
            });
            continue;
        }
        if !paragraph.is_empty() {
            paragraph.push(' ');
        }
        paragraph.push_str(line);
    }
    flush_para!();
    flush_quote!();
    blocks
}

/// 解析行内强调（`**粗**`、`*斜*`/`_斜_`、`` `码` ``、`[链接](url)`、`![图](url)`）。
/// 不支持嵌套；未闭合的标记按字面输出。
pub fn parse_inline(text: &str) -> Vec<MdSpan> {
    let chars: Vec<char> = text.chars().collect();
    let mut spans: Vec<MdSpan> = Vec::new();
    let mut buf = String::new();
    let mut i = 0usize;

    macro_rules! flush_buf {
        () => {
            if !buf.is_empty() {
                spans.push(MdSpan {
                    text: std::mem::take(&mut buf),
                    bold: false,
                    italic: false,
                    code: false,
                    link: false,
                });
            }
        };
    }

    while i < chars.len() {
        let c = chars[i];
        // 图片 ![alt](src)
        if c == '!' && i + 1 < chars.len() && chars[i + 1] == '[' {
            if let Some((alt, consumed)) = parse_link_tail(&chars, i + 1) {
                flush_buf!();
                spans.push(MdSpan {
                    text: format!("[图片: {alt}]"),
                    bold: false,
                    italic: true,
                    code: false,
                    link: false,
                });
                i += consumed;
                continue;
            }
        }
        // 链接 [text](url)
        if c == '[' {
            if let Some((label, consumed)) = parse_link_tail(&chars, i) {
                flush_buf!();
                spans.push(MdSpan {
                    text: label,
                    bold: false,
                    italic: false,
                    code: false,
                    link: true,
                });
                i += consumed;
                continue;
            }
        }
        // 行内代码
        if c == '`' {
            if let Some(end) = find_char(&chars, i + 1, '`') {
                flush_buf!();
                spans.push(MdSpan {
                    text: chars[i + 1..end].iter().collect(),
                    bold: false,
                    italic: false,
                    code: true,
                    link: false,
                });
                i = end + 1;
                continue;
            }
        }
        // 加粗
        if c == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            if let Some(end) = find_pair(&chars, i + 2, '*', '*') {
                flush_buf!();
                spans.push(MdSpan {
                    text: chars[i + 2..end].iter().collect(),
                    bold: true,
                    italic: false,
                    code: false,
                    link: false,
                });
                i = end + 2;
                continue;
            }
        }
        // 斜体（* 或 _）
        if (c == '*' || c == '_')
            && let Some(end) = find_char(&chars, i + 1, c)
            && end > i + 1
        {
            flush_buf!();
            spans.push(MdSpan {
                text: chars[i + 1..end].iter().collect(),
                bold: false,
                italic: true,
                code: false,
                link: false,
            });
            i = end + 1;
            continue;
        }
        buf.push(c);
        i += 1;
    }
    flush_buf!();
    spans
}

fn find_char(chars: &[char], from: usize, target: char) -> Option<usize> {
    (from..chars.len()).find(|&j| chars[j] == target)
}

fn find_pair(chars: &[char], from: usize, a: char, b: char) -> Option<usize> {
    (from + 1..chars.len())
        .find(|&j| chars[j - 1] == a && chars[j] == b)
        .map(|j| j - 1)
}

/// 从 `[label](url)` 的 `[` 处解析，返回标签与消费字符数。
fn parse_link_tail(chars: &[char], open: usize) -> Option<(String, usize)> {
    let close = find_char(chars, open + 1, ']')?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = find_char(chars, close + 2, ')')?;
    let label: String = chars[open + 1..close].iter().collect();
    Some((label, end + 1 - open))
}

/// 去强调标记后的纯文本（标题等单样式场景用）。
fn strip_inline(text: &str) -> String {
    parse_inline(text).into_iter().map(|s| s.text).collect()
}

// ---------------------------------------------------------------------------
// 预览窗口视图
// ---------------------------------------------------------------------------

enum PreviewState {
    Loading,
    Image {
        image: Arc<Image>,
        info: ImageInfo,
        byte_len: usize,
    },
    Markdown {
        text: String,
        byte_len: usize,
        truncated: bool,
    },
    Failed(String),
}

pub struct PreviewWindowView {
    name: String,
    source_label: String,
    kind: PreviewKind,
    state: PreviewState,
    /// 缩放比例（None = 适中fit）。
    zoom: Option<f32>,
    /// 上一帧算出的适中比例（缩放按钮步进基准）。
    fit_scale: f32,
    close_registered: bool,
    scroll: ScrollHandle,
}

impl PreviewWindowView {
    fn blank(name: String, source_label: String, kind: PreviewKind, state: PreviewState) -> Self {
        Self {
            name,
            source_label,
            kind,
            state,
            zoom: None,
            fit_scale: 1.0,
            close_registered: false,
            scroll: ScrollHandle::new(),
        }
    }

    /// 本地文件：字节已在 UI 侧读好（上限前缀），同步分类。
    pub fn new_local(
        name: String,
        source_label: String,
        kind: PreviewKind,
        content: EditorFileContent,
    ) -> Self {
        let mut view = Self::blank(name, source_label, kind, PreviewState::Loading);
        view.classify(content);
        view
    }

    /// 远端文件：先建窗显示加载中，字节由 SftpView 转发 `on_remote_loaded`。
    pub fn new_remote_loading(name: String, source_label: String, kind: PreviewKind) -> Self {
        Self::blank(name, source_label, kind, PreviewState::Loading)
    }

    fn classify(&mut self, content: EditorFileContent) {
        let byte_len = content.bytes.len();
        self.state = match self.kind {
            PreviewKind::Image => {
                if content.truncated {
                    PreviewState::Failed(format!(
                        "图片过大（超过 {}），仅取到文件开头无法解码。请下载到本地后用系统查看器打开。",
                        format_size(MAX_PREVIEW_FILE_BYTES as u64)
                    ))
                } else {
                    match detect_image(&content.bytes) {
                        Some((format, info)) => PreviewState::Image {
                            image: Arc::new(Image::from_bytes(format.gpui_format(), content.bytes)),
                            info,
                            byte_len,
                        },
                        None => {
                            PreviewState::Failed("无法识别图片格式，或文件内容已损坏。".to_string())
                        }
                    }
                }
            }
            PreviewKind::Markdown => PreviewState::Markdown {
                text: String::from_utf8_lossy(&content.bytes).into_owned(),
                byte_len,
                truncated: content.truncated,
            },
        };
    }

    /// 远端读取完成（由 SftpView 转发）。
    pub fn on_remote_loaded(&mut self, content: EditorFileContent, cx: &mut Context<Self>) {
        self.classify(content);
        cx.notify();
    }

    /// 远端读取失败（由 SftpView 转发）。
    pub fn on_remote_load_error(&mut self, err: String, cx: &mut Context<Self>) {
        self.state = PreviewState::Failed(err);
        cx.notify();
    }

    pub fn should_close(&mut self, cx: &mut Context<Self>) -> bool {
        cx.emit(PreviewWindowEvent::Closed);
        true
    }

    fn effective_scale(&self, avail_w: f32, avail_h: f32) -> f32 {
        match self.zoom {
            Some(z) => z,
            None => self.fit_scale_for(avail_w, avail_h),
        }
    }

    fn fit_scale_for(&self, avail_w: f32, avail_h: f32) -> f32 {
        if let PreviewState::Image { info, .. } = &self.state
            && info.width > 0
            && info.height > 0
        {
            (avail_w / info.width as f32)
                .min(avail_h / info.height as f32)
                .min(1.0)
                .max(0.01)
        } else {
            1.0
        }
    }

    fn step_zoom(&mut self, factor: f32, avail_w: f32, avail_h: f32, cx: &mut Context<Self>) {
        let base = self.effective_scale(avail_w, avail_h);
        let next = (base * factor).clamp(0.05, 8.0);
        self.zoom = Some(next);
        cx.notify();
    }
}

impl EventEmitter<PreviewWindowEvent> for PreviewWindowView {}

impl Render for PreviewWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.close_registered {
            self.close_registered = true;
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
        let viewport = window.viewport_size();
        let avail_w = (f32::from(viewport.width) - 48.0).max(200.0);
        let avail_h = (f32::from(viewport.height) - 48.0 - 32.0 - 24.0).max(160.0);
        if matches!(self.state, PreviewState::Image { .. }) {
            self.fit_scale = self.fit_scale_for(avail_w, avail_h);
        }

        let (kind_label, kind_icon) = match self.kind {
            PreviewKind::Image => ("图片", IconName::Eye),
            PreviewKind::Markdown => ("Markdown", IconName::FileText),
        };

        let mut header = div()
            .h_flex()
            .items_center()
            .gap_2()
            .px(px(14.))
            .h(px(48.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border)
            .child(icon(kind_icon, 16., theme.primary))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(self.name.clone()),
            )
            .child(pill(kind_label, theme.accent, theme.accent_foreground))
            .child(div().flex_1());
        if matches!(self.kind, PreviewKind::Image) {
            let zoom_label = match self.zoom {
                None => "适中".to_string(),
                Some(z) => format!("{:.0}%", z * 100.0),
            };
            header = header
                .child(
                    Button::new("preview-zoom-fit")
                        .xsmall()
                        .ghost()
                        .label(zoom_label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.zoom = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("preview-zoom-in")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Plus)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.step_zoom(1.25, avail_w, avail_h, cx)
                        })),
                )
                .child(
                    Button::new("preview-zoom-out")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Minus)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.step_zoom(0.8, avail_w, avail_h, cx)
                        })),
                );
        }
        header = header.child(
            Button::new("preview-close")
                .xsmall()
                .ghost()
                .label("关闭")
                .on_click(cx.listener(|_this, _, _, cx| {
                    cx.emit(PreviewWindowEvent::Closed);
                })),
        );

        let body: AnyElement = match &self.state {
            PreviewState::Loading => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.))
                .text_color(theme.muted_foreground)
                .child("加载中…")
                .into_any_element(),
            PreviewState::Failed(message) => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px(px(32.))
                .v_flex()
                .gap_2()
                .child(icon(IconName::TriangleAlert, 28., theme.warning))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(theme.foreground)
                        .child("无法预览"),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(message.clone()),
                )
                .into_any_element(),
            PreviewState::Image { image, info, .. } => {
                let scale = self.effective_scale(avail_w, avail_h);
                let frame_w = (info.width as f32 * scale).max(1.0);
                let frame_h = (info.height as f32 * scale).max(1.0);
                div()
                    .id("preview-img-scroll")
                    .flex_1()
                    .min_h_0()
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .overflow_x_scroll()
                    .bg(theme.muted.opacity(0.35))
                    .child(
                        div()
                            .mx_auto()
                            .w(px(frame_w + 32.0))
                            .flex()
                            .justify_center()
                            .pt(px(16.))
                            .pb(px(16.))
                            .child(
                                img(ImageSource::Image(image.clone()))
                                    .w(px(frame_w))
                                    .h(px(frame_h)),
                            ),
                    )
                    .into_any_element()
            }
            PreviewState::Markdown { text, .. } => div()
                .id("preview-md-scroll")
                .flex_1()
                .min_h_0()
                .track_scroll(&self.scroll)
                .overflow_y_scroll()
                .child(
                    div()
                        .mx_auto()
                        .w(px(860.))
                        .max_w_full()
                        .px(px(24.))
                        .py(px(20.))
                        .v_flex()
                        .gap(px(10.))
                        .children(render_markdown_blocks(text, &theme)),
                )
                .into_any_element(),
        };

        let truncated_note = match &self.state {
            PreviewState::Markdown {
                truncated: true, ..
            } => Some(format!(
                "文件过大，仅显示开头 {}",
                format_size(MAX_PREVIEW_FILE_BYTES as u64)
            )),
            _ => None,
        };
        let mut root = div()
            .id("preview-window")
            .v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_family.clone())
            .child(header)
            .child(body);
        if let Some(note) = truncated_note {
            root = root.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(14.))
                    .h(px(28.))
                    .flex_shrink_0()
                    .bg(theme.warning.opacity(0.12))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(icon(IconName::TriangleAlert, 13., theme.warning))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.warning)
                            .child(note),
                    ),
            );
        }
        root.child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .px(px(14.))
                .h(px(32.))
                .flex_shrink_0()
                .border_t_1()
                .border_color(theme.border)
                .text_size(px(11.5))
                .text_color(theme.muted_foreground)
                .child(match &self.state {
                    PreviewState::Image { info, byte_len, .. } => format!(
                        "{} · {}×{} · {}",
                        info.format,
                        info.width,
                        info.height,
                        format_size(*byte_len as u64)
                    ),
                    PreviewState::Markdown { text, byte_len, .. } => format!(
                        "Markdown · {} 行 · {}",
                        text.lines().count(),
                        format_size(*byte_len as u64)
                    ),
                    PreviewState::Loading => "加载中…".to_string(),
                    PreviewState::Failed(_) => "预览失败".to_string(),
                })
                .child(div().flex_1())
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(self.source_label.clone()),
                ),
        )
    }
}

// ---------------------------------------------------------------------------
// Markdown 渲染
// ---------------------------------------------------------------------------

fn render_markdown_blocks(text: &str, theme: &Theme) -> Vec<AnyElement> {
    parse_markdown(text)
        .iter()
        .map(|block| render_md_block(block, theme))
        .collect()
}

fn render_md_block(block: &MdBlock, theme: &Theme) -> AnyElement {
    match block {
        MdBlock::Heading { level, text } => {
            let size = match level {
                1 => 24.0,
                2 => 20.0,
                3 => 17.0,
                4 => 15.0,
                _ => 13.5,
            };
            div()
                .text_size(px(size))
                .font_weight(FontWeight::BOLD)
                .text_color(theme.foreground)
                .pt(px(if *level <= 2 { 8.0 } else { 4.0 }))
                .child(strip_inline(text))
                .into_any_element()
        }
        MdBlock::Paragraph(text) => render_inline_paragraph(text, theme, theme.foreground, 13.5),
        MdBlock::Quote(text) => div()
            .h_flex()
            .gap_3()
            .child(
                div()
                    .w(px(3.))
                    .rounded(px(2.))
                    .bg(theme.primary)
                    .flex_shrink_0(),
            )
            .child(div().flex_1().min_w_0().child(render_inline_paragraph(
                text,
                theme,
                theme.muted_foreground,
                13.0,
            )))
            .into_any_element(),
        MdBlock::CodeBlock { code, .. } => div()
            .rounded(px(8.))
            .bg(theme.muted)
            .px(px(12.))
            .py(px(10.))
            .child(
                div()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(12.))
                    .text_color(theme.foreground)
                    .child(code.clone()),
            )
            .into_any_element(),
        MdBlock::ListItem { ordered, text } => div()
            .h_flex()
            .gap_2()
            .items_start()
            .child(
                div()
                    .w(px(20.))
                    .flex_shrink_0()
                    .text_size(px(13.))
                    .text_color(theme.primary)
                    .child(match ordered {
                        Some(n) => format!("{n}."),
                        None => "•".to_string(),
                    }),
            )
            .child(div().flex_1().min_w_0().child(render_inline_paragraph(
                text,
                theme,
                theme.foreground,
                13.5,
            )))
            .into_any_element(),
        MdBlock::Table { rows } => {
            let mut table = div()
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .overflow_hidden()
                .v_flex();
            for (row_idx, row) in rows.iter().enumerate() {
                let header_row = row_idx == 0 && rows.len() > 1;
                let mut cells = div()
                    .h_flex()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.6))
                    .when(header_row, |s| s.bg(theme.muted));
                for cell in row {
                    cells = cells.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(px(8.))
                            .py(px(5.))
                            .text_size(px(12.))
                            .when(header_row, |s| s.font_weight(FontWeight::SEMIBOLD))
                            .text_color(theme.foreground)
                            .overflow_hidden()
                            .child(strip_inline(cell)),
                    );
                }
                table = table.child(cells);
            }
            table.into_any_element()
        }
        MdBlock::HorizontalRule => div()
            .h(px(1.))
            .bg(theme.border)
            .my(px(6.))
            .into_any_element(),
    }
}

/// 行内渲染：按空白切成词元排进可换行 flex，逐元套强调样式。
fn render_inline_paragraph(text: &str, theme: &Theme, base_color: Hsla, size: f32) -> AnyElement {
    let mut row = div()
        .h_flex()
        .flex_wrap()
        .items_center()
        .gap(px(1.))
        .text_size(px(size));
    for span in parse_inline(text) {
        for token in tokenize_span(&span.text) {
            let mut el = div()
                .whitespace_nowrap()
                .flex_shrink_0()
                .text_color(if span.link {
                    theme.primary
                } else if span.code {
                    theme.foreground
                } else {
                    base_color
                });
            if span.bold {
                el = el.font_weight(FontWeight::SEMIBOLD);
            }
            if span.code {
                el = el
                    .font_family(theme.mono_font_family.clone())
                    .bg(theme.muted)
                    .rounded(px(4.))
                    .px(px(4.));
            }
            if span.italic && !span.code {
                el = el.text_color(theme.muted_foreground);
            }
            row = row.child(el.child(token));
        }
    }
    row.into_any_element()
}

/// 按空格拆词并把超长词元切成小块，避免 flex 换行失效。
fn tokenize_span(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split(' ') {
        if word.is_empty() {
            continue;
        }
        if word.chars().count() <= 24 {
            out.push(word.to_string());
        } else {
            let mut chunk = String::new();
            for ch in word.chars() {
                chunk.push(ch);
                if chunk.chars().count() >= 12 {
                    out.push(std::mem::take(&mut chunk));
                }
            }
            if !chunk.is_empty() {
                out.push(chunk);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    // 不能用 `use super::*`：gpui_kit::* glob 会带入 gpui 的 test 宏遮蔽内置 #[test]。
    use super::{
        DetectedFormat, MdBlock, PreviewKind, detect_image, parse_inline, parse_markdown,
        preview_kind_for,
    };

    #[test]
    fn preview_kind_by_extension() {
        assert_eq!(preview_kind_for("a.PNG"), Some(PreviewKind::Image));
        assert_eq!(preview_kind_for("photo.jpeg"), Some(PreviewKind::Image));
        assert_eq!(preview_kind_for("anim.gif"), Some(PreviewKind::Image));
        assert_eq!(preview_kind_for("README.md"), Some(PreviewKind::Markdown));
        assert_eq!(
            preview_kind_for("notes.markdown"),
            Some(PreviewKind::Markdown)
        );
        assert_eq!(preview_kind_for("archive.tar.gz"), None);
        assert_eq!(preview_kind_for("Makefile"), None);
        assert_eq!(preview_kind_for(".hidden"), None);
    }

    #[test]
    fn detect_png_gif_bmp_headers() {
        // PNG: 签名 + IHDR 长度/类型 + 宽 640 × 高 480。
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        let (fmt, info) = detect_image(&png).unwrap();
        assert_eq!(fmt, DetectedFormat::Png);
        assert_eq!((info.width, info.height, info.format), (640, 480, "PNG"));

        // GIF89a 320×200。
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&320u16.to_le_bytes());
        gif.extend_from_slice(&200u16.to_le_bytes());
        let (_, info) = detect_image(&gif).unwrap();
        assert_eq!((info.width, info.height), (320, 200));

        // BMP 宽 100 × 高 -50（自底向上取绝对值）。
        let mut bmp = vec![0u8; 26];
        bmp[0] = b'B';
        bmp[1] = b'M';
        bmp[18..22].copy_from_slice(&100i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-50i32).to_le_bytes());
        let (_, info) = detect_image(&bmp).unwrap();
        assert_eq!((info.width, info.height), (100, 50));
    }

    #[test]
    fn detect_jpeg_sof_and_webp_vp8x() {
        // JPEG：APP0 段后接 SOF0（高 300 × 宽 448）。
        let mut jpg = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
        jpg.extend_from_slice(&[0u8; 14]);
        jpg.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08]);
        jpg.extend_from_slice(&300u16.to_be_bytes());
        jpg.extend_from_slice(&448u16.to_be_bytes());
        let (fmt, info) = detect_image(&jpg).unwrap();
        assert_eq!(fmt, DetectedFormat::Jpeg);
        assert_eq!((info.width, info.height), (448, 300));

        // WebP VP8X：画布 1024×768（存 -1）。
        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF\0\0\0\0WEBPVP8X");
        webp.extend_from_slice(&10u32.to_le_bytes());
        webp.extend_from_slice(&[0, 0, 0, 0]);
        webp.extend_from_slice(&(1023u32.to_le_bytes()[..3]));
        webp.extend_from_slice(&(767u32.to_le_bytes()[..3]));
        let (fmt, info) = detect_image(&webp).unwrap();
        assert_eq!(fmt, DetectedFormat::WebP);
        assert_eq!((info.width, info.height), (1024, 768));

        assert!(detect_image(b"not an image").is_none());
        assert!(detect_image(&[]).is_none());
    }

    #[test]
    fn markdown_blocks_and_inline() {
        let md = "# 标题\n\n普通 **加粗** 与 *斜体* 和 `代码`，见 [链接](https://example.com)。\n\n\
                  - 项目一\n- 项目二\n\n1. 第一步\n\n> 引用文字\n\n```rust\nfn main() {}\n```\n\n\
                  | 名 | 龄 |\n| --- | --- |\n| 小明 | 9 |\n\n---\n";
        let blocks = parse_markdown(md);
        assert!(matches!(blocks[0], MdBlock::Heading { level: 1, .. }));
        assert!(matches!(blocks[1], MdBlock::Paragraph(_)));
        let table = blocks
            .iter()
            .find(|b| matches!(b, MdBlock::Table { .. }))
            .unwrap();
        if let MdBlock::Table { rows } = table {
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1], vec!["小明".to_string(), "9".to_string()]);
        }
        assert!(blocks.iter().any(|b| matches!(
            b,
            MdBlock::CodeBlock { lang, code } if lang == "rust" && code.contains("fn main")
        )));
        assert!(blocks.iter().any(|b| matches!(
            b,
            MdBlock::ListItem {
                ordered: Some(1),
                ..
            }
        )));
        assert!(blocks.iter().any(|b| matches!(b, MdBlock::Quote(_))));
        assert!(blocks.iter().any(|b| matches!(b, MdBlock::HorizontalRule)));

        let spans = parse_inline("a **b** *c* `d` [e](https://x) ![f](i.png) **未闭合");
        let kinds: Vec<(&str, bool, bool, bool, bool)> = spans
            .iter()
            .map(|s| (s.text.as_str(), s.bold, s.italic, s.code, s.link))
            .collect();
        assert!(kinds.contains(&("b", true, false, false, false)));
        assert!(kinds.contains(&("c", false, true, false, false)));
        assert!(kinds.contains(&("d", false, false, true, false)));
        assert!(kinds.contains(&("e", false, false, false, true)));
        assert!(kinds.iter().any(|(t, _, _, _, _)| t.contains("图片: f")));
        assert!(kinds.iter().any(|(t, _, _, _, _)| t.contains("**未闭合")));
    }
}
