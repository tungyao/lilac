//! 主界面渲染：标题栏、左侧栏（主机树 / 凭据 / 转发）、标签栏、内容区
//! （欢迎页 / 终端 / SFTP / 设置）、底部状态栏、右键菜单、标签页菜单与 Toast。

use crate::app::{LilacApp, SidebarTab, TabKind};
use crate::dialogs_extra::ImportSourceUi;
use crate::models::*;
use crate::runtime::now_ms;
use crate::strings::{self, settings as S, sidebar, status, unlock as U, welcome};
use crate::theme::{card_shadow, soft_shadow};
use crate::toast::{Toast, ToastKind};
use crate::widgets::{
    card_style, dot, empty_state, hint_text, icon, icon_button, pill, plain_icon_button,
    segment_pill, switch_track,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use lilac_sftp::FileState;
use std::collections::BTreeMap;

/// 文本截断（按字符数，避免破坏 CJK/UTF-8 边界）。
fn truncate_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// 带边框的搜索输入框外壳。
fn search_box(
    input: &Entity<InputState>,
    placeholder_icon: IconName,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .h(px(34.))
        .px(px(10.))
        .rounded(px(9.))
        .bg(theme.popover)
        .border_1()
        .border_color(theme.border)
        .child(icon(placeholder_icon, 14., theme.muted_foreground))
        .child(
            div().flex_1().min_w_0().h(px(30.)).child(
                Input::new(input)
                    .appearance(false)
                    .bordered(false)
                    .cleanable(true)
                    .small(),
            ),
        )
}

/// 上下文菜单项（不带行为）。
fn context_item(
    id: impl Into<ElementId>,
    label: &'static str,
    icon_name: IconName,
    danger: bool,
    shortcut: Option<&'static str>,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let fg = if danger {
        theme.danger
    } else {
        theme.foreground
    };
    let hover_bg = if danger {
        theme.danger.opacity(0.1)
    } else {
        theme.accent
    };
    div()
        .id(id)
        .h_flex()
        .items_center()
        .gap_2()
        .h(px(32.))
        .px(px(9.))
        .rounded(px(7.))
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(fg)
        .hover(move |s| s.bg(hover_bg))
        .child(icon(icon_name, 14., fg))
        .child(div().flex_1().child(label))
        .when_some(shortcut, |s, hint| {
            s.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme.muted_foreground)
                    .child(hint),
            )
        })
}

impl LilacApp {
    pub fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let locked = self.store.is_locked();

        let needs_setup = self.store.needs_setup();
        let show_gate = locked || needs_setup;
        let dialog_overlay = self.render_dialog_overlay(window, cx);
        let unlock_overlay = if show_gate {
            Some(self.render_unlock_overlay(window, cx))
        } else {
            None
        };

        let body = if show_gate {
            div().flex_1().min_h_0().into_any_element()
        } else {
            let sidebar = self.render_sidebar(cx);
            let main = div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(self.render_tab_bar(window, cx))
                .child(
                    div()
                        .v_flex()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_content(window, cx)),
                )
                .into_any_element();
            h_flex()
                .flex_1()
                .min_h_0()
                .items_stretch()
                .child(sidebar)
                .child(main)
                .into_any_element()
        };

        let status_bar = if show_gate {
            None
        } else {
            Some(self.render_status_bar(cx))
        };

        div()
            .id("lilac-root")
            .v_flex()
            .relative()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_family.clone())
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.handle_key_down(ev, window, cx);
            }))
            .child(self.render_title_bar(cx))
            .child(body)
            .children(status_bar)
            .children(self.render_tab_menu(window, cx))
            .children(self.render_context_menu(window, cx))
            .children(self.render_toasts(cx))
            .children(dialog_overlay)
            .children(self.render_command_palette(window, cx))
            .children(self.render_transfer_center(cx))
            .children(unlock_overlay)
    }

    // ------------------------------------------------------------ 命令面板（Ctrl+K）

    /// 命令面板浮层：顶部居中卡片（搜索框 + 分组列表 + 快捷键提示），
    /// ↑↓/Ctrl+N/P 移动高亮，回车执行选中项，Esc/Ctrl+K/点击遮罩关闭。
    pub fn render_command_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.palette_open || self.store.is_locked() {
            return None;
        }
        let theme = cx.theme().clone();
        let query = self.palette_input.read(cx).value().to_string();
        if query != self.palette_last_query {
            self.palette_last_query = query;
            self.palette_selected = 0;
        }
        let items = self.palette_visible_items(cx);
        if self.palette_selected >= items.len() {
            self.palette_selected = items.len().saturating_sub(1);
        }
        let selected = self.palette_selected;
        let query_input = self.palette_input.clone();
        let _ = window;

        let mut list = div()
            .id("palette-list")
            .v_flex()
            .gap(px(2.))
            .p(px(6.))
            .max_h(px(336.))
            .overflow_y_scroll();
        if items.is_empty() {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .py(px(28.))
                    .text_size(px(12.5))
                    .text_color(theme.muted_foreground)
                    .child(strings::palette::NO_RESULTS),
            );
        }
        let palette_hover_bg = theme.muted;
        let mut last_group: Option<&'static str> = None;
        for (index, item) in items.iter().enumerate() {
            if last_group != Some(item.group) {
                last_group = Some(item.group);
                list = list.child(
                    div()
                        .px(px(8.))
                        .pt(px(6.))
                        .pb(px(2.))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(item.group),
                );
            }
            let is_selected = index == selected;
            let action = item.action.clone();
            let row_fg = if is_selected {
                theme.accent_foreground
            } else {
                theme.foreground
            };
            let sub_fg = if is_selected {
                theme.accent_foreground.opacity(0.8)
            } else {
                theme.muted_foreground
            };
            list = list.child(
                div()
                    .id(("palette-item", index))
                    .h_flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .h(px(40.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(is_selected, |s| s.bg(theme.accent))
                    .when(!is_selected, |s| s.hover(move |s| s.bg(palette_hover_bg)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(26.))
                            .rounded(px(7.))
                            .flex_shrink_0()
                            .bg(if is_selected {
                                theme.accent_foreground.opacity(0.16)
                            } else {
                                theme.muted
                            })
                            .child(icon(item.icon, 14., row_fg)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(row_fg)
                            .child(item.title.clone()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(11.))
                            .text_color(sub_fg)
                            .child(item.subtitle.clone()),
                    )
                    .on_hover(cx.listener(move |this, hovered, _, cx| {
                        if *hovered && this.palette_selected != index {
                            this.palette_selected = index;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_palette_action(action.clone(), window, cx);
                    })),
            );
        }

        let counter = if items.is_empty() {
            String::new()
        } else {
            format!("{} / {} 项", selected + 1, items.len())
        };
        let card = div()
            .id("command-palette")
            .v_flex()
            .w(px(620.))
            .max_h(px(480.))
            .bg(theme.popover)
            .rounded(px(14.))
            .border_1()
            .border_color(theme.border)
            .shadow(soft_shadow(theme.is_dark()))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(14.))
                    .h(px(48.))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(icon(IconName::Search, 16., theme.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&query_input).appearance(false).bordered(false)),
                    ),
            )
            .child(list)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(14.))
                    .px(px(14.))
                    .h(px(28.))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_size(px(11.))
                    .text_color(theme.muted_foreground)
                    .child(strings::palette::HINT_NAV)
                    .child(strings::palette::HINT_ENTER)
                    .child(strings::palette::HINT_CLOSE)
                    .child(div().flex_1())
                    .child(counter),
            );

        Some(
            div()
                .id("palette-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_start()
                .justify_center()
                .pt(px(88.))
                .px(px(16.))
                .bg(theme.overlay)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.close_command_palette(window, cx)),
                )
                .child(card)
                .into_any_element(),
        )
    }

    // ------------------------------------------------------------ 全局传输中心

    /// 全局传输中心浮层：汇总所有 SFTP 会话的传输镜像；标签关闭后传输由
    /// 工作器保活并在此继续管理（暂停/限速/取消/清理）。Esc 或点遮罩关闭。
    pub fn render_transfer_center(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.transfer_center_open || self.store.is_locked() {
            return None;
        }
        let theme = cx.theme().clone();
        let rate_bps = self.transfer_rate_bps;
        let paused = self.transfers_paused;
        let sessions: Vec<GlobalTransferSession> = self
            .transfer_sessions
            .iter()
            .filter(|s| !s.files.is_empty())
            .cloned()
            .collect();
        let live_sessions: std::collections::HashSet<u64> =
            self.transfer_cmd_txs.keys().copied().collect();
        let total_running: usize = sessions.iter().map(|s| s.running_count()).sum();

        // 限速预设行（不限速 + 三档）。
        let mut rate_row = div().h_flex().items_center().gap(px(6.)).child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child("限速"),
        );
        for (idx, (label, value)) in [
            ("不限速", None),
            ("512KB/s", Some(512 * 1024)),
            ("2MB/s", Some(2 * 1024 * 1024)),
            ("10MB/s", Some(10 * 1024 * 1024)),
        ]
        .iter()
        .enumerate()
        {
            let active = rate_bps == *value;
            rate_row = rate_row.child(
                div()
                    .id(format!("transfer-rate-{idx}"))
                    .h_flex()
                    .items_center()
                    .h(px(24.))
                    .px(px(9.))
                    .rounded(px(999.))
                    .cursor_pointer()
                    .bg(if active {
                        theme.primary
                    } else {
                        theme.muted.opacity(0.6)
                    })
                    .hover(move |s| s.opacity(0.88))
                    .text_size(px(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active {
                        theme.primary_foreground
                    } else {
                        theme.muted_foreground
                    })
                    .child(*label)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_global_rate_limit(*value, cx)),
                    ),
            );
        }

        let mut list = div()
            .id("transfer-center-list")
            .v_flex()
            .max_h(px(384.))
            .overflow_y_scroll();
        if sessions.is_empty() {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(20.))
                    .py(px(36.))
                    .v_flex()
                    .gap_1()
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child("暂无传输任务")
                    .child(div().text_size(px(11.)).child(
                        "在 SFTP 标签页发起上传/下载后可在此查看；关闭标签页后传输继续在这里进行。",
                    )),
            );
        }
        for session in &sessions {
            let sid = session.session_id;
            let live = live_sessions.contains(&sid);
            let running = session.running_count();
            list = list.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(4.))
                    .border_t_1()
                    .border_color(theme.border.opacity(0.6))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(session.label.clone()),
                    )
                    .when(session.detached, |s| {
                        s.child(pill(
                            "标签已关闭 · 后台运行",
                            theme.accent,
                            theme.accent_foreground,
                        ))
                    })
                    .when(session.ended, |s| {
                        s.child(pill("已结束", theme.muted, theme.muted_foreground))
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .flex_shrink_0()
                            .child(format!("{running} 进行中 · {} 总计", session.files.len())),
                    ),
            );
            for file in &session.files {
                let (state_text, state_color) = match file.state {
                    FileState::Pending | FileState::Running => {
                        if paused {
                            ("已暂停".to_string(), theme.warning)
                        } else {
                            (format_speed(file.speed_bps), theme.primary)
                        }
                    }
                    FileState::Completed => ("完成".to_string(), theme.success),
                    FileState::Failed => ("失败".to_string(), theme.danger),
                    FileState::Skipped => ("已跳过".to_string(), theme.warning),
                    FileState::Cancelled => ("已取消".to_string(), theme.muted_foreground),
                };
                let (verify_color) = match &file.verify {
                    VerifyState::Ok { .. } => theme.success,
                    VerifyState::Checking => theme.primary,
                    VerifyState::Mismatch { .. } => theme.danger,
                    VerifyState::Unavailable(_) => theme.warning,
                    _ => theme.muted_foreground,
                };
                let percent = (file.progress() * 100.0).round() as u32;
                let sub_text = if file.is_running() {
                    format!("→ {} · 剩余 {}", file.target, format_eta(file.eta_secs))
                } else if file.state == FileState::Failed {
                    format!(
                        "→ {} · {}",
                        file.target,
                        file.error.clone().unwrap_or_else(|| "传输失败".into())
                    )
                } else {
                    format!("→ {}", file.target)
                };
                let can_cancel = file.is_running() && live;
                let batch = file.batch;
                list = list.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .px(px(14.))
                        .h(px(40.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(24.))
                                .rounded(px(6.))
                                .flex_shrink_0()
                                .bg(if file.upload {
                                    theme.primary.opacity(0.12)
                                } else {
                                    theme.success.opacity(0.12)
                                })
                                .child(icon(
                                    if file.upload {
                                        IconName::ArrowUp
                                    } else {
                                        IconName::ArrowDown
                                    },
                                    12.,
                                    if file.upload {
                                        theme.primary
                                    } else {
                                        theme.success
                                    },
                                )),
                        )
                        .child(
                            div()
                                .v_flex()
                                .w(px(180.))
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(format!(
                                            "{} · {}",
                                            if file.upload { "上传" } else { "下载" },
                                            file.name
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(theme.muted_foreground)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(sub_text),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h(px(6.))
                                .rounded(px(999.))
                                .bg(theme.muted)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(file.progress().clamp(0.0, 1.0)))
                                        .rounded(px(999.))
                                        .bg(match file.state {
                                            FileState::Pending | FileState::Running => {
                                                theme.primary
                                            }
                                            FileState::Completed => theme.success,
                                            _ => theme.muted_foreground,
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .w(px(36.))
                                .flex_shrink_0()
                                .text_right()
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground)
                                .child(format!("{percent}%")),
                        )
                        .child(
                            div()
                                .w(px(84.))
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(state_color)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(state_text),
                        )
                        .child(
                            div()
                                .w(px(58.))
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(verify_color)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                // 已取消/失败/跳过的行不再显示校验徽标。
                                .child(
                                    if matches!(
                                        file.state,
                                        FileState::Failed
                                            | FileState::Cancelled
                                            | FileState::Skipped
                                    ) {
                                        ""
                                    } else {
                                        file.verify.label()
                                    },
                                ),
                        )
                        .child(
                            icon_button(
                                format!("global-cancel-{sid}-{}", file.file_key),
                                IconName::X,
                                13.,
                                cx,
                            )
                            .when(!can_cancel, |s| s.opacity(0.3))
                            .when(can_cancel, |s| {
                                s.on_click(cx.listener(move |this, _, _, cx| {
                                    this.cancel_global_batch(sid, batch, cx)
                                }))
                            }),
                        ),
                );
            }
            if session.has_finished() || (session.detached && live) {
                let mut footer = div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(14.))
                    .pb(px(10.))
                    .pt(px(2.));
                if session.has_finished() {
                    footer = footer.child(
                        Button::new(format!("global-clear-{sid}"))
                            .xsmall()
                            .ghost()
                            .icon(IconName::Eraser)
                            .label("清除已完成")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.clear_global_finished(sid, cx)
                            })),
                    );
                }
                if session.detached && live {
                    footer = footer.child(
                        Button::new(format!("global-close-{sid}"))
                            .xsmall()
                            .ghost()
                            .label("关闭后台会话")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_global_session(sid, cx)
                            })),
                    );
                }
                list = list.child(footer);
            }
        }

        let card = div()
            .id("transfer-center")
            .v_flex()
            .w(px(640.))
            .max_h(px(600.))
            .bg(theme.popover)
            .rounded(px(14.))
            .border_1()
            .border_color(theme.border)
            .shadow(soft_shadow(theme.is_dark()))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(14.))
                    .h(px(48.))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(icon(IconName::ArrowDownUp, 16., theme.accent))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("传输中心"),
                    )
                    .when(total_running > 0, |s| {
                        s.child(pill(
                            format!("{total_running} 进行中"),
                            theme.primary,
                            theme.primary_foreground,
                        ))
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("transfer-pause-all")
                            .xsmall()
                            .ghost()
                            .icon(if paused {
                                IconName::Play
                            } else {
                                IconName::Pause
                            })
                            .label(if paused {
                                "继续全部"
                            } else {
                                "暂停全部"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next = !this.transfers_paused;
                                this.set_transfers_paused(next, cx)
                            })),
                    ),
            )
            .child(div().px(px(14.)).py(px(8.)).child(rate_row))
            .child(list)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .px(px(14.))
                    .h(px(28.))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_size(px(11.))
                    .text_color(theme.muted_foreground)
                    .child("关闭 SFTP 标签后传输继续在此运行；限速与暂停对全部会话生效。"),
            );

        Some(
            div()
                .id("transfer-center-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_start()
                .justify_end()
                .pt(px(54.))
                .pr(px(14.))
                .bg(theme.overlay)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.transfer_center_open = false;
                        cx.notify();
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }

    // ------------------------------------------------------------ 标题栏

    fn render_title_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let locked = self.store.is_locked();
        let dark = theme.is_dark();
        let mock = self.store.is_mock();

        let vault_chip = div()
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(26.))
            .px(px(10.))
            .rounded(px(999.))
            .bg(if locked {
                theme.warning.opacity(0.12)
            } else {
                theme.success.opacity(0.12)
            })
            .child(dot(if locked { theme.warning } else { theme.success }, 7.))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if locked { theme.warning } else { theme.success })
                    .child(if locked {
                        sidebar::VAULT_LOCKED
                    } else {
                        sidebar::VAULT_UNLOCKED
                    }),
            );

        let sync_count = self.sync_record_count;
        let sync_fg = if sync_count > 0 {
            theme.accent_foreground
        } else {
            theme.muted_foreground
        };
        let sync_chip = div()
            .id("titlebar-sync-records")
            .h_flex()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .px(px(9.))
            .rounded(px(8.))
            .cursor_pointer()
            .bg(if sync_count > 0 {
                theme.accent
            } else {
                theme.muted.opacity(0.6)
            })
            .hover(move |s| s.opacity(0.88))
            .child(icon(IconName::DatabaseBackup, 15., sync_fg))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(sync_fg)
                    .child("同步记录"),
            )
            .when(sync_count > 0, |s| {
                s.child(pill(
                    format!("{sync_count}"),
                    theme.primary,
                    theme.primary_foreground,
                ))
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_sync_records_window(window, cx);
            }));

        let running_count = self.running_transfer_count();
        let center_open = self.transfer_center_open;
        let transfer_fg = if running_count > 0 || center_open {
            theme.accent_foreground
        } else {
            theme.muted_foreground
        };
        let transfer_chip = div()
            .id("titlebar-transfer-center")
            .h_flex()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .px(px(9.))
            .rounded(px(8.))
            .cursor_pointer()
            .bg(if running_count > 0 || center_open {
                theme.accent
            } else {
                theme.muted.opacity(0.6)
            })
            .hover(move |s| s.opacity(0.88))
            .child(icon(IconName::ArrowDownUp, 15., transfer_fg))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(transfer_fg)
                    .child("传输"),
            )
            .when(running_count > 0, |s| {
                s.child(pill(
                    format!("{running_count}"),
                    theme.primary,
                    theme.primary_foreground,
                ))
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.transfer_center_open = !this.transfer_center_open;
                cx.notify();
            }));

        div()
            .h_flex()
            .items_center()
            .gap_3()
            .h(px(46.))
            .px(px(14.))
            .flex_shrink_0()
            .bg(theme.background)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .rounded(px(8.))
                    .bg(theme.primary)
                    .child(icon(IconName::Flower2, 15., theme.primary_foreground)),
            )
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.foreground)
                    .child(strings::APP_NAME),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(theme.border))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(strings::APP_TAGLINE),
            )
            .when(mock, |s| {
                s.child(pill("演示模式", theme.accent, theme.accent_foreground))
            })
            .child(div().flex_1())
            .when(!locked, |s| {
                s.child(
                    div()
                        .id("titlebar-palette")
                        .h_flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(26.))
                        .px(px(10.))
                        .rounded(px(999.))
                        .cursor_pointer()
                        .bg(theme.muted.opacity(0.55))
                        .hover(|s| s.opacity(0.85))
                        .child(icon(IconName::Search, 13., theme.muted_foreground))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme.muted_foreground)
                                .child(strings::palette::TITLEBAR_TRIGGER),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(theme.muted_foreground)
                                .child("Ctrl+K"),
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.open_command_palette(window, cx)
                            }),
                        ),
                )
            })
            .when(!locked, |s| s.child(transfer_chip))
            .when(!locked, |s| s.child(sync_chip))
            .child(vault_chip)
            .child(
                icon_button(
                    "titlebar-theme",
                    if dark { IconName::Sun } else { IconName::Moon },
                    15.,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx))),
            )
            .when(!locked, |s| {
                s.child(
                    icon_button("titlebar-settings", IconName::Settings, 15., cx)
                        .on_click(cx.listener(|this, _, _, cx| this.open_settings_tab(cx))),
                )
            })
            .when(!locked, |s| {
                s.child(
                    icon_button("titlebar-lock", IconName::Lock, 15., cx).on_click(
                        cx.listener(|this, _, window, cx| this.request_lock_vault(window, cx)),
                    ),
                )
            })
            .into_any_element()
    }

    // ------------------------------------------------------------ 侧栏

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let dark = theme.is_dark();
        let active_tab = self.sidebar_tab;

        let make_tab =
            |tab: SidebarTab, icon_name: IconName, id: &'static str, cx: &mut Context<Self>| {
                let active = active_tab == tab;
                let fg = if active {
                    theme.accent_foreground
                } else {
                    theme.muted_foreground
                };
                let surface = theme.popover;
                let accent_fg = theme.accent_foreground;
                let hover_fg = theme.foreground;
                let hover_bg = theme.accent.opacity(0.5);
                div()
                    .id(id)
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .h(px(32.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .when(active, |s| {
                        s.bg(surface)
                            .text_color(accent_fg)
                            .font_weight(FontWeight::MEDIUM)
                            .shadow(vec![
                                BoxShadow::new(px(0.), px(1.), hsla(0., 0., 0., 0.08))
                                    .blur_radius(px(2.)),
                            ])
                    })
                    .when(!active, |s| {
                        s.text_color(fg)
                            .hover(move |s| s.text_color(hover_fg).bg(hover_bg))
                    })
                    .child(icon(icon_name, 14., fg))
                    .child(tab.label())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.sidebar_tab = tab;
                        let _ = window;
                        cx.notify();
                    }))
            };

        let segmented = div()
            .h_flex()
            .items_center()
            .gap(px(2.))
            .p(px(3.))
            .mx(px(12.))
            .mt(px(12.))
            .rounded(px(11.))
            .bg(theme.background.opacity(if dark { 0.6 } else { 0.8 }))
            .border_1()
            .border_color(theme.border.opacity(0.7))
            .child(make_tab(
                SidebarTab::Hosts,
                IconName::Server,
                "side-tab-hosts",
                cx,
            ))
            .child(make_tab(
                SidebarTab::Credentials,
                IconName::KeyRound,
                "side-tab-creds",
                cx,
            ))
            .child(make_tab(
                SidebarTab::Forwards,
                IconName::Waypoints,
                "side-tab-fwds",
                cx,
            ));

        let search = match self.sidebar_tab {
            SidebarTab::Hosts => {
                search_box(&self.host_search, IconName::Search, cx).into_any_element()
            }
            SidebarTab::Credentials => {
                search_box(&self.cred_search, IconName::Search, cx).into_any_element()
            }
            SidebarTab::Forwards => {
                search_box(&self.forward_search, IconName::Search, cx).into_any_element()
            }
        };

        let panel: AnyElement = match self.sidebar_tab {
            SidebarTab::Hosts => self.render_hosts_panel(cx),
            SidebarTab::Credentials => self.render_credentials_panel(cx),
            SidebarTab::Forwards => self.render_forwards_panel(cx),
        };

        let locked = self.store.is_locked();
        let lock_btn = div()
            .id("sidebar-vault")
            .h_flex()
            .items_center()
            .gap_2()
            .px(px(8.))
            .h(px(28.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover({
                let hover_bg = theme.accent;
                move |s| s.bg(hover_bg)
            })
            .child(icon(
                if locked {
                    IconName::Lock
                } else {
                    IconName::LockOpen
                },
                14.,
                if locked { theme.warning } else { theme.success },
            ))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .child(if locked { "已锁定" } else { "已解锁" }),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                if this.store.is_locked() {
                    let input = this.unlock_password.clone();
                    this.focus_entity_input(&input, window, cx);
                } else {
                    this.request_lock_vault(window, cx);
                }
            }));

        let bottom = div()
            .h_flex()
            .items_center()
            .gap_1()
            .h(px(44.))
            .px(px(10.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .child(lock_btn)
            .child(div().flex_1())
            .child(
                icon_button("sidebar-import", IconName::Import, 14., cx).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.open_import_dialog(ImportSourceUi::OpenSsh, window, cx)
                    },
                )),
            )
            .child(
                icon_button("sidebar-settings", IconName::Settings, 14., cx)
                    .on_click(cx.listener(|this, _, _, cx| this.open_settings_tab(cx))),
            )
            .child(
                icon_button(
                    "sidebar-theme",
                    if dark { IconName::Sun } else { IconName::Moon },
                    14.,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx))),
            );

        div()
            .v_flex()
            .w(px(252.))
            .h_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            // 品牌（含版本徽标）只由顶部标题栏显示，侧栏顶部不再重复。
            .child(segmented)
            .child(div().px(px(12.)).pt(px(10.)).pb(px(6.)).child(search))
            .child(div().v_flex().flex_1().min_h_0().child(panel))
            .child(bottom)
            .into_any_element()
    }

    fn render_hosts_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let query = self.host_search.read(cx).value().trim().to_lowercase();

        let filtered: Vec<HostEntry> = self
            .hosts
            .iter()
            .filter(|h| {
                if query.is_empty() {
                    return true;
                }
                h.name.to_lowercase().contains(&query)
                    || h.address.to_lowercase().contains(&query)
                    || h.group.to_lowercase().contains(&query)
                    || h.username.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();

        // 分组（BTreeMap 保证稳定顺序；未分组放最后）
        let mut groups: BTreeMap<String, Vec<HostEntry>> = BTreeMap::new();
        for host in filtered {
            let group = if host.group.trim().is_empty() {
                sidebar::UNGROUPED.to_string()
            } else {
                host.group.clone()
            };
            groups.entry(group).or_default().push(host);
        }
        if let Some(ungrouped) = groups.remove(sidebar::UNGROUPED) {
            groups.insert(sidebar::UNGROUPED.to_string(), ungrouped);
        }

        let header = div()
            .h_flex()
            .items_center()
            .gap_2()
            .px(px(14.))
            .h(px(34.))
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(format!("主机 · {}", self.hosts.len())),
            )
            .child(div().flex_1())
            .child(icon_button("hosts-add", IconName::Plus, 15., cx).on_click(
                cx.listener(|this, _, window, cx| this.open_host_dialog(None, window, cx)),
            ));

        let selected = self.selected_host.clone();
        let collapsed = self.collapsed_groups.clone();

        let mut rows: Vec<AnyElement> = Vec::new();
        for (group, hosts) in &groups {
            let is_collapsed = collapsed.contains(group);
            let group_for_toggle = group.clone();
            let group_key = format!("host-group-{group}");
            rows.push(
                div()
                    .id(format!("host-group-{group}"))
                    .h_flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(28.))
                    .px(px(6.))
                    .mt(px(2.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover({
                        let hover_bg = theme.accent.opacity(0.7);
                        move |s| s.bg(hover_bg)
                    })
                    .child(icon(
                        if is_collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        },
                        13.,
                        theme.muted_foreground,
                    ))
                    .child(icon(
                        if is_collapsed {
                            IconName::Folder
                        } else {
                            IconName::FolderOpen
                        },
                        13.,
                        theme.accent_foreground,
                    ))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(group.clone()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.muted_foreground)
                            .child(format!("{}", hosts.len())),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.collapsed_groups.remove(&group_for_toggle) {
                            this.collapsed_groups.insert(group_for_toggle.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            );
            let _ = group_key;
            if is_collapsed {
                continue;
            }
            for host in hosts {
                let is_selected = selected.as_deref() == Some(host.id.as_str());
                let host_id = host.id.clone();
                let host_for_dbl = host.id.clone();
                let display_name = host.display_name();
                let address_line = host.user_at_address();
                let (row_bg, row_hover, name_fg, sub_fg) = if is_selected {
                    (
                        theme.accent,
                        theme.accent,
                        theme.accent_foreground,
                        theme.accent_foreground.opacity(0.78),
                    )
                } else {
                    (
                        hsla(0., 0., 0., 0.),
                        theme.background.opacity(0.8),
                        theme.foreground,
                        theme.muted_foreground,
                    )
                };
                let tile_bg = if is_selected {
                    theme.popover
                } else {
                    theme.popover.opacity(0.85)
                };
                let tile_fg = if is_selected {
                    theme.accent_foreground
                } else {
                    theme.primary
                };
                let auth_icon = match &host.auth {
                    HostAuthUi::Password => IconName::KeyRound,
                    HostAuthUi::Credential { .. } => IconName::FileKey,
                    HostAuthUi::None => IconName::FingerprintPattern,
                };
                rows.push(
                    div()
                        .id(format!("host-row-{host_id}"))
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .h(px(40.))
                        .px(px(6.))
                        .rounded(px(9.))
                        .cursor_pointer()
                        .bg(row_bg)
                        .when(is_selected, |s| {
                            s.border_1().border_color(theme.primary.opacity(0.35))
                        })
                        .hover(move |s| s.bg(row_hover))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(24.))
                                .rounded(px(7.))
                                .bg(tile_bg)
                                .child(icon(IconName::Server, 13., tile_fg)),
                        )
                        .child(
                            div()
                                .v_flex()
                                .gap(px(0.))
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(if is_selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(name_fg)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(truncate_chars(&display_name, 20)),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(sub_fg)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(truncate_chars(&address_line, 26)),
                                ),
                        )
                        .child(icon(auth_icon, 12., sub_fg.opacity(0.8)))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                this.open_host_context_menu(host_id.clone(), ev.position, cx);
                            }),
                        )
                        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                            this.selected_host = Some(host_for_dbl.clone());
                            if ev.click_count() >= 2 {
                                this.connect_host(&host_for_dbl, window, cx);
                            } else {
                                cx.notify();
                            }
                        }))
                        .into_any_element(),
                );
            }
        }

        let list_body: AnyElement = if self.hosts.is_empty() {
            empty_state(
                IconName::Server,
                sidebar::NO_HOSTS,
                sidebar::NO_HOSTS_HINT,
                cx,
            )
            .into_any_element()
        } else if rows.is_empty() {
            empty_state(
                IconName::Search,
                sidebar::NO_MATCH,
                "换一个关键词试试，支持名称、地址、用户名与分组。",
                cx,
            )
            .into_any_element()
        } else {
            div()
                .id("host-tree")
                .v_flex()
                .flex_1()
                .min_h_0()
                .gap(px(1.))
                .px(px(8.))
                .pb(px(10.))
                .overflow_y_scroll()
                .children(rows)
                .into_any_element()
        };

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .child(header)
            .child(list_body)
            .into_any_element()
    }

    fn render_credentials_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let query = self.cred_search.read(cx).value().trim().to_lowercase();
        let creds: Vec<CredentialEntry> = self
            .credentials
            .iter()
            .filter(|c| {
                query.is_empty()
                    || c.name.to_lowercase().contains(&query)
                    || c.username.to_lowercase().contains(&query)
                    || c.kind.label().to_lowercase().contains(&query)
            })
            .cloned()
            .collect();
        let selected = self.selected_credential.clone();

        let header = div()
            .h_flex()
            .items_center()
            .gap_2()
            .px(px(14.))
            .h(px(34.))
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(format!("凭据 · {}", self.credentials.len())),
            )
            .child(div().flex_1())
            .child(icon_button("cred-add", IconName::Plus, 15., cx).on_click(
                cx.listener(|this, _, window, cx| this.open_credential_dialog(None, window, cx)),
            ));

        let body: AnyElement = if self.credentials.is_empty() {
            empty_state(
                IconName::KeyRound,
                sidebar::NO_CREDENTIALS,
                sidebar::NO_CREDENTIALS_HINT,
                cx,
            )
            .into_any_element()
        } else if creds.is_empty() {
            empty_state(IconName::Search, sidebar::NO_MATCH, "没有匹配的凭据。", cx)
                .into_any_element()
        } else {
            let mut cards: Vec<AnyElement> = Vec::new();
            for cred in &creds {
                let is_selected = selected.as_deref() == Some(cred.id.as_str());
                let cred_id = cred.id.clone();
                let cred_for_edit = cred.clone();
                let cred_for_del = cred.id.clone();
                let (kind_icon, kind_color) = match cred.kind {
                    CredentialKindUi::Password => (IconName::KeyRound, theme.primary),
                    CredentialKindUi::Key => (IconName::FileKey, theme.primary),
                    CredentialKindUi::Agent => (IconName::FingerprintPattern, theme.success),
                };
                let card_bg = if is_selected {
                    theme.accent
                } else {
                    theme.popover
                };
                let title_fg = if is_selected {
                    theme.accent_foreground
                } else {
                    theme.foreground
                };
                let pub_key = cred.public_key.clone();
                let mut card = div()
                    .id(format!("cred-card-{}", cred.id))
                    .v_flex()
                    .gap_2()
                    .p(px(10.))
                    .rounded(px(10.))
                    .bg(card_bg)
                    .border_1()
                    .border_color(if is_selected {
                        theme.primary.opacity(0.4)
                    } else {
                        theme.border
                    })
                    .cursor_pointer()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(26.))
                                    .rounded(px(8.))
                                    .bg(if is_selected {
                                        theme.popover
                                    } else {
                                        theme.accent
                                    })
                                    .child(icon(kind_icon, 14., kind_color)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(title_fg)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(truncate_chars(&cred.name, 18)),
                            )
                            .child(pill(cred.kind.label(), theme.muted, theme.muted_foreground))
                            .child(
                                plain_icon_button(
                                    format!("cred-edit-{}", cred.id),
                                    IconName::Pencil,
                                    12.,
                                    theme.muted_foreground,
                                )
                                .size(px(24.))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.open_credential_dialog(
                                            Some(&cred_for_edit),
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                plain_icon_button(
                                    format!("cred-delete-{}", cred.id),
                                    IconName::Trash,
                                    12.,
                                    theme.danger.opacity(0.85),
                                )
                                .size(px(24.))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.request_delete_credential(&cred_for_del, cx);
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.muted_foreground)
                            .child(if cred.username.is_empty() {
                                "未指定用户名".to_string()
                            } else {
                                format!("用户名 {}", cred.username)
                            }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_credential = Some(cred_id.clone());
                        cx.notify();
                    }));
                if let Some(pk) = pub_key {
                    let copy_value = pk.clone();
                    card = card.child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .px(px(7.))
                            .h(px(24.))
                            .rounded(px(6.))
                            .bg(theme.muted)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(10.))
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(truncate_chars(&pk, 28)),
                            )
                            .child(
                                plain_icon_button(
                                    format!("cred-copy-{}", cred.id),
                                    IconName::Copy,
                                    11.,
                                    theme.muted_foreground,
                                )
                                .size(px(20.))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.copy_text(copy_value.clone(), cx);
                                    },
                                )),
                            ),
                    );
                }
                cards.push(card.into_any_element());
            }
            div()
                .id("cred-list")
                .v_flex()
                .flex_1()
                .min_h_0()
                .gap(px(7.))
                .px(px(12.))
                .pb(px(10.))
                .overflow_y_scroll()
                .children(cards)
                .into_any_element()
        };

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .child(header)
            .child(body)
            .into_any_element()
    }

    fn render_forwards_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let query = self.forward_search.read(cx).value().trim().to_lowercase();
        let rules: Vec<ForwardRuleUi> = self
            .forwards
            .iter()
            .filter(|f| {
                query.is_empty()
                    || f.name.to_lowercase().contains(&query)
                    || f.summary().to_lowercase().contains(&query)
            })
            .cloned()
            .collect();
        let checked_bg = theme.primary;
        let unchecked_bg = theme.input.opacity(0.7);
        let knob_on = theme.primary_foreground;
        let knob_off = theme.popover;

        let header = div()
            .h_flex()
            .items_center()
            .gap_2()
            .px(px(14.))
            .h(px(34.))
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(format!("端口转发 · {}", self.forwards.len())),
            )
            .child(div().flex_1())
            .child(icon_button("fwd-add", IconName::Plus, 15., cx).on_click(
                cx.listener(|this, _, window, cx| this.open_forward_dialog(None, window, cx)),
            ));

        let body: AnyElement = if self.forwards.is_empty() {
            empty_state(
                IconName::Waypoints,
                sidebar::NO_FORWARDS,
                sidebar::NO_FORWARDS_HINT,
                cx,
            )
            .into_any_element()
        } else if rules.is_empty() {
            empty_state(
                IconName::Search,
                sidebar::NO_MATCH,
                "没有匹配的转发规则。",
                cx,
            )
            .into_any_element()
        } else {
            let cards: Vec<AnyElement> = rules
                .iter()
                .map(|rule| {
                    let rule_id = rule.id.clone();
                    let rule_edit = rule.clone();
                    let rule_del = rule.id.clone();
                    let rule_del_name = rule.name.clone();
                    let enabled = rule.enabled;
                    let host_name = rule
                        .host_id
                        .as_ref()
                        .and_then(|id| self.hosts.iter().find(|h| &h.id == id))
                        .map(|h| h.display_name())
                        .unwrap_or_else(|| "未关联主机".into());
                    let _ = (checked_bg, unchecked_bg, knob_on, knob_off);
                    let is_running = self.forwards_running.contains_key(&rule.id);
                    let failed_text = self.forwards_failed.get(&rule.id).map(|(_, m)| m.clone());
                    div()
                        .id(format!("fwd-card-{}", rule.id))
                        .v_flex()
                        .gap_2()
                        .p(px(10.))
                        .rounded(px(10.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .child(pill(
                                    format!("{} · {}", rule.kind.short(), rule.kind.label()),
                                    theme.accent,
                                    theme.accent_foreground,
                                ))
                                .when(is_running, |s| {
                                    s.child(pill(
                                        "运行中",
                                        theme.success.opacity(0.14),
                                        theme.success,
                                    ))
                                })
                                .when(failed_text.is_some(), |s| {
                                    s.child(pill(
                                        "启动失败",
                                        theme.danger.opacity(0.14),
                                        theme.danger,
                                    ))
                                })
                                .when(enabled && !is_running && failed_text.is_none(), |s| {
                                    s.child(pill("待连接", theme.muted, theme.muted_foreground))
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(truncate_chars(&rule.name, 14)),
                                )
                                .child(
                                    switch_track(format!("fwd-switch-{}", rule.id), enabled, cx)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_forward_enabled(&rule_id, cx);
                                        })),
                                )
                                .child(
                                    plain_icon_button(
                                        format!("fwd-edit-{}", rule.id),
                                        IconName::Pencil,
                                        12.,
                                        theme.muted_foreground,
                                    )
                                    .size(px(24.))
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.open_forward_dialog(Some(&rule_edit), window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    plain_icon_button(
                                        format!("fwd-del-{}", rule.id),
                                        IconName::Trash,
                                        12.,
                                        theme.danger.opacity(0.85),
                                    )
                                    .size(px(24.))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.open_confirm(
                                                "删除转发规则",
                                                format!(
                                                    "确定要删除转发规则「{}」吗？",
                                                    rule_del_name
                                                ),
                                                None,
                                                "删除",
                                                true,
                                                crate::dialogs_extra::ConfirmAction::DeleteForward(
                                                    rule_del.clone(),
                                                ),
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(rule.summary()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground)
                                .child(format!("主机：{host_name}")),
                        )
                        .when_some(failed_text, |s, msg| {
                            s.child(div().text_size(px(11.)).text_color(theme.danger).child(msg))
                        })
                        .into_any_element()
                })
                .collect();
            div()
                .id("fwd-list")
                .v_flex()
                .flex_1()
                .min_h_0()
                .gap(px(7.))
                .px(px(12.))
                .pb(px(10.))
                .overflow_y_scroll()
                .children(cards)
                .into_any_element()
        };

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .child(header)
            .child(body)
            .into_any_element()
    }

    // ------------------------------------------------------------ 标签栏

    fn render_tab_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let active = self.active_tab;
        let tab_count = self.tabs.len();
        let mut tab_elements: Vec<AnyElement> = Vec::new();

        for index in 0..tab_count {
            let Some(tab) = self.tabs.get(index) else {
                continue;
            };
            let is_active = index == active;
            let id = tab.id.clone();
            let (icon_name, title): (IconName, String) = match &tab.kind {
                TabKind::Welcome => (IconName::House, strings::tabs::WELCOME.to_string()),
                TabKind::Terminal(term_id) => {
                    let title = self
                        .terminals
                        .iter()
                        .find(|t| &t.id == term_id)
                        .map(|t| t.title.clone())
                        .unwrap_or_else(|| strings::tabs::TERMINAL.to_string());
                    (IconName::Terminal, title)
                }
                TabKind::Sftp(view) => (IconName::FolderSync, view.read(cx).tab_title()),
                TabKind::Settings => (IconName::Settings, strings::tabs::SETTINGS.to_string()),
            };
            let closable = !matches!(tab.kind, TabKind::Welcome);
            let fg = if is_active {
                theme.accent_foreground
            } else {
                theme.muted_foreground
            };
            let hover_bg = theme.muted;
            let active_bg = theme.accent;
            let underline = theme.primary;
            let border = theme.border;

            let close_btn = plain_icon_button(
                ("tab-close", index),
                IconName::X,
                12.,
                if is_active {
                    theme.accent_foreground.opacity(0.8)
                } else {
                    theme.muted_foreground
                },
            )
            .size(px(20.))
            .hover({
                let danger = theme.danger;
                move |s| s.bg(danger.opacity(0.14))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.close_tab(index, cx);
            }));

            let tab_el = div()
                .id(id.clone())
                .relative()
                .h_flex()
                .items_center()
                .gap(px(6.))
                .h(px(32.))
                .pl(px(10.))
                .pr(if closable { px(5.) } else { px(12.) })
                .rounded(px(8.))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(fg)
                .when(is_active, |s| {
                    s.bg(active_bg)
                        .font_weight(FontWeight::MEDIUM)
                        .border_1()
                        .border_color(border)
                })
                .when(!is_active, |s| s.hover(move |s| s.bg(hover_bg)))
                .child(icon(icon_name, 14., fg))
                .child(
                    div()
                        .max_w(px(160.))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .child(truncate_chars(&title, 22)),
                )
                .when(closable, |s| s.child(close_btn))
                .when(is_active, |s| {
                    s.child(
                        div()
                            .absolute()
                            .bottom(px(-1.))
                            .left(px(10.))
                            .right(px(10.))
                            .h(px(2.))
                            .rounded(px(2.))
                            .bg(underline),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_tab(index, cx);
                }));
            tab_elements.push(tab_el.into_any_element());
        }

        let menu_open = self.tab_menu_open;
        let plus_btn = icon_button("tab-add", IconName::Plus, 15., cx)
            .when(menu_open, |s| s.bg(theme.accent))
            .on_click(cx.listener(|this, _, _, cx| {
                this.tab_menu_open = !this.tab_menu_open;
                this.context_menu = None;
                cx.notify();
            }));

        let _ = window;

        div()
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(44.))
            .px(px(10.))
            .flex_shrink_0()
            .bg(theme.background)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(3.))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .children(tab_elements),
            )
            .child(plus_btn)
            .child(
                Button::new("tabbar-new-host")
                    .small()
                    .primary()
                    .icon(IconName::Plus)
                    .label(strings::tabs::NEW_HOST_SHORT)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_host_dialog(None, window, cx);
                    })),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------ 内容区分发

    fn render_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let kind = self.tabs.get(self.active_tab).map(|t| t.kind.clone());
        match kind {
            Some(TabKind::Welcome) => self.render_welcome(window, cx),
            Some(TabKind::Terminal(term_id)) => {
                if let Some(idx) = self.terminals.iter().position(|t| t.id == term_id) {
                    self.render_terminal_tab(idx, window, cx)
                } else {
                    div().into_any_element()
                }
            }
            Some(TabKind::Sftp(view)) => div()
                .v_flex()
                .flex_1()
                .w_full()
                .min_h_0()
                .child(view)
                .into_any_element(),
            Some(TabKind::Settings) => self.render_settings_page(window, cx),
            None => div().into_any_element(),
        }
    }

    // ------------------------------------------------------------ 欢迎页

    fn render_welcome(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let dark = theme.is_dark();
        let recents = self.recents.clone();
        let quick = self.quick_connect.clone();

        // Hero
        let hero = div()
            .h_flex()
            .items_center()
            .gap(px(20.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(68.))
                    .rounded(px(20.))
                    .bg(theme.primary)
                    .shadow(soft_shadow(dark))
                    .child(icon(IconName::Flower2, 36., theme.primary_foreground)),
            )
            .child(
                div()
                    .v_flex()
                    .gap(px(8.))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(pill(welcome::BADGE, theme.accent, theme.accent_foreground))
                            .child(pill("GPUI + Rust", theme.muted, theme.muted_foreground)),
                    )
                    .child(
                        div()
                            .text_size(px(36.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child(strings::APP_NAME),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .text_color(theme.muted_foreground)
                            .max_w(px(600.))
                            .child(welcome::SUBTITLE),
                    ),
            );

        // 快速连接卡片
        let quick_card = div()
            .v_flex()
            .gap_3()
            .p(px(18.))
            .rounded(px(16.))
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .shadow(card_shadow(dark))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(icon(IconName::Zap, 15., theme.primary))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(welcome::QUICK_CONNECT_LABEL),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child("user@host[:port]"),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .h(px(44.))
                            .px(px(12.))
                            .rounded(px(11.))
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.input)
                            .child(icon(IconName::SquareTerminal, 17., theme.muted_foreground))
                            .child(
                                div().flex_1().min_w_0().h(px(36.)).child(
                                    Input::new(&quick)
                                        .appearance(false)
                                        .bordered(false)
                                        .cleanable(true),
                                ),
                            ),
                    )
                    .child(
                        Button::new("welcome-connect")
                            .primary()
                            .icon(IconName::ArrowRight)
                            .label(welcome::CONNECT)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let raw = this.quick_connect.read(cx).value().to_string();
                                this.connect_quick(&raw, window, cx);
                            })),
                    ),
            )
            .child(div().h_flex().items_center().gap_2().child(hint_text(
                "Ctrl+P 聚焦快速连接 · 输入后按回车即可建立会话",
                cx,
            )));

        // 操作按钮
        let actions = div()
            .h_flex()
            .items_center()
            .gap_2()
            .child(
                Button::new("welcome-new-host")
                    .primary()
                    .icon(IconName::Plus)
                    .label(welcome::NEW_HOST)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_host_dialog(None, window, cx)),
                    ),
            )
            .child(
                Button::new("welcome-open-sftp")
                    .outline()
                    .icon(IconName::FolderSync)
                    .label(welcome::OPEN_SFTP)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_sftp_for_current(window, cx)),
                    ),
            )
            .child(
                Button::new("welcome-open-settings")
                    .ghost()
                    .icon(IconName::Settings)
                    .label(strings::tabs::SETTINGS)
                    .on_click(cx.listener(|this, _, _, cx| this.open_settings_tab(cx))),
            );

        // 最近连接
        let now = now_ms();
        let recent_cards: Vec<AnyElement> = recents
            .iter()
            .take(6)
            .map(|recent| {
                let recent_click = recent.clone();
                let recent_host_id = recent.host_id.clone();
                let label = recent.label.clone();
                let target = recent.target();
                let when = relative_time(recent.last_connected_at, now);
                let hover_border = theme.primary;
                let hover_bg = theme.muted;
                let card_shadow_v = card_shadow(dark);
                div()
                    .id(format!("recent-{target}"))
                    .v_flex()
                    .gap_2()
                    .w(px(276.))
                    .p(px(14.))
                    .rounded(px(13.))
                    .bg(theme.popover)
                    .border_1()
                    .border_color(theme.border)
                    .shadow(card_shadow_v)
                    .cursor_pointer()
                    .hover(move |s| s.border_color(hover_border).bg(hover_bg))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(30.))
                                    .rounded(px(9.))
                                    .bg(theme.accent)
                                    .child(icon(IconName::Server, 15., theme.accent_foreground)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(truncate_chars(&label, 18)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(theme.muted_foreground)
                                    .child(when),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(truncate_chars(&target, 32)),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap(px(5.))
                            .text_size(px(11.))
                            .text_color(theme.primary)
                            .font_weight(FontWeight::MEDIUM)
                            .child(icon(
                                if recent_host_id.is_some() {
                                    IconName::LockKeyhole
                                } else {
                                    IconName::Zap
                                },
                                11.,
                                theme.primary,
                            ))
                            .child(if recent_host_id.is_some() {
                                "已保存主机 · 点击连接"
                            } else {
                                "快速连接 · 点击再次打开"
                            }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.connect_recent(&recent_click, window, cx);
                    }))
                    .into_any_element()
            })
            .collect();

        let recents_section = div()
            .v_flex()
            .gap_3()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(welcome::RECENT_TITLE),
                    )
                    .child(div().flex_1())
                    .when(!recents.is_empty(), |s| {
                        s.child(
                            Button::new("welcome-clear-recents")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Eraser)
                                .label(welcome::RECENT_CLEAR)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_confirm(
                                        "清空最近连接",
                                        "确定要清空最近连接记录吗？",
                                        Some("已保存的主机与凭据不受影响。".into()),
                                        "清空",
                                        false,
                                        crate::dialogs_extra::ConfirmAction::ClearRecents,
                                        cx,
                                    );
                                })),
                        )
                    }),
            )
            .child(if recent_cards.is_empty() {
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .p(px(16.))
                    .rounded(px(12.))
                    .border_1()
                    .border_dashed()
                    .border_color(theme.border)
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(icon(IconName::Clock, 15., theme.muted_foreground))
                    .child(welcome::RECENT_EMPTY)
                    .into_any_element()
            } else {
                div()
                    .h_flex()
                    .flex_wrap()
                    .gap_3()
                    .children(recent_cards)
                    .into_any_element()
            });

        // 功能亮点
        let feature = |icon_name: IconName, title: &'static str, desc: &'static str| {
            div()
                .v_flex()
                .gap_2()
                .flex_1()
                .min_w(px(220.))
                .p(px(14.))
                .rounded(px(13.))
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(30.))
                        .rounded(px(9.))
                        .bg(theme.accent)
                        .child(icon(icon_name, 15., theme.accent_foreground)),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.muted_foreground)
                        .child(desc),
                )
        };

        let features = div()
            .h_flex()
            .flex_wrap()
            .gap_3()
            .child(feature(
                IconName::ShieldCheck,
                welcome::FEATURE_VAULT_TITLE,
                welcome::FEATURE_VAULT_DESC,
            ))
            .child(feature(
                IconName::FolderSync,
                welcome::FEATURE_SFTP_TITLE,
                welcome::FEATURE_SFTP_DESC,
            ))
            .child(feature(
                IconName::Terminal,
                welcome::FEATURE_TERM_TITLE,
                welcome::FEATURE_TERM_DESC,
            ));

        let _ = window;

        div()
            .id("welcome-scroll")
            .v_flex()
            .flex_1()
            .min_h_0()
            .size_full()
            .overflow_y_scroll()
            .bg(theme.background)
            .child(
                div()
                    .v_flex()
                    .gap(px(22.))
                    .w_full()
                    .max_w(px(920.))
                    .mx_auto()
                    .px(px(32.))
                    .py(px(34.))
                    .child(hero)
                    .child(quick_card)
                    .child(actions)
                    .child(recents_section)
                    .child(features)
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.muted_foreground)
                            .text_center()
                            .child(welcome::QUICK_HINTS),
                    ),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------ 设置页

    fn render_settings_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let dark = theme.is_dark();
        let _ = window;
        let settings = self.settings.clone();
        let vault_info = self.vault_info.clone();

        // 外观：主题选择卡
        let theme_cards: Vec<AnyElement> = crate::theme::ThemeKind::ALL
            .iter()
            .map(|kind| {
                let kind = *kind;
                let selected = settings.theme == kind;
                let (preview_bg, preview_side, preview_primary, preview_surface) = match kind {
                    crate::theme::ThemeKind::LavenderLight => (
                        crate::theme::hex(0xFAF8FF),
                        crate::theme::hex(0xF3EFFF),
                        crate::theme::hex(0x6D4AFF),
                        crate::theme::hex(0xFFFFFF),
                    ),
                    crate::theme::ThemeKind::LavenderDark => (
                        crate::theme::hex(0x17131F),
                        crate::theme::hex(0x201A2B),
                        crate::theme::hex(0x9B7DFF),
                        crate::theme::hex(0x2F2646),
                    ),
                    crate::theme::ThemeKind::System => {
                        if dark {
                            (
                                crate::theme::hex(0x17131F),
                                crate::theme::hex(0x201A2B),
                                crate::theme::hex(0x9B7DFF),
                                crate::theme::hex(0x2F2646),
                            )
                        } else {
                            (
                                crate::theme::hex(0xFAF8FF),
                                crate::theme::hex(0xF3EFFF),
                                crate::theme::hex(0x6D4AFF),
                                crate::theme::hex(0xFFFFFF),
                            )
                        }
                    }
                };
                div()
                    .id(format!("theme-card-{}", kind.label()))
                    .v_flex()
                    .gap_2()
                    .flex_1()
                    .min_w(px(190.))
                    .p(px(10.))
                    .rounded(px(12.))
                    .bg(if selected {
                        theme.accent.opacity(0.65)
                    } else {
                        theme.popover
                    })
                    .border_1()
                    .border_color(if selected {
                        theme.primary
                    } else {
                        theme.border
                    })
                    .cursor_pointer()
                    .hover({
                        let hover_border = theme.primary.opacity(0.6);
                        move |s| s.border_color(hover_border)
                    })
                    .child(
                        div()
                            .h_flex()
                            .gap(px(6.))
                            .h(px(56.))
                            .p(px(6.))
                            .rounded(px(8.))
                            .bg(preview_bg)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .v_flex()
                                    .gap(px(4.))
                                    .w(px(34.))
                                    .h_full()
                                    .p(px(4.))
                                    .rounded(px(5.))
                                    .bg(preview_side)
                                    .child(
                                        div()
                                            .h(px(5.))
                                            .w_full()
                                            .rounded(px(2.))
                                            .bg(preview_primary),
                                    )
                                    .child(
                                        div()
                                            .h(px(4.))
                                            .w(px(16.))
                                            .rounded(px(2.))
                                            .bg(preview_primary.opacity(0.4)),
                                    )
                                    .child(
                                        div()
                                            .h(px(4.))
                                            .w(px(20.))
                                            .rounded(px(2.))
                                            .bg(preview_primary.opacity(0.4)),
                                    ),
                            )
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .h(px(8.))
                                            .w(px(44.))
                                            .rounded(px(2.))
                                            .bg(preview_primary),
                                    )
                                    .child(
                                        div()
                                            .h_flex()
                                            .gap(px(4.))
                                            .flex_1()
                                            .mt(px(2.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .rounded(px(4.))
                                                    .bg(preview_surface)
                                                    .border_1()
                                                    .border_color(theme.border),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .rounded(px(4.))
                                                    .bg(preview_surface)
                                                    .border_1()
                                                    .border_color(theme.border),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(kind.label()),
                            )
                            .when(selected, |s| {
                                s.child(icon(IconName::CircleCheck, 15., theme.primary))
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(kind.subtitle()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_theme(kind, cx);
                    }))
                    .into_any_element()
            })
            .collect();

        let stepper = |label: &'static str,
                       value: String,
                       desc: &'static str,
                       minus_id: &'static str,
                       plus_id: &'static str,
                       on_minus: &'static str,
                       on_plus: &'static str,
                       cx: &mut Context<Self>| {
            let _ = (on_minus, on_plus);
            div()
                .h_flex()
                .items_center()
                .gap_4()
                .py(px(10.))
                .child(
                    div()
                        .v_flex()
                        .gap(px(2.))
                        .flex_1()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(label),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme.muted_foreground)
                                .child(desc),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1()
                        .p(px(3.))
                        .rounded(px(9.))
                        .bg(theme.muted)
                        .child(
                            plain_icon_button(minus_id, IconName::Minus, 13., theme.foreground)
                                .size(px(26.))
                                .hover({
                                    let hover_bg = theme.accent;
                                    move |s| s.bg(hover_bg)
                                })
                                .on_click(cx.listener(move |this, _, _, cx| match minus_id {
                                    "set-ui-minus" => this.change_ui_font_size(-1., cx),
                                    "set-term-minus" => this.change_terminal_font_size(-1., cx),
                                    _ => this.change_sftp_parallel(-1, cx),
                                })),
                        )
                        .child(
                            div()
                                .w(px(46.))
                                .text_center()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(value),
                        )
                        .child(
                            plain_icon_button(plus_id, IconName::Plus, 13., theme.foreground)
                                .size(px(26.))
                                .hover({
                                    let hover_bg = theme.accent;
                                    move |s| s.bg(hover_bg)
                                })
                                .on_click(cx.listener(move |this, _, _, cx| match plus_id {
                                    "set-ui-plus" => this.change_ui_font_size(1., cx),
                                    "set-term-plus" => this.change_terminal_font_size(1., cx),
                                    _ => this.change_sftp_parallel(1, cx),
                                })),
                        ),
                )
        };

        let ui_font_row = stepper(
            S::UI_FONT_SIZE,
            format!("{:.0} px", settings.ui_font_size),
            "影响整个界面（侧栏、标签与对话框）的基础字号。",
            "set-ui-minus",
            "set-ui-plus",
            "",
            "",
            cx,
        );
        let term_font_row = stepper(
            S::TERMINAL_FONT_SIZE,
            format!("{:.0} px", settings.terminal_font_size),
            "终端区域等宽字体的显示大小。",
            "set-term-minus",
            "set-term-plus",
            "",
            "",
            cx,
        );
        let parallel_row = stepper(
            S::SFTP_PARALLEL,
            format!("{}", settings.sftp_parallel),
            S::SFTP_PARALLEL_DESC,
            "set-sftp-minus",
            "set-sftp-plus",
            "",
            "",
            cx,
        );

        let appearance_card = card_style(cx)
            .v_flex()
            .gap_4()
            .p(px(18.))
            .child(section_heading("外观", IconName::Palette, cx))
            .child(div().h_flex().flex_wrap().gap_3().children(theme_cards))
            .child(divider(cx))
            .child(ui_font_row)
            .child(divider(cx))
            .child(term_font_row)
            .child(divider(cx))
            .child(
                div()
                    .h_flex()
                    .items_start()
                    .gap_4()
                    .py(px(8.))
                    .child(
                        div()
                            .v_flex()
                            .gap(px(2.))
                            .w(px(220.))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(S::TERMINAL_FONT_FAMILY),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme.muted_foreground)
                                    .child("保存设置后应用于终端与等宽文本。"),
                            ),
                    )
                    .child(div().flex_1().min_w_0().child(search_box(
                        &self.settings_font_family,
                        IconName::Type,
                        cx,
                    ))),
            );

        let transfer_card = card_style(cx)
            .v_flex()
            .gap_2()
            .p(px(18.))
            .child(section_heading(S::TRANSFER, IconName::ArrowDownUp, cx))
            .child(parallel_row)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(9.))
                    .bg(theme.muted.opacity(0.6))
                    .child(icon(IconName::Info, 13., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.muted_foreground)
                            .child("分块流水线 32 KiB × 16 在途请求，≥100 KiB 文件支持 .filepart 断点续传；并行数会传给 SFTP 传输引擎（接入 lilac-sftp 后生效）。"),
                    ),
            );

        // 应用代理
        let proxy_kind = settings.proxy_kind;
        let proxy_bar = div()
            .h_flex()
            .gap(px(2.))
            .p(px(3.))
            .rounded(px(10.))
            .bg(theme.muted)
            .w_full()
            .child(
                segment_pill(
                    "set-proxy-direct",
                    S::PROXY_DIRECT,
                    proxy_kind == AppProxyKind::Direct,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_settings_proxy_kind(AppProxyKind::Direct, cx)
                })),
            )
            .child(
                segment_pill(
                    "set-proxy-system",
                    S::PROXY_SYSTEM,
                    proxy_kind == AppProxyKind::System,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_settings_proxy_kind(AppProxyKind::System, cx)
                })),
            )
            .child(
                segment_pill(
                    "set-proxy-socks",
                    "SOCKS5",
                    proxy_kind == AppProxyKind::Socks5,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_settings_proxy_kind(AppProxyKind::Socks5, cx)
                })),
            )
            .child(
                segment_pill(
                    "set-proxy-http",
                    "HTTP",
                    proxy_kind == AppProxyKind::Http,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_settings_proxy_kind(AppProxyKind::Http, cx)
                })),
            );

        let proxy_manual = matches!(proxy_kind, AppProxyKind::Socks5 | AppProxyKind::Http);
        let proxy_card = card_style(cx)
            .v_flex()
            .gap_3()
            .p(px(18.))
            .child(section_heading(S::PROXY, IconName::Globe, cx))
            .child(proxy_bar)
            .child(hint_text(S::PROXY_DESC, cx))
            .when(proxy_manual, |s| {
                s.child(
                    div()
                        .h_flex()
                        .gap_3()
                        .items_start()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .v_flex()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .child(S::PROXY_HOST),
                                )
                                .child(search_box(&self.settings_proxy_host, IconName::Globe, cx)),
                        )
                        .child(
                            div()
                                .w(px(96.))
                                .v_flex()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .child(S::PROXY_PORT),
                                )
                                .child(
                                    div()
                                        .h(px(34.))
                                        .child(Input::new(&self.settings_proxy_port).small()),
                                ),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .gap_3()
                        .items_start()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .v_flex()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .child(S::PROXY_USERNAME),
                                )
                                .child(search_box(
                                    &self.settings_proxy_username,
                                    IconName::User,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .v_flex()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .child(S::PROXY_PASSWORD),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_2()
                                        .h(px(34.))
                                        .px(px(10.))
                                        .rounded(px(9.))
                                        .bg(theme.popover)
                                        .border_1()
                                        .border_color(theme.border)
                                        .child(
                                            div().flex_1().min_w_0().h(px(30.)).child(
                                                Input::new(&self.settings_proxy_password)
                                                    .appearance(false)
                                                    .bordered(false)
                                                    .cleanable(false)
                                                    .mask_toggle()
                                                    .small(),
                                            ),
                                        ),
                                ),
                        ),
                )
            });

        // 导入
        let import_buttons = [
            (
                ImportSourceUi::Putty,
                S::IMPORT_PUTTY,
                IconName::Import,
                "imp-btn-putty",
            ),
            (
                ImportSourceUi::WinScp,
                S::IMPORT_WINSCP,
                IconName::Import,
                "imp-btn-winscp",
            ),
            (
                ImportSourceUi::OpenSsh,
                S::IMPORT_OPENSSH,
                IconName::FileCode,
                "imp-btn-openssh",
            ),
            (
                ImportSourceUi::KnownHosts,
                S::IMPORT_KNOWN_HOSTS,
                IconName::ShieldCheck,
                "imp-btn-known",
            ),
        ];
        let import_row =
            div()
                .h_flex()
                .flex_wrap()
                .gap_2()
                .w_full()
                .children(
                    import_buttons
                        .into_iter()
                        .map(|(source, label, icon_name, id)| {
                            Button::new(id)
                                .small()
                                .outline()
                                .icon(icon_name)
                                .label(label)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_import_dialog(source, window, cx);
                                }))
                        }),
                );
        let import_card = card_style(cx)
            .v_flex()
            .gap_3()
            .p(px(18.))
            .child(section_heading(S::IMPORT, IconName::Import, cx))
            .child(hint_text(S::IMPORT_DESC, cx))
            .child(import_row);

        // 数据与安全
        let data_dir = self.data_dir.display().to_string();
        let data_dir_copy = data_dir.clone();
        let master_on = vault_info.has_master_password;
        let data_card = card_style(cx)
            .v_flex()
            .gap_4()
            .p(px(18.))
            .child(section_heading(S::DATA, IconName::Database, cx))
            .child(
                div()
                    .v_flex()
                    .gap(px(5.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(S::DATA_DIR),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .px(px(10.))
                            .h(px(34.))
                            .rounded(px(9.))
                            .bg(theme.muted)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.5))
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(data_dir),
                            )
                            .child(
                                Button::new("settings-copy-datadir")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Copy)
                                    .label(S::COPY_PATH)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.copy_text(data_dir_copy.clone(), cx);
                                    })),
                            ),
                    )
                    .child(hint_text(
                        "可通过环境变量 LILAC_DATA_DIR 覆盖数据目录。",
                        cx,
                    )),
            )
            .child(divider(cx))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(34.))
                            .rounded(px(9.))
                            .bg(if master_on {
                                theme.success.opacity(0.14)
                            } else {
                                theme.muted
                            })
                            .child(icon(
                                if master_on {
                                    IconName::ShieldCheck
                                } else {
                                    IconName::Shield
                                },
                                17.,
                                if master_on {
                                    theme.success
                                } else {
                                    theme.muted_foreground
                                },
                            )),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap(px(2.))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(U::SECURITY_TITLE),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{} · {}",
                                        if master_on {
                                            U::MASTER_ON
                                        } else {
                                            U::MASTER_OFF
                                        },
                                        if vault_info.locked {
                                            "当前已锁定"
                                        } else {
                                            "当前已解锁"
                                        }
                                    )),
                            ),
                    )
                    .child(
                        Button::new("settings-master-toggle")
                            .small()
                            .outline()
                            .icon(if master_on {
                                IconName::LockOpen
                            } else {
                                IconName::LockKeyhole
                            })
                            .label(if master_on {
                                U::DISABLE_MASTER
                            } else {
                                U::ENABLE_MASTER
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_master_password_dialog(
                                    if master_on {
                                        crate::dialogs_extra::MasterMode::Disable
                                    } else {
                                        crate::dialogs_extra::MasterMode::Enable
                                    },
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme.muted_foreground)
                    .child(U::SECURITY_DESC),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("settings-lock-now")
                            .small()
                            .outline()
                            .icon(IconName::Lock)
                            .label(U::LOCK_NOW)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.request_lock_vault(window, cx)
                            })),
                    )
                    .when(vault_info.mock, |s| {
                        s.child(pill(
                            "演示模式适配器（JSON）",
                            theme.accent,
                            theme.accent_foreground,
                        ))
                    }),
            );

        let about = div()
            .text_size(px(11.5))
            .text_color(theme.muted_foreground)
            .text_center()
            .child(format!(
                "Lilac {} · GPUI 0.3 + Rust · 主题 Lavender Light / Dark · 数据目录 {}",
                strings::APP_VERSION,
                self.data_dir.display()
            ));

        div()
            .v_flex()
            .size_full()
            .min_h_0()
            .bg(theme.background)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_3()
                    .px(px(28.))
                    .py(px(16.))
                    .flex_shrink_0()
                    .bg(theme.background)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .v_flex()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(20.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child(S::TITLE),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.muted_foreground)
                                    .child(S::SUBTITLE),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("settings-reset")
                            .small()
                            .ghost()
                            .icon(IconName::RotateCcw)
                            .label(S::RESET)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.reset_settings(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("settings-save")
                            .small()
                            .primary()
                            .icon(IconName::Check)
                            .label(S::SAVE)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_settings_form(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("settings-scroll")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(28.))
                    .py(px(20.))
                    .child(
                        div()
                            .v_flex()
                            .gap(px(16.))
                            .w_full()
                            .max_w(px(880.))
                            .mx_auto()
                            .pb(px(24.))
                            .child(appearance_card)
                            .child(transfer_card)
                            .child(proxy_card)
                            .child(import_card)
                            .child(data_card)
                            .child(about),
                    ),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------ 状态栏

    fn render_status_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let locked = self.store.is_locked();
        let active = self.tabs.get(self.active_tab).map(|t| t.kind.clone());
        let terminal_info: Option<(
            String,
            String,
            Option<u32>,
            u16,
            u16,
            String,
            crate::terminal_pane::TerminalStatus,
        )> = match active {
            Some(TabKind::Terminal(ref term_id)) => {
                self.terminals.iter().find(|t| &t.id == term_id).map(|t| {
                    (
                        t.title.clone(),
                        format!("{}@{}:{}", t.username, t.address, t.port),
                        t.latency_ms,
                        t.cols,
                        t.rows,
                        t.encoding.clone(),
                        t.status.clone(),
                    )
                })
            }
            _ => None,
        };
        let sftp_latency: Option<u32> = match active {
            Some(TabKind::Sftp(ref view)) => view.read(cx).latency_ms,
            _ => None,
        };
        let sftp_info: Option<String> = match active {
            Some(TabKind::Sftp(view)) => {
                let v = view.read(cx);
                Some(format!(
                    "SFTP · {}@{}:{}",
                    if v.username.is_empty() {
                        "user"
                    } else {
                        &v.username
                    },
                    v.address,
                    v.port
                ))
            }
            _ => None,
        };

        let (state_color, state_text) = if locked {
            (theme.warning, "保险库已锁定".to_string())
        } else if let Some((title, target, _, _, _, _, tstatus)) = &terminal_info {
            use crate::terminal_pane::TerminalStatus;
            match tstatus {
                TerminalStatus::Connected => {
                    (theme.success, format!("已连接 · {title}（{target}）"))
                }
                TerminalStatus::Connecting | TerminalStatus::Authenticating => {
                    (theme.warning, format!("{} · {title}", tstatus.label()))
                }
                TerminalStatus::Failed(message) => {
                    (theme.danger, format!("连接失败 · {title}（{message}）"))
                }
                TerminalStatus::Closed => (theme.muted_foreground, format!("连接已断开 · {title}")),
                TerminalStatus::Disconnected => {
                    (theme.muted_foreground, format!("未连接 · {title}"))
                }
            }
        } else if let Some(line) = &sftp_info {
            (theme.primary, format!("{line} · 真实 SFTP"))
        } else {
            (theme.muted_foreground, status::READY.to_string())
        };

        let latency_text = terminal_info
            .as_ref()
            .and_then(|(_, _, latency, _, _, _, _)| *latency)
            .or(sftp_latency)
            .map(|ms| format!("延迟 {ms} ms"))
            .unwrap_or_else(|| "延迟 —".into());
        let size_text = terminal_info
            .as_ref()
            .map(|(_, _, _, cols, rows, _, _)| format!("{cols}×{rows}"))
            .unwrap_or_else(|| "—".into());
        let encoding_text = terminal_info
            .as_ref()
            .map(|(_, _, _, _, _, enc, _)| enc.clone())
            .unwrap_or_else(|| "—".into());

        let sep = || div().w(px(1.)).h(px(12.)).bg(theme.border);

        let locked_for_click = locked;
        div()
            .h_flex()
            .items_center()
            .gap_3()
            .h(px(28.))
            .px(px(14.))
            .flex_shrink_0()
            .bg(theme.popover)
            .border_t_1()
            .border_color(theme.border)
            .text_size(px(11.))
            .text_color(theme.muted_foreground)
            .child(dot(state_color, 7.))
            .child(
                div()
                    .max_w(px(380.))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_color(theme.foreground.opacity(0.85))
                    .child(state_text),
            )
            .child(sep())
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(4.))
                    .child(icon(IconName::Activity, 11., theme.muted_foreground))
                    .child(latency_text),
            )
            .child(sep())
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(4.))
                    .child(icon(IconName::SquareTerminal, 11., theme.muted_foreground))
                    .child(size_text),
            )
            .child(sep())
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(4.))
                    .child(icon(IconName::Languages, 11., theme.muted_foreground))
                    .child(encoding_text),
            )
            .child(div().flex_1())
            .when(self.store.is_mock(), |s| {
                s.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap(px(5.))
                        .child(dot(theme.primary, 6.))
                        .child("演示模式 · 等待接入真实后端"),
                )
                .child(sep())
            })
            .child(
                div()
                    .id("status-vault")
                    .h_flex()
                    .items_center()
                    .gap(px(5.))
                    .cursor_pointer()
                    .child(icon(
                        if locked {
                            IconName::Lock
                        } else {
                            IconName::LockOpen
                        },
                        11.,
                        if locked { theme.warning } else { theme.success },
                    ))
                    .child(if locked {
                        sidebar::VAULT_LOCKED
                    } else {
                        sidebar::VAULT_UNLOCKED
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if locked_for_click {
                            let input = this.unlock_password.clone();
                            this.focus_entity_input(&input, window, cx);
                        } else {
                            this.request_lock_vault(window, cx);
                        }
                    })),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------ 浮层：标签页 "+" 菜单

    fn render_tab_menu(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.tab_menu_open || self.store.is_locked() || self.dialog.is_some() {
            return None;
        }
        let theme = cx.theme().clone();

        let item = |id: &'static str,
                    icon_name: IconName,
                    label: &'static str,
                    hint: &'static str,
                    _cx: &App| {
            let fg = theme.foreground;
            let muted = theme.muted_foreground;
            let hover_bg = theme.accent;
            div()
                .id(id)
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(34.))
                .px(px(10.))
                .rounded(px(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .child(icon(icon_name, 14., fg))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(12.5))
                        .text_color(fg)
                        .child(label),
                )
                .child(div().text_size(px(10.5)).text_color(muted).child(hint))
        };
        let _ = cx;

        Some(
            div()
                .id("tab-menu-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.tab_menu_open = false;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .id("tab-menu")
                        .absolute()
                        .top(px(92.))
                        .right(px(16.))
                        .w(px(236.))
                        .p(px(6.))
                        .v_flex()
                        .gap(px(2.))
                        .bg(theme.popover)
                        .rounded(px(12.))
                        .border_1()
                        .border_color(theme.border)
                        .shadow(soft_shadow(theme.is_dark()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            item(
                                "tab-menu-new-host",
                                IconName::Server,
                                "新建主机…",
                                "Ctrl+Shift+N",
                                cx,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.tab_menu_open = false;
                                    this.open_host_dialog(None, window, cx);
                                },
                            )),
                        )
                        .child(
                            item(
                                "tab-menu-sftp",
                                IconName::FolderSync,
                                "打开 SFTP",
                                "Ctrl+Shift+S",
                                cx,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.tab_menu_open = false;
                                    this.open_sftp_for_current(window, cx);
                                },
                            )),
                        )
                        .child(
                            item("tab-menu-cred", IconName::KeyRound, "新建凭据…", "", cx)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.tab_menu_open = false;
                                    this.open_credential_dialog(None, window, cx);
                                })),
                        )
                        .child(
                            item("tab-menu-settings", IconName::Settings, "设置", "", cx).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.open_settings_tab(cx);
                                }),
                            ),
                        )
                        .child(div().h(px(1.)).bg(theme.border).my(px(4.)))
                        .child(
                            item("tab-menu-quick", IconName::Zap, "快速连接", "Ctrl+P", cx)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.tab_menu_open = false;
                                    this.focus_quick_connect(window, cx);
                                })),
                        )
                        .child(
                            item(
                                "tab-menu-close",
                                IconName::X,
                                "关闭当前标签页",
                                "Ctrl+Shift+W",
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.tab_menu_open = false;
                                this.close_active_tab(cx);
                            })),
                        ),
                )
                .into_any_element(),
        )
    }

    // ------------------------------------------------------------ 浮层：主机右键菜单

    fn render_context_menu(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.context_menu.clone()?;
        if self.dialog.is_some() || self.store.is_locked() {
            return None;
        }
        let theme = cx.theme().clone();
        let host = self.hosts.iter().find(|h| h.id == menu.host_id).cloned()?;
        let host_id = host.id.clone();
        let host_edit = host.clone();
        let host_name = host.display_name();
        let host_target = host.user_at_address();
        let host_copy = host_target.clone();
        let x = menu.position.x;
        let y = menu.position.y;

        Some(
            div()
                .id("ctx-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .id("host-context-menu")
                        .absolute()
                        .left(x)
                        .top(y)
                        .w(px(224.))
                        .v_flex()
                        .gap(px(1.))
                        .p(px(6.))
                        .bg(theme.popover)
                        .rounded(px(12.))
                        .border_1()
                        .border_color(theme.border)
                        .shadow(soft_shadow(theme.is_dark()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .v_flex()
                                .gap(px(1.))
                                .px(px(9.))
                                .pt(px(6.))
                                .pb(px(7.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(host_name),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(theme.muted_foreground)
                                        .child(host_target),
                                ),
                        )
                        .child(div().h(px(1.)).bg(theme.border).my(px(3.)))
                        .child(
                            context_item(
                                "ctx-connect",
                                sidebar::CTX_CONNECT,
                                IconName::Plug,
                                false,
                                Some("Enter"),
                                cx,
                            )
                            .on_click(cx.listener({
                                let host_id = host_id.clone();
                                move |this, _, window, cx| {
                                    this.context_menu = None;
                                    this.connect_host(&host_id, window, cx);
                                }
                            })),
                        )
                        .child(
                            context_item(
                                "ctx-sftp",
                                sidebar::CTX_OPEN_SFTP,
                                IconName::FolderSync,
                                false,
                                Some("Ctrl+Shift+S"),
                                cx,
                            )
                            .on_click(cx.listener({
                                let host_id = host_id.clone();
                                move |this, _, window, cx| {
                                    this.context_menu = None;
                                    this.open_sftp_tab(Some(host_id.clone()), None, window, cx);
                                }
                            })),
                        )
                        .child(div().h(px(1.)).bg(theme.border).my(px(3.)))
                        .child(
                            context_item(
                                "ctx-edit",
                                sidebar::CTX_EDIT,
                                IconName::Pencil,
                                false,
                                None,
                                cx,
                            )
                            .on_click(cx.listener({
                                let host_edit = host_edit.clone();
                                move |this, _, window, cx| {
                                    this.context_menu = None;
                                    this.open_host_dialog(Some(&host_edit), window, cx);
                                }
                            })),
                        )
                        .child(
                            context_item(
                                "ctx-duplicate",
                                sidebar::CTX_DUPLICATE,
                                IconName::Copy,
                                false,
                                None,
                                cx,
                            )
                            .on_click(cx.listener({
                                let host_id = host_id.clone();
                                move |this, _, _, cx| {
                                    this.context_menu = None;
                                    this.duplicate_host(&host_id, cx);
                                }
                            })),
                        )
                        .child(
                            context_item(
                                "ctx-copy",
                                sidebar::CTX_COPY_ADDRESS,
                                IconName::Link,
                                false,
                                None,
                                cx,
                            )
                            .on_click(cx.listener({
                                let host_copy = host_copy.clone();
                                move |this, _, _, cx| {
                                    this.context_menu = None;
                                    let text = host_copy.clone();
                                    this.copy_text(text, cx);
                                }
                            })),
                        )
                        .child(div().h(px(1.)).bg(theme.border).my(px(3.)))
                        .child(
                            context_item(
                                "ctx-delete",
                                sidebar::CTX_DELETE,
                                IconName::Trash,
                                true,
                                None,
                                cx,
                            )
                            .on_click(cx.listener({
                                let host_id = host_id.clone();
                                move |this, _, _, cx| {
                                    this.context_menu = None;
                                    this.request_delete_host(&host_id, cx);
                                }
                            })),
                        ),
                )
                .into_any_element(),
        )
    }

    // ------------------------------------------------------------ 浮层：Toast

    fn render_toasts(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.toasts.is_empty() {
            return None;
        }
        let theme = cx.theme().clone();
        let toasts: Vec<Toast> = self.toasts.clone();

        let cards: Vec<AnyElement> = toasts
            .into_iter()
            .map(|toast| {
                let (icon_name, color) = match toast.kind {
                    ToastKind::Info => (IconName::Info, theme.primary),
                    ToastKind::Success => (IconName::CircleCheck, theme.success),
                    ToastKind::Warning => (IconName::TriangleAlert, theme.warning),
                    ToastKind::Error => (IconName::CircleAlert, theme.danger),
                };
                let id = toast.id;
                let border_color = theme.border;
                div()
                    .id(("toast", id as usize))
                    // 拦截命中测试，避免点击 Toast（尤其关闭按钮）时穿透到下层工具栏按钮。
                    .occlude()
                    .h_flex()
                    .items_start()
                    .gap_3()
                    .w(px(340.))
                    .p(px(12.))
                    .rounded(px(12.))
                    .bg(theme.popover)
                    .border_1()
                    .border_color(border_color)
                    .shadow(soft_shadow(theme.is_dark()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .size(px(28.))
                            .rounded(px(8.))
                            .bg(color.opacity(0.14))
                            .child(icon(icon_name, 15., color)),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap(px(2.))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(toast.title),
                            )
                            .when(!toast.message.is_empty(), |s| {
                                s.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme.muted_foreground)
                                        .child(toast.message),
                                )
                            }),
                    )
                    .child(
                        plain_icon_button(
                            ("toast-close", id as usize),
                            IconName::X,
                            12.,
                            theme.muted_foreground,
                        )
                        .size(px(22.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dismiss_toast(id, cx);
                        })),
                    )
                    .into_any_element()
            })
            .collect();

        Some(
            div()
                .id("toast-stack")
                .occlude()
                .absolute()
                // 放在右下角（状态栏上方），避开标题栏与 SFTP 顶部「同步浏览 / 传输备份」开关。
                .bottom(px(40.))
                .right(px(16.))
                .v_flex()
                .gap_2()
                .children(cards)
                .into_any_element(),
        )
    }
}

fn section_heading(title: &'static str, icon_name: IconName, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.))
                .rounded(px(8.))
                .bg(theme.accent)
                .child(icon(icon_name, 14., theme.accent_foreground)),
        )
        .child(
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title),
        )
}

fn divider(cx: &App) -> Div {
    div().h(px(1.)).w_full().bg(cx.theme().border)
}
