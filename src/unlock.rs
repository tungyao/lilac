//! 解锁 / 首次设置主密码界面。
//!
//! 三种全屏覆盖状态：
//! 1. 打开保险库失败（`init_error`）→ 展示错误与数据目录；
//! 2. 首次使用且无钥匙串保护（`needs_setup`）→ 要求设置主密码并进入；
//! 3. 已有主密码且当前锁定 → 输入主密码，或使用系统钥匙串解锁（可用时）。

use crate::app::LilacApp;
use crate::strings::unlock as U;
use crate::theme::soft_shadow;
use crate::widgets::{icon, icon_button};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

impl LilacApp {
    pub fn render_unlock_overlay(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let dark = theme.is_dark();
        let locked = self.store.is_locked();
        let init_error = self.store.init_error().map(|e| e.to_string());
        let needs_setup = self.store.needs_setup();
        let error = self.unlock_error.clone();
        let keychain = self.vault_info.keychain_available;
        let has_master = self.vault_info.has_master_password;
        let data_dir = self.data_dir.display().to_string();
        let password_input = self.unlock_password.clone();
        let confirm_input = self.unlock_confirm.clone();

        let brand_tile = div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(54.))
            .rounded(px(16.))
            .bg(theme.primary)
            .shadow(soft_shadow(dark))
            .child(icon(IconName::Flower2, 28., theme.primary_foreground));

        let (title, subtitle, icon_name) = if init_error.is_some() {
            (
                "无法打开保险库",
                "Lilac 无法读取本地保险库，请检查数据目录。",
                IconName::ShieldAlert,
            )
        } else if needs_setup {
            (U::SETUP_TITLE, U::SETUP_SUBTITLE, IconName::ShieldCheck)
        } else if locked && !has_master {
            (
                U::TITLE,
                if keychain {
                    "此保险库尚未设置主密码，请使用系统钥匙串解锁。"
                } else {
                    "此保险库尚未设置主密码，且当前系统钥匙串不可用。"
                },
                IconName::LockKeyhole,
            )
        } else {
            (U::TITLE, U::SUBTITLE, IconName::LockKeyhole)
        };

        let error_banner = |err: String, cx: &App| {
            let danger = cx.theme().danger;
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .px(px(12.))
                .py(px(9.))
                .rounded(px(9.))
                .bg(danger.opacity(0.1))
                .border_1()
                .border_color(danger.opacity(0.3))
                .text_size(px(12.))
                .text_color(danger)
                .child(icon(IconName::CircleAlert, 14., danger))
                .child(err)
        };

        let mut card = div()
            .v_flex()
            .gap_5()
            .w(px(430.))
            .p(px(30.))
            .bg(theme.popover)
            .rounded(px(20.))
            .border_1()
            .border_color(theme.border)
            .shadow(soft_shadow(dark))
            .child(
                div()
                    .v_flex()
                    .items_center()
                    .gap_3()
                    .child(brand_tile)
                    .child(
                        div()
                            .v_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(icon(icon_name, 17., theme.accent_foreground))
                                    .child(
                                        div()
                                            .text_size(px(20.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .child(title),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(theme.muted_foreground)
                                    .text_center()
                                    .child(subtitle),
                            ),
                    ),
            );

        if let Some(err) = init_error {
            card = card
                .child(
                    div()
                        .v_flex()
                        .gap_2()
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(10.))
                        .bg(theme.danger.opacity(0.08))
                        .border_1()
                        .border_color(theme.danger.opacity(0.25))
                        .text_size(px(12.))
                        .text_color(theme.danger)
                        .child(err),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .text_size(px(11.5))
                        .text_color(theme.muted_foreground)
                        .child(format!("数据目录：{data_dir}"))
                        .child("可检查目录权限或备份后移走损坏的 vault.db 再重新启动。"),
                );
        } else if needs_setup {
            card = card
                .child(
                    div()
                        .v_flex()
                        .gap_3()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .w_full()
                                .h(px(42.))
                                .px(px(12.))
                                .rounded(px(11.))
                                .bg(theme.background)
                                .border_1()
                                .border_color(theme.input)
                                .child(icon(IconName::LockKeyhole, 16., theme.muted_foreground))
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&password_input)
                                            .appearance(false)
                                            .bordered(false)
                                            .cleanable(false)
                                            .mask_toggle(),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .w_full()
                                .h(px(42.))
                                .px(px(12.))
                                .rounded(px(11.))
                                .bg(theme.background)
                                .border_1()
                                .border_color(theme.input)
                                .child(icon(IconName::ShieldCheck, 16., theme.muted_foreground))
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&confirm_input)
                                            .appearance(false)
                                            .bordered(false)
                                            .cleanable(false)
                                            .mask_toggle(),
                                    ),
                                ),
                        )
                        .when_some(error.clone(), |s, err| s.child(error_banner(err, cx)))
                        .child(
                            Button::new("setup-submit")
                                .primary()
                                .icon(IconName::ShieldCheck)
                                .label(U::SETUP_SAVE)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_initial_setup(window, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .items_start()
                        .gap_2()
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(10.))
                        .bg(theme.warning.opacity(0.09))
                        .child(icon(IconName::ShieldAlert, 14., theme.warning))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(px(11.5))
                                .text_color(theme.muted_foreground)
                                .child("首次使用需要设置主密码：Lilac 用 Argon2id 派生密钥并以 XChaCha20-Poly1305 逐字段加密保存你的密码与私钥。忘记主密码将无法恢复保险库中的秘密。"),
                        ),
                );
        } else if locked && !has_master {
            card = card
                .child(
                    div()
                        .v_flex()
                        .gap_3()
                        .when_some(error.clone(), |s, err| s.child(error_banner(err, cx)))
                        .when(keychain, |s| {
                            s.child(
                                Button::new("unlock-keychain")
                                    .primary()
                                    .icon(IconName::KeyRound)
                                    .label(U::KEYCHAIN)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.unlock_with_keychain(window, cx);
                                    })),
                            )
                        })
                        .when(!keychain, |s| {
                            s.child(
                                div()
                                    .h_flex()
                                    .items_start()
                                    .gap_2()
                                    .w_full()
                                    .px(px(12.))
                                    .py(px(9.))
                                    .rounded(px(9.))
                                    .bg(theme.danger.opacity(0.1))
                                    .border_1()
                                    .border_color(theme.danger.opacity(0.3))
                                    .text_size(px(12.))
                                    .text_color(theme.danger)
                                    .child(icon(IconName::CircleAlert, 14., theme.danger))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .whitespace_normal()
                                            .child("没有可用的解锁方式：请恢复系统钥匙串后重试，或从备份恢复保险库。"),
                                    ),
                            )
                        }),
                )
                .child(
                    div()
                        .h_flex()
                        .items_start()
                        .gap_2()
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(10.))
                        .bg(theme.warning.opacity(0.09))
                        .child(icon(IconName::ShieldAlert, 14., theme.warning))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(px(11.5))
                                .text_color(theme.muted_foreground)
                                .child("解锁后点击「锁定保险库」即可设置主密码并锁定。"),
                        ),
                );
        } else if locked {
            card = card
                .child(
                    div()
                        .v_flex()
                        .gap_3()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .w_full()
                                .h(px(42.))
                                .px(px(12.))
                                .rounded(px(11.))
                                .bg(theme.background)
                                .border_1()
                                .border_color(theme.input)
                                .child(icon(IconName::LockKeyhole, 16., theme.muted_foreground))
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&password_input)
                                            .appearance(false)
                                            .bordered(false)
                                            .cleanable(false)
                                            .mask_toggle(),
                                    ),
                                ),
                        )
                        .when_some(error.clone(), |s, err| s.child(error_banner(err, cx)))
                        .child(
                            Button::new("unlock-submit")
                                .primary()
                                .icon(IconName::LockOpen)
                                .label(U::UNLOCK)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_unlock(window, cx);
                                })),
                        )
                        .when(keychain && has_master, |s| {
                            s.child(
                                Button::new("unlock-keychain")
                                    .outline()
                                    .icon(IconName::KeyRound)
                                    .label(U::KEYCHAIN)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.unlock_with_keychain(window, cx);
                                    })),
                            )
                        }),
                )
                .child(
                    div()
                        .h_flex()
                        .items_start()
                        .gap_2()
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(10.))
                        .bg(theme.warning.opacity(0.09))
                        .child(icon(IconName::ShieldAlert, 14., theme.warning))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(px(11.5))
                                .text_color(theme.muted_foreground)
                                .child(U::NOTE),
                        ),
                );
        }

        // 背景装饰：柔和紫色光晕
        let glow_a = theme.primary.alpha(if dark { 0.16 } else { 0.10 });
        let glow_b = theme.accent.opacity(if dark { 0.5 } else { 0.85 });

        div()
            .id("unlock-overlay")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(theme.background)
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .top(px(-140.))
                    .left(px(-120.))
                    .size(px(420.))
                    .rounded(px(999.))
                    .bg(glow_a),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(-160.))
                    .right(px(-100.))
                    .size(px(460.))
                    .rounded(px(999.))
                    .bg(glow_b),
            )
            .child(
                div().absolute().top(px(16.)).right(px(18.)).child(
                    icon_button(
                        "unlock-theme-toggle",
                        if dark { IconName::Sun } else { IconName::Moon },
                        16.,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx))),
                ),
            )
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_5()
                    .child(card)
                    .child(
                        div()
                            .v_flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "Lilac {} · 本地加密保险库（Argon2id + XChaCha20-Poly1305）",
                                crate::strings::APP_VERSION
                            ))
                            .child(format!("数据目录：{data_dir}")),
                    ),
            )
            .into_any_element()
    }
}
