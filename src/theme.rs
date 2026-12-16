//! Lilac 主题：白紫 "Lavender Light"（默认）与 "Lavender Dark"。
//!
//! 通过 `gpui_kit::component::Theme::update` 把色板写入 gpui-component 的
//! 语义 token，所有自绘元素也统一从 `cx.theme()` 取色，保证组件与自绘部分一致。

use gpui_kit::component::{ActiveTheme, Theme, ThemeColor, ThemeMode};
use gpui_kit::*;
use serde::{Deserialize, Serialize};

/// 用户可选的外观模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeKind {
    #[default]
    LavenderLight,
    LavenderDark,
    System,
}

impl ThemeKind {
    pub const ALL: [ThemeKind; 3] = [
        ThemeKind::LavenderLight,
        ThemeKind::LavenderDark,
        ThemeKind::System,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ThemeKind::LavenderLight => "薰衣草浅色",
            ThemeKind::LavenderDark => "薰衣草深色",
            ThemeKind::System => "跟随系统",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            ThemeKind::LavenderLight => "Lavender Light · 默认白紫",
            ThemeKind::LavenderDark => "Lavender Dark · 深紫夜间",
            ThemeKind::System => "自动匹配系统外观",
        }
    }

    pub fn is_dark(self, cx: &App) -> bool {
        match self {
            ThemeKind::LavenderLight => false,
            ThemeKind::LavenderDark => true,
            ThemeKind::System => matches!(
                cx.window_appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        }
    }

    pub fn toggled(self) -> ThemeKind {
        match self {
            ThemeKind::LavenderLight => ThemeKind::LavenderDark,
            ThemeKind::LavenderDark | ThemeKind::System => ThemeKind::LavenderLight,
        }
    }
}

/// 把 `#RRGGBB` 转为 `Hsla`。
pub fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

fn with_alpha(color: Hsla, alpha: f32) -> Hsla {
    color.alpha(alpha)
}

/// Lavender Light 调色板（docs/research.md §5.6）。
pub fn lavender_light_colors() -> ThemeColor {
    let background = hex(0xFAF8FF);
    let surface = hex(0xFFFFFF);
    let muted = hex(0xF3EFFF);
    let foreground = hex(0x1E1A2E);
    let muted_foreground = hex(0x6B6580);
    let primary = hex(0x6D4AFF);
    let primary_hover = hex(0x5B38EB);
    let primary_active = hex(0x4C2CD6);
    let primary_foreground = hex(0xFFFFFF);
    let accent = hex(0xEDE7FF);
    let accent_foreground = hex(0x4B2FC8);
    let border = hex(0xE6DFF7);
    let input = hex(0xDDD4F2);
    let ring = hex(0x8B6CFF);
    let selection = hex(0xDCD1FF);
    let success = hex(0x22A06B);
    let warning = hex(0xE08A1E);
    let danger = hex(0xDC4C64);

    let mut c = ThemeColor::default();
    c.background = background;
    c.foreground = foreground;
    c.muted = muted;
    c.secondary = muted;
    c.secondary_foreground = foreground;
    c.secondary_hover = accent;
    c.secondary_active = hex(0xE2D9FB);
    c.muted_foreground = muted_foreground;
    c.primary = primary;
    c.primary_hover = primary_hover;
    c.primary_active = primary_active;
    c.primary_foreground = primary_foreground;
    c.accent = accent;
    c.accent_foreground = accent_foreground;
    c.border = border;
    c.input = input;
    c.ring = ring;
    c.selection = selection;
    c.success = success;
    c.success_hover = hex(0x1E9160);
    c.success_active = hex(0x1A7F54);
    c.success_foreground = hex(0xFFFFFF);
    c.warning = warning;
    c.warning_hover = hex(0xCC7C16);
    c.warning_active = hex(0xB56C10);
    c.warning_foreground = hex(0xFFFFFF);
    c.danger = danger;
    c.danger_hover = hex(0xC93F57);
    c.danger_active = hex(0xB3344C);
    c.danger_foreground = hex(0xFFFFFF);
    c.info = primary;
    c.info_hover = primary_hover;
    c.info_active = primary_active;
    c.info_foreground = primary_foreground;

    // 组件级 token
    c.button = surface;
    c.button_hover = muted;
    c.button_active = accent;
    c.button_foreground = foreground;
    c.button_primary = primary;
    c.button_primary_hover = primary_hover;
    c.button_primary_active = primary_active;
    c.button_primary_foreground = primary_foreground;
    c.button_secondary = muted;
    c.button_secondary_hover = accent;
    c.button_secondary_active = hex(0xE2D9FB);
    c.button_secondary_foreground = foreground;
    c.button_danger = danger;
    c.button_danger_hover = c.danger_hover;
    c.button_danger_active = c.danger_active;
    c.button_danger_foreground = hex(0xFFFFFF);
    c.button_success = success;
    c.button_success_hover = c.success_hover;
    c.button_success_active = c.success_active;
    c.button_success_foreground = hex(0xFFFFFF);
    c.button_warning = warning;
    c.button_warning_hover = c.warning_hover;
    c.button_warning_active = c.warning_active;
    c.button_warning_foreground = hex(0xFFFFFF);
    c.button_info = primary;
    c.button_info_hover = primary_hover;
    c.button_info_active = primary_active;
    c.button_info_foreground = primary_foreground;

    c.popover = surface;
    c.popover_foreground = foreground;
    c.sidebar = muted;
    c.sidebar_foreground = foreground;
    c.sidebar_border = border;
    c.sidebar_accent = accent;
    c.sidebar_accent_foreground = accent_foreground;
    c.sidebar_primary = primary;
    c.sidebar_primary_foreground = primary_foreground;

    c.list = surface;
    c.list_hover = muted;
    c.list_active = accent;
    c.list_active_border = primary;
    c.list_even = hex(0xFBFAFF);
    c.list_head = muted;
    c.list_highlight_foreground = primary;
    c.table = surface;
    c.table_hover = muted;
    c.table_active = accent;
    c.table_active_border = primary;
    c.table_even = hex(0xFBFAFF);
    c.table_head = muted;
    c.table_head_foreground = muted_foreground;
    c.table_foot = muted;
    c.table_foot_foreground = muted_foreground;
    c.table_row_border = border;

    c.tab = hex(0x00000000);
    c.tab_active = accent;
    c.tab_active_foreground = accent_foreground;
    c.tab_foreground = muted_foreground;
    c.tab_bar = background;
    c.tab_bar_segmented = muted;

    c.title_bar = background;
    c.title_bar_border = border;
    c.status_bar = surface;
    c.status_bar_border = border;
    c.window_border = border;
    c.overlay = hsla(0.69, 0.35, 0.12, 0.38);

    c.caret = primary;
    c.link = primary;
    c.link_hover = primary_hover;
    c.link_active = primary_active;
    c.progress_bar = primary;
    c.scrollbar = hex(0x00000000);
    c.scrollbar_thumb = with_alpha(hex(0xB7A7E6), 0.55);
    c.scrollbar_thumb_hover = with_alpha(hex(0x8B6CFF), 0.75);
    c.skeleton = muted;
    c.slider_bar = primary;
    c.slider_thumb = surface;
    c.switch = hex(0xDDD4F2);
    c.switch_thumb = surface;
    c.drag_border = primary;
    c.drop_target = with_alpha(primary, 0.14);
    c.accordion = surface;
    c.group_box = muted;
    c.group_box_foreground = foreground;
    c.description_list_label = muted;
    c.description_list_label_foreground = muted_foreground;
    c.list_highlight_foreground = primary;
    c.table_head_foreground = muted_foreground;

    c.red = hex(0xDC4C64);
    c.red_light = hex(0xF7B8C2);
    c.green = hex(0x22A06B);
    c.green_light = hex(0xA8E5C8);
    c.blue = hex(0x4B6BFB);
    c.blue_light = hex(0xB9C6FF);
    c.yellow = hex(0xE08A1E);
    c.yellow_light = hex(0xF8D7A6);
    c.magenta = hex(0xA24BD8);
    c.magenta_light = hex(0xDDBBF5);
    c.cyan = hex(0x1E9AA8);
    c.cyan_light = hex(0xAEE3E8);
    c.chart_1 = hex(0x6D4AFF);
    c.chart_2 = hex(0x9B7DFF);
    c.chart_3 = hex(0xF28C6B);
    c.chart_4 = hex(0x22A06B);
    c.chart_5 = hex(0x4B6BFB);
    c.chart_bullish = success;
    c.chart_bearish = danger;
    c.chart_grid = border;
    c
}

/// Lavender Dark 调色板。
pub fn lavender_dark_colors() -> ThemeColor {
    let background = hex(0x17131F);
    let surface = hex(0x201A2B);
    let muted = hex(0x272033);
    let secondary = hex(0x2B2339);
    let foreground = hex(0xF3F0FA);
    let muted_foreground = hex(0xA69EBC);
    let primary = hex(0x9B7DFF);
    let primary_hover = hex(0xAB91FF);
    let primary_active = hex(0x8765F5);
    let primary_foreground = hex(0x17131F);
    let accent = hex(0x2F2646);
    let accent_foreground = hex(0xCBB9FF);
    let border = hex(0x332B45);
    let input = hex(0x3D3354);
    let ring = hex(0xA98BFF);
    let selection = hex(0x4A3A7A);
    let success = hex(0x3DCB8B);
    let warning = hex(0xF0A845);
    let danger = hex(0xF06A80);

    let mut c = ThemeColor::default();
    c.background = background;
    c.foreground = foreground;
    c.muted = muted;
    c.secondary = secondary;
    c.secondary_foreground = foreground;
    c.secondary_hover = accent;
    c.secondary_active = hex(0x392E55);
    c.muted_foreground = muted_foreground;
    c.primary = primary;
    c.primary_hover = primary_hover;
    c.primary_active = primary_active;
    c.primary_foreground = primary_foreground;
    c.accent = accent;
    c.accent_foreground = accent_foreground;
    c.border = border;
    c.input = input;
    c.ring = ring;
    c.selection = selection;
    c.success = success;
    c.success_hover = hex(0x4FDB9B);
    c.success_active = hex(0x33B77B);
    c.success_foreground = hex(0x0F1A14);
    c.warning = warning;
    c.warning_hover = hex(0xF5B85F);
    c.warning_active = hex(0xDD9536);
    c.warning_foreground = hex(0x1F1608);
    c.danger = danger;
    c.danger_hover = hex(0xF58295);
    c.danger_active = hex(0xDE566D);
    c.danger_foreground = hex(0x1F0A0E);
    c.info = primary;
    c.info_hover = primary_hover;
    c.info_active = primary_active;
    c.info_foreground = primary_foreground;

    c.button = surface;
    c.button_hover = muted;
    c.button_active = accent;
    c.button_foreground = foreground;
    c.button_primary = primary;
    c.button_primary_hover = primary_hover;
    c.button_primary_active = primary_active;
    c.button_primary_foreground = primary_foreground;
    c.button_secondary = secondary;
    c.button_secondary_hover = accent;
    c.button_secondary_active = hex(0x392E55);
    c.button_secondary_foreground = foreground;
    c.button_danger = danger;
    c.button_danger_hover = c.danger_hover;
    c.button_danger_active = c.danger_active;
    c.button_danger_foreground = hex(0x1F0A0E);
    c.button_success = success;
    c.button_success_hover = c.success_hover;
    c.button_success_active = c.success_active;
    c.button_success_foreground = hex(0x0F1A14);
    c.button_warning = warning;
    c.button_warning_hover = c.warning_hover;
    c.button_warning_active = c.warning_active;
    c.button_warning_foreground = hex(0x1F1608);
    c.button_info = primary;
    c.button_info_hover = primary_hover;
    c.button_info_active = primary_active;
    c.button_info_foreground = primary_foreground;

    c.popover = surface;
    c.popover_foreground = foreground;
    c.sidebar = hex(0x1C1727);
    c.sidebar_foreground = foreground;
    c.sidebar_border = border;
    c.sidebar_accent = accent;
    c.sidebar_accent_foreground = accent_foreground;
    c.sidebar_primary = primary;
    c.sidebar_primary_foreground = primary_foreground;

    c.list = surface;
    c.list_hover = muted;
    c.list_active = accent;
    c.list_active_border = primary;
    c.list_even = hex(0x231C30);
    c.list_head = muted;
    c.list_highlight_foreground = primary;
    c.table = surface;
    c.table_hover = muted;
    c.table_active = accent;
    c.table_active_border = primary;
    c.table_even = hex(0x231C30);
    c.table_head = muted;
    c.table_head_foreground = muted_foreground;
    c.table_foot = muted;
    c.table_foot_foreground = muted_foreground;
    c.table_row_border = border;

    c.tab = hex(0x00000000);
    c.tab_active = accent;
    c.tab_active_foreground = accent_foreground;
    c.tab_foreground = muted_foreground;
    c.tab_bar = background;
    c.tab_bar_segmented = muted;

    c.title_bar = background;
    c.title_bar_border = border;
    c.status_bar = surface;
    c.status_bar_border = border;
    c.window_border = border;
    c.overlay = hsla(0.69, 0.4, 0.03, 0.62);

    c.caret = primary;
    c.link = primary;
    c.link_hover = primary_hover;
    c.link_active = primary_active;
    c.progress_bar = primary;
    c.scrollbar = hex(0x00000000);
    c.scrollbar_thumb = with_alpha(hex(0x6C5A9E), 0.65);
    c.scrollbar_thumb_hover = with_alpha(primary, 0.8);
    c.skeleton = muted;
    c.slider_bar = primary;
    c.slider_thumb = surface;
    c.switch = hex(0x3D3354);
    c.switch_thumb = foreground;
    c.drag_border = primary;
    c.drop_target = with_alpha(primary, 0.22);
    c.accordion = surface;
    c.group_box = muted;
    c.group_box_foreground = foreground;
    c.description_list_label = muted;
    c.description_list_label_foreground = muted_foreground;

    c.red = danger;
    c.red_light = hex(0x7A3A47);
    c.green = success;
    c.green_light = hex(0x2C6B52);
    c.blue = hex(0x7B93FF);
    c.blue_light = hex(0x3A4680);
    c.yellow = warning;
    c.yellow_light = hex(0x7A5A2A);
    c.magenta = hex(0xB77BE8);
    c.magenta_light = hex(0x5A3D78);
    c.cyan = hex(0x45B8C4);
    c.cyan_light = hex(0x2A5B62);
    c.chart_1 = primary;
    c.chart_2 = hex(0xB59CFF);
    c.chart_3 = hex(0xF5A07E);
    c.chart_4 = success;
    c.chart_5 = hex(0x7B93FF);
    c.chart_bullish = success;
    c.chart_bearish = danger;
    c.chart_grid = border;
    c
}

/// 把主题写入 gpui-component 全局 `Theme`。
///
/// 注意 `Theme::update` 在 mode 变化时会重新加载注册的默认主题，所以先切 mode，
/// 再在第二次 update 中覆盖色板、圆角与字体，避免被默认主题冲掉。
pub fn apply_theme(
    cx: &mut App,
    kind: ThemeKind,
    ui_font_size: f32,
    mono_font_family: &str,
    mono_font_size: f32,
) {
    let dark = kind.is_dark(cx);
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::update(cx, |theme| {
        theme.mode = mode;
    });
    Theme::update(cx, |theme| {
        theme.colors = if dark {
            lavender_dark_colors()
        } else {
            lavender_light_colors()
        };
        theme.radius = px(9.);
        theme.radius_lg = px(14.);
        theme.window_radius = px(0.);
        theme.font_size = px(ui_font_size.clamp(11., 20.));
        theme.mono_font_size = px(mono_font_size.clamp(9., 30.));
        if !mono_font_family.trim().is_empty() {
            theme.mono_font_family = mono_font_family.trim().into();
        } else {
            theme.mono_font_family = default_mono_font_family().into();
        }
        theme.shadow = true;
        theme.focus_ring = true;
    });
}

/// 平台默认等宽字体（用户未指定终端字体时使用）。
fn default_mono_font_family() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(target_os = "windows") {
        "Consolas"
    } else {
        "DejaVu Sans Mono"
    }
}

/// 终端配色（不随 gpui-component 主题，单独定义以便终端保留高对比度）。
#[derive(Clone, Copy, Debug)]
pub struct TerminalPalette {
    pub background: Hsla,
    pub foreground: Hsla,
    pub cursor: Hsla,
    pub selection: Hsla,
    pub muted: Hsla,
    pub prompt: Hsla,
    pub green: Hsla,
    pub yellow: Hsla,
    pub red: Hsla,
    pub blue: Hsla,
    pub magenta: Hsla,
    pub cyan: Hsla,
    pub surface: Hsla,
    pub border: Hsla,
}

pub fn terminal_palette(dark: bool) -> TerminalPalette {
    if dark {
        TerminalPalette {
            background: hex(0x17131F),
            foreground: hex(0xE9E3F7),
            cursor: hex(0x9B7DFF),
            selection: hex(0x4A3A7A),
            muted: hex(0x8F86A8),
            prompt: hex(0xA98BFF),
            green: hex(0x3DCB8B),
            yellow: hex(0xF0C05A),
            red: hex(0xF06A80),
            blue: hex(0x8AA4FF),
            magenta: hex(0xC48BFF),
            cyan: hex(0x5AD1DC),
            surface: hex(0x201A2B),
            border: hex(0x332B45),
        }
    } else {
        TerminalPalette {
            background: hex(0xFCFAFF),
            foreground: hex(0x2A2440),
            cursor: hex(0x6D4AFF),
            selection: hex(0xE2D9FF),
            muted: hex(0x8A84A0),
            prompt: hex(0x5B38EB),
            green: hex(0x2E9E6B),
            yellow: hex(0xB97A16),
            red: hex(0xD6455D),
            blue: hex(0x4B6BFB),
            magenta: hex(0xA24BD8),
            cyan: hex(0x1E9AA8),
            surface: hex(0xF6F2FF),
            border: hex(0xE6DFF7),
        }
    }
}

/// 悬浮层（弹窗/卡片）阴影：柔和偏紫。
pub fn soft_shadow(dark: bool) -> Vec<BoxShadow> {
    let ink = if dark {
        hsla(0.72, 0.45, 0.02, 0.55)
    } else {
        hsla(0.72, 0.45, 0.25, 0.13)
    };
    vec![
        BoxShadow::new(px(0.), px(10.), ink).blur_radius(px(18.)),
        BoxShadow::new(
            px(0.),
            px(2.),
            with_alpha(ink, if dark { 0.3 } else { 0.06 }),
        )
        .blur_radius(px(4.)),
    ]
}

/// 卡片阴影：非常轻，靠边框区分层级。
pub fn card_shadow(dark: bool) -> Vec<BoxShadow> {
    let ink = if dark {
        hsla(0.72, 0.45, 0.02, 0.4)
    } else {
        hsla(0.72, 0.5, 0.35, 0.08)
    };
    vec![BoxShadow::new(px(0.), px(2.), ink).blur_radius(px(6.))]
}

/// 半透明主色（用于选中背景、徽标底等）。
pub fn primary_soft(cx: &App, alpha: f32) -> Hsla {
    let primary = cx.theme().primary;
    primary.alpha(alpha)
}

/// 中文默认字体栈提示：留给未来的字体设置。
pub const DEFAULT_TERMINAL_FONT: &str = "";

#[cfg(test)]
mod tests {
    use super::{ThemeKind, hex, lavender_light_colors};
    use gpui_kit::Hsla;

    #[test]
    fn light_palette_has_expected_primary() {
        let colors = lavender_light_colors();
        let expected: Hsla = hex(0x6D4AFF);
        assert!((colors.primary.h - expected.h).abs() < 0.001);
        assert!((colors.primary.s - expected.s).abs() < 0.001);
        assert!((colors.primary.l - expected.l).abs() < 0.001);
    }

    #[test]
    fn theme_toggle_round_trips() {
        assert_eq!(ThemeKind::LavenderLight.toggled(), ThemeKind::LavenderDark);
        assert_eq!(ThemeKind::LavenderDark.toggled(), ThemeKind::LavenderLight);
        assert_eq!(ThemeKind::System.toggled(), ThemeKind::LavenderLight);
    }
}
