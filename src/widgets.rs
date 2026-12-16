//! 通用自绘小组件与样式辅助。所有颜色都从 `cx.theme()` 取，自动跟随主题。

use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::{ActiveTheme, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// 渲染 Lucide 图标。
pub fn icon(name: IconName, size: f32, color: Hsla) -> Icon {
    Icon::new(name).size(px(size)).text_color(color)
}

/// 小圆点（在线状态、步骤指示）。
pub fn dot(color: Hsla, size: f32) -> Div {
    div()
        .flex_shrink_0()
        .size(px(size))
        .rounded(px(size / 2.0))
        .bg(color)
}

/// 圆角徽标 / 药丸标签。
pub fn pill(label: impl Into<SharedString>, bg: Hsla, fg: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .px(px(8.))
        .py(px(2.))
        .rounded(px(999.))
        .bg(bg)
        .text_color(fg)
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

/// 图标按钮（可继续链式添加 `.on_click(...)`）。
pub fn icon_button(id: impl Into<ElementId>, name: IconName, size: f32, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let fg = theme.muted_foreground;
    let hover_bg = theme.accent;
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(28.))
        .rounded(px(7.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(icon(name, size, fg))
}

/// 朴素图标按钮（无悬停底色，用于标签页关闭等）。
pub fn plain_icon_button(
    id: impl Into<ElementId>,
    name: IconName,
    size: f32,
    color: Hsla,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(size + 10.))
        .rounded(px(6.))
        .cursor_pointer()
        .child(icon(name, size, color))
}

/// 自定义开关外观（不带行为，调用方链式 `.on_click(...)`）。
pub fn switch_track(id: impl Into<ElementId>, checked: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let bg = if checked {
        theme.primary
    } else {
        theme.input.opacity(0.7)
    };
    let knob = if checked {
        theme.primary_foreground
    } else {
        theme.popover
    };
    let left = if checked { px(18.) } else { px(2.) };
    div()
        .id(id)
        .relative()
        .flex_shrink_0()
        .w(px(36.))
        .h(px(20.))
        .rounded(px(999.))
        .bg(bg)
        .cursor_pointer()
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(left)
                .size(px(16.))
                .rounded(px(999.))
                .bg(knob)
                .shadow(vec![
                    BoxShadow::new(px(0.), px(1.), hsla(0., 0., 0., 0.2)).blur_radius(px(2.)),
                ]),
        )
}

/// 分段控件中的单个分段（不带行为）。
pub fn segment_pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let surface = theme.popover;
    let fg_active = theme.accent_foreground;
    let fg = theme.muted_foreground;
    let fg_hover = theme.foreground;
    div()
        .id(id)
        .h(px(26.))
        .px(px(10.))
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .rounded(px(7.))
        .cursor_pointer()
        .text_size(px(12.))
        .whitespace_nowrap()
        .when(active, |s| {
            s.bg(surface)
                .text_color(fg_active)
                .font_weight(FontWeight::MEDIUM)
                .shadow(vec![
                    BoxShadow::new(px(0.), px(1.), hsla(0., 0., 0., 0.08)).blur_radius(px(2.)),
                ])
        })
        .when(!active, |s| {
            s.text_color(fg).hover(move |s| s.text_color(fg_hover))
        })
        .child(label.into())
}

/// 侧栏 / 页面通用空状态块。
pub fn empty_state(icon_name: IconName, title: &'static str, hint: &'static str, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .v_flex()
        .items_center()
        .justify_center()
        .gap_2()
        .px(px(18.))
        .py(px(28.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(38.))
                .rounded(px(12.))
                .bg(theme.accent)
                .child(icon(icon_name, 18., theme.accent_foreground)),
        )
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .child(title),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(theme.muted_foreground)
                .text_center()
                .child(hint),
        )
}

/// 表单字段标签 + 输入控件的容器。
pub fn field_box(
    label: impl Into<SharedString>,
    required: bool,
    cx: &App,
    child: impl IntoElement,
) -> Div {
    let theme = cx.theme();
    let label: SharedString = label.into();
    div()
        .v_flex()
        .gap(px(5.))
        .w_full()
        .child(
            div()
                .h_flex()
                .gap_1()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .child(label)
                .when(required, |s| {
                    s.child(div().text_color(theme.danger).child("*"))
                }),
        )
        .child(child)
}

/// 给单行 `Input` 一个固定高度容器，保持表单节奏一致。
pub fn input_shell(child: impl IntoElement, cx: &App) -> Div {
    let _ = cx;
    div().w_full().h(px(34.)).flex().items_center().child(child)
}

/// 小号说明文字。
pub fn hint_text(text: impl Into<SharedString>, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .text_size(px(11.5))
        .text_color(theme.muted_foreground)
        .child(text.into())
}

/// 弹窗遮罩层（全屏、半透明、可点击关闭由调用方决定）。
pub fn modal_backdrop(id: impl Into<ElementId>, cx: &App) -> Stateful<Div> {
    let overlay = cx.theme().overlay;
    div()
        .id(id)
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(overlay)
}

/// 卡片外观（surface + 边框 + 圆角 + 轻阴影）。
pub fn card_style(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .bg(theme.popover)
        .border_1()
        .border_color(theme.border)
        .rounded(px(12.))
        .shadow(crate::theme::card_shadow(theme.is_dark()))
}
