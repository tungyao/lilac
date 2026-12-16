//! 「同步记录」独立窗口：查看传输备份历史并恢复数据。
//!
//! 该实体由 `LilacApp` 创建并持有，在单独的 GPUI 窗口中渲染；用户操作通过
//! [`SyncRecordsViewEvent`] 通知主应用，由主应用执行本地恢复、调度远端恢复或
//! 删除记录，然后调用 [`SyncRecordsView::reload`] / [`SyncRecordsView::set_notice`]
//! 刷新本视图。

use crate::models::{format_size, format_timestamp};
use crate::sync_records::{
    self, SyncDirection, SyncIndex, SyncRecord, SyncRecordFile, backup_abs_path, total_stats,
};
use crate::theme::soft_shadow;
use crate::widgets::{icon, icon_button, pill};
use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;

/// 同步记录窗口向主应用发出的事件。
#[derive(Clone, Debug)]
pub enum SyncRecordsViewEvent {
    RestoreFile {
        record_id: String,
        file_index: usize,
    },
    RestoreRecord {
        record_id: String,
    },
    DeleteRecord {
        record_id: String,
    },
}

pub struct SyncRecordsView {
    data_dir: PathBuf,
    pub index: SyncIndex,
    selected_record: Option<String>,
    confirm_delete: Option<String>,
    notice: Option<(bool, String)>,
    focus_handle: FocusHandle,
}

impl EventEmitter<SyncRecordsViewEvent> for SyncRecordsView {}

impl SyncRecordsView {
    pub fn new(data_dir: PathBuf, cx: &mut Context<Self>) -> Self {
        let index = sync_records::load_index(&data_dir);
        let selected_record = index.records.first().map(|r| r.id.clone());
        Self {
            data_dir,
            index,
            selected_record,
            confirm_delete: None,
            notice: None,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.index = sync_records::load_index(&self.data_dir);
        let still_there = self
            .selected_record
            .as_ref()
            .is_some_and(|id| self.index.records.iter().any(|r| &r.id == id));
        if !still_there {
            self.selected_record = self.index.records.first().map(|r| r.id.clone());
        }
        if let Some(id) = &self.confirm_delete
            && !self.index.records.iter().any(|r| &r.id == id)
        {
            self.confirm_delete = None;
        }
        cx.notify();
    }

    pub fn set_notice(&mut self, ok: bool, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some((ok, text.into()));
        cx.notify();
    }

    fn select_record(&mut self, id: String, cx: &mut Context<Self>) {
        if self.selected_record.as_deref() != Some(id.as_str()) {
            self.selected_record = Some(id);
            self.confirm_delete = None;
            self.notice = None;
            cx.notify();
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let (record_count, backup_count, backup_bytes) = total_stats(&self.index);
        div()
            .h_flex()
            .items_center()
            .gap_3()
            .h(px(62.))
            .px(px(18.))
            .flex_shrink_0()
            .bg(theme.background)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(34.))
                    .rounded(px(10.))
                    .bg(theme.primary)
                    .child(icon(
                        IconName::DatabaseBackup,
                        18.,
                        theme.primary_foreground,
                    )),
            )
            .child(
                div()
                    .v_flex()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child("同步记录 · 传输备份"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.muted_foreground)
                            .child("传输前自动备份将被覆盖的目标文件，可随时查看并恢复到原始位置"),
                    ),
            )
            .child(div().flex_1())
            .child(pill(
                format!("{record_count} 条记录"),
                theme.accent,
                theme.accent_foreground,
            ))
            .child(pill(
                format!("{backup_count} 个备份 · {}", format_size(backup_bytes)),
                theme.muted,
                theme.muted_foreground,
            ))
            .child(
                icon_button("sync-records-refresh", IconName::RotateCw, 15., cx).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.notice = None;
                        this.reload(cx);
                    }),
                ),
            )
            .child(
                icon_button("sync-records-close", IconName::X, 16., cx).on_click(cx.listener(
                    |_, _, window, _| {
                        window.remove_window();
                    },
                )),
            )
            .into_any_element()
    }

    fn render_record_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let selected_id = self.selected_record.clone();
        let mut rows: Vec<AnyElement> = Vec::new();
        for record in &self.index.records {
            let is_selected = selected_id.as_deref() == Some(record.id.as_str());
            let (dir_icon, dir_color, dir_label) = match record.direction {
                SyncDirection::Upload => (IconName::ArrowUp, theme.primary, "上传"),
                SyncDirection::Download => (IconName::ArrowDown, theme.success, "下载"),
            };
            let backed_up = record.backed_up_count();
            let total = record.total_files();
            let id = record.id.clone();
            let title =
                if record.host_label.trim().is_empty() || record.host_label == record.address {
                    format!(
                        "{}@{}:{}",
                        if record.username.is_empty() {
                            "user"
                        } else {
                            &record.username
                        },
                        record.address,
                        record.port
                    )
                } else {
                    record.host_label.clone()
                };
            let when = format_timestamp(record.created_at);
            let meta_line = if backed_up > 0 {
                format!(
                    "{total} 个文件 · 备份 {backed_up} 个（{}）",
                    format_size(record.backup_bytes)
                )
            } else {
                format!("{total} 个文件 · 无覆盖备份")
            };
            let row_bg = if is_selected {
                theme.accent
            } else {
                hsla(0., 0., 0., 0.)
            };
            let hover_bg = if is_selected {
                theme.accent
            } else {
                theme.muted.opacity(0.6)
            };
            let title_color = if is_selected {
                theme.accent_foreground
            } else {
                theme.foreground
            };
            let sub_color = if is_selected {
                theme.accent_foreground.opacity(0.8)
            } else {
                theme.muted_foreground
            };
            rows.push(
                div()
                    .id(format!("sync-record-{}", record.id))
                    .h_flex()
                    .items_center()
                    .gap_3()
                    .mx(px(8.))
                    .px(px(10.))
                    .py(px(9.))
                    .rounded(px(10.))
                    .cursor_pointer()
                    .bg(row_bg)
                    .hover(move |s| s.bg(hover_bg))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(30.))
                            .rounded(px(8.))
                            .flex_shrink_0()
                            .bg(dir_color.opacity(if is_selected { 0.18 } else { 0.12 }))
                            .child(icon(dir_icon, 14., dir_color)),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap(px(2.))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(title_color)
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .child(title),
                                    )
                                    .child(pill(dir_label, dir_color.opacity(0.14), dir_color)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(sub_color)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(format!("{when} · {meta_line}")),
                            ),
                    )
                    .when(record.all_restored(), |s| {
                        s.child(pill("已恢复", theme.success.opacity(0.14), theme.success))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_record(id.clone(), cx);
                    }))
                    .into_any_element(),
            );
        }

        let body: AnyElement = if rows.is_empty() {
            div()
                .v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .px(px(20.))
                .py(px(48.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(42.))
                        .rounded(px(13.))
                        .bg(theme.accent)
                        .child(icon(IconName::DatabaseBackup, 20., theme.accent_foreground)),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child("还没有同步记录"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.muted_foreground)
                        .text_center()
                        .child("在 SFTP 中开启「传输备份」并上传或下载文件后，传输记录与覆盖前的备份会出现在这里。"),
                )
                .into_any_element()
        } else {
            div()
                .id("sync-record-list")
                .v_flex()
                .flex_1()
                .min_h_0()
                .gap(px(3.))
                .py(px(8.))
                .overflow_y_scroll()
                .children(rows)
                .into_any_element()
        };

        div()
            .v_flex()
            .w(px(330.))
            .h_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(14.))
                    .h(px(38.))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.7))
                    .child(icon(IconName::Clock, 13., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child("历史记录"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(format!("{}", self.index.records.len())),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    fn render_file_row(
        &self,
        record: &SyncRecord,
        index: usize,
        file: &SyncRecordFile,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let record_id = record.id.clone();
        let backup_path = backup_abs_path(&self.data_dir, record, file);
        let backup_missing =
            file.backed_up && backup_path.as_ref().map(|p| !p.is_file()).unwrap_or(true);
        let restored = file.restored();
        let status = if !file.backed_up {
            ("无覆盖备份".to_string(), theme.muted_foreground)
        } else if backup_missing {
            ("备份文件缺失".to_string(), theme.danger)
        } else if restored {
            ("已恢复".to_string(), theme.success)
        } else {
            (
                format!("可恢复 {}", format_size(file.size_label_bytes())),
                theme.primary,
            )
        };
        let can_restore = file.backed_up && !backup_missing;
        let target_display = if record.direction == SyncDirection::Upload {
            format!("远端 → {}", file.target)
        } else {
            format!("本地 → {}", file.target)
        };
        div()
            .h_flex()
            .items_center()
            .gap_3()
            .px(px(16.))
            .h(px(48.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border.opacity(0.6))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(8.))
                    .bg(theme.muted)
                    .child(icon(IconName::FileClock, 14., theme.muted_foreground)),
            )
            .child(
                div()
                    .v_flex()
                    .gap(px(1.))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(file.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(target_display),
                    ),
            )
            .child(
                div()
                    .w(px(160.))
                    .text_size(px(11.))
                    .text_color(status.1)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(status.0),
            )
            .when(can_restore, |s| {
                let label = if restored { "再次恢复" } else { "恢复" };
                s.child(
                    Button::new(format!("sync-restore-file-{}-{}", record_id, index))
                        .xsmall()
                        .when(restored, |b| b.ghost())
                        .when(!restored, |b| b.primary())
                        .icon(IconName::ArchiveRestore)
                        .label(label)
                        .on_click(cx.listener({
                            let record_id = record_id.clone();
                            move |this, _, _, cx| {
                                cx.emit(SyncRecordsViewEvent::RestoreFile {
                                    record_id: record_id.clone(),
                                    file_index: index,
                                });
                                let _ = this;
                            }
                        })),
                )
            })
            .into_any_element()
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(record) = self
            .selected_record
            .as_ref()
            .and_then(|id| self.index.records.iter().find(|r| &r.id == id))
            .cloned()
        else {
            return div()
                .v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(48.))
                        .rounded(px(14.))
                        .bg(theme.accent)
                        .child(icon(IconName::ArchiveRestore, 22., theme.accent_foreground)),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child("选择左侧记录查看详情"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.muted_foreground)
                        .child("每条记录保存了本次传输的文件清单与覆盖前备份"),
                )
                .into_any_element();
        };

        let (dir_icon, dir_color, dir_label) = match record.direction {
            SyncDirection::Upload => (IconName::ArrowUp, theme.primary, "上传"),
            SyncDirection::Download => (IconName::ArrowDown, theme.success, "下载"),
        };
        let pending = record.pending_restore_indices();
        let backed_up = record.backed_up_count();
        let total = record.total_files();
        let restored_count = record
            .files
            .iter()
            .filter(|f| f.backed_up && f.restored())
            .count();
        let record_id_for_all = record.id.clone();
        let record_id_for_delete = record.id.clone();

        let mut file_rows: Vec<AnyElement> = Vec::new();
        for (index, file) in record.files.iter().enumerate() {
            file_rows.push(self.render_file_row(&record, index, file, cx));
        }

        let files_body: AnyElement = if file_rows.is_empty() {
            div()
                .v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(theme.muted_foreground)
                .child("该记录没有文件信息")
                .into_any_element()
        } else {
            div()
                .id("sync-record-files")
                .v_flex()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_3()
                        .px(px(16.))
                        .h(px(28.))
                        .flex_shrink_0()
                        .bg(theme.muted.opacity(0.6))
                        .border_b_1()
                        .border_color(theme.border)
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(div().flex_1().child("文件 / 原始目标路径"))
                        .child(div().w(px(160.)).child("备份状态"))
                        .child(div().w(px(86.)).child("操作")),
                )
                .children(file_rows)
                .into_any_element()
        };

        let notice = self.notice.clone().map(|(ok, text)| {
            let (fg, icon_name) = if ok {
                (theme.success, IconName::CircleCheck)
            } else {
                (theme.danger, IconName::CircleAlert)
            };
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .mx(px(16.))
                .mt(px(12.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(9.))
                .bg(fg.opacity(0.1))
                .border_1()
                .border_color(fg.opacity(0.3))
                .text_size(px(11.5))
                .text_color(fg)
                .child(icon(icon_name, 14., fg))
                .child(text)
        });

        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(theme.popover)
            .child(
                div()
                    .v_flex()
                    .gap_3()
                    .px(px(18.))
                    .py(px(16.))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border)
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
                                    .size(px(32.))
                                    .rounded(px(9.))
                                    .bg(dir_color.opacity(0.12))
                                    .child(icon(dir_icon, 16., dir_color)),
                            )
                            .child(
                                div()
                                    .v_flex()
                                    .gap(px(2.))
                                    .flex_1()
                                    .min_w_0()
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
                                                    .child(record.host_display()),
                                            )
                                            .child(pill(
                                                format!("{dir_label}传输"),
                                                dir_color.opacity(0.14),
                                                dir_color,
                                            ))
                                            .when(record.all_restored(), |s| {
                                                s.child(pill(
                                                    "全部已恢复",
                                                    theme.success.opacity(0.14),
                                                    theme.success,
                                                ))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "{} · {} 个文件 · 备份 {} 个 · 已恢复 {restored_count} 个",
                                                format_timestamp(record.created_at),
                                                total,
                                                backed_up
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .when(!pending.is_empty(), |s| {
                                        let id = record_id_for_all.clone();
                                        s.child(
                                            Button::new(format!(
                                                "sync-restore-record-{}",
                                                record_id_for_all
                                            ))
                                            .small()
                                            .primary()
                                            .icon(IconName::ArchiveRestore)
                                            .label(format!("恢复全部（{}）", pending.len()))
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(SyncRecordsViewEvent::RestoreRecord {
                                                    record_id: id.clone(),
                                                });
                                            })),
                                        )
                                    })
                                    .child(
                                        Button::new(format!(
                                            "sync-delete-record-{}",
                                            record_id_for_delete
                                        ))
                                        .small()
                                        .ghost()
                                        .icon(IconName::Trash)
                                        .label("删除记录")
                                        .on_click(cx.listener({
                                            let id = record.id.clone();
                                            move |this, _, _, cx| {
                                                this.confirm_delete = Some(id.clone());
                                                cx.notify();
                                            }
                                        })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_4()
                            .text_size(px(11.5))
                            .text_color(theme.muted_foreground)
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .min_w_0()
                                    .flex_1()
                                    .child(icon(IconName::Server, 12., theme.muted_foreground))
                                    .child(
                                        div()
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .child(format!("远端目录：{}", record.remote_dir)),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .min_w_0()
                                    .flex_1()
                                    .child(icon(IconName::Monitor, 12., theme.muted_foreground))
                                    .child(
                                        div()
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .child(format!("本地目录：{}", record.local_dir)),
                                    ),
                            ),
                    ),
            )
            .children(notice)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(16.))
                    .pt(px(12.))
                    .pb(px(4.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("本次传输文件"),
                    )
                    .child(pill(
                        format!("{total} 项"),
                        theme.accent,
                        theme.accent_foreground,
                    ))
                    .when(backed_up == 0, |s| {
                        s.child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground)
                                .child("目标文件原本不存在，因此没有覆盖前备份"),
                        )
                    }),
            )
            .child(div().flex_1().min_h_0().px(px(12.)).pb(px(8.)).child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .h_full()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(px(10.))
                    .overflow_hidden()
                    .child(files_body),
            ))
            .into_any_element()
    }

    fn render_delete_confirm(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = self.confirm_delete.as_ref()?;
        let record = self.index.records.iter().find(|r| &r.id == id)?;
        let theme = cx.theme().clone();
        let count = record.backed_up_count();
        let bytes = record.backup_bytes;
        let id_for_confirm = id.clone();
        Some(
            div()
                .id("sync-delete-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.overlay)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.confirm_delete = None;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_4()
                        .w(px(420.))
                        .p(px(20.))
                        .rounded(px(14.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .shadow(soft_shadow(theme.is_dark()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(15.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child("删除同步记录？"),
                                )
                                .child(
                                    icon_button("sync-delete-close", IconName::X, 15., cx)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.confirm_delete = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(theme.foreground)
                                .child(format!(
                                    "将删除这条记录及其保存的 {count} 个备份文件（{}）。",
                                    format_size(bytes)
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme.muted_foreground)
                                .child("已经恢复到目标位置的文件不受影响；此操作无法撤销。"),
                        )
                        .child(
                            div()
                                .h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("sync-delete-cancel")
                                        .small()
                                        .ghost()
                                        .label("取消")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.confirm_delete = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("sync-delete-confirm")
                                        .small()
                                        .danger()
                                        .label("确认删除")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let id = id_for_confirm.clone();
                                            this.confirm_delete = None;
                                            cx.emit(SyncRecordsViewEvent::DeleteRecord {
                                                record_id: id,
                                            });
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Focusable for SyncRecordsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SyncRecordsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let header = self.render_header(cx);
        let list = self.render_record_list(cx);
        let detail = self.render_detail(cx);
        let confirm = self.render_delete_confirm(cx);
        div()
            .id("sync-records-root")
            .v_flex()
            .relative()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_family.clone())
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.eq_ignore_ascii_case("escape") {
                    if this.confirm_delete.take().is_some() {
                        cx.stop_propagation();
                        cx.notify();
                    } else if ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform {
                        window.remove_window();
                    }
                }
            }))
            .child(header)
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(list)
                    .child(detail),
            )
            .children(confirm)
    }
}
