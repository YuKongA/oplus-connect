use crate::i18n::{Locale, tr};
use crate::state::*;
use crate::theme::Theme;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable, Icon};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

pub struct FileTransferView;

impl FileTransferView {
    pub fn render(
        state: &AppState,
        _window: &mut Window,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let total_count = state.file_transfers.len();
        let target = state.resolved_file_transfer_target();
        let target_id = target.map(|d| d.device_id.clone());
        let can_send = target.is_some_and(|d| state.is_file_share_ready(&d.device_id));

        let send_files_target = target_id.clone();
        let send_folder_target = target_id.clone();
        let send_clip_target = target_id.clone();
        let download_tooltip = state
            .download_dir
            .as_deref()
            .map(|dir| tr!(locale, "file_share.saved_to", dir = dir))
            .unwrap_or_else(|| locale.text("file_share.open_folder").to_owned());

        let filtered: Vec<&FileTransferItem> = state
            .file_transfers
            .iter()
            .filter(|item| match state.file_transfer_filter {
                FileTransferFilter::All => true,
                FileTransferFilter::Outgoing => item.direction == "outgoing",
                FileTransferFilter::Incoming => item.direction == "incoming",
            })
            .collect();

        div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .p(px(20.0))
            .gap(px(16.0))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(Theme::text_primary())
                                    .child(locale.text("file_share.section_title")),
                            )
                            .child(div().text_xs().text_color(Theme::text_muted()).child(tr!(
                                locale,
                                "view.count",
                                count = total_count
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                Button::new("btn-file-send-files")
                                    .primary()
                                    .compact()
                                    .disabled(!can_send)
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(Icon::new(IconName::FileUp).size(px(14.0)))
                                            .child(locale.text("file_share.send_files")),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(id) = send_files_target.clone() {
                                            this.pick_and_send_files(id, false, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("btn-file-send-folder")
                                    .secondary()
                                    .compact()
                                    .disabled(!can_send)
                                    .tooltip(locale.text("file_share.send_folder_tooltip"))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(Icon::new(IconName::FolderUp).size(px(14.0)))
                                            .child(locale.text("file_share.send_folder")),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(id) = send_folder_target.clone() {
                                            this.pick_and_send_files(id, true, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("btn-file-send-clipboard-image")
                                    .ghost()
                                    .compact()
                                    .size(px(28.0))
                                    .p(px(0.0))
                                    .disabled(!can_send)
                                    .tooltip(locale.text("file_share.send_clipboard_image_tooltip"))
                                    .accessibility_label(
                                        locale.text("file_share.send_clipboard_image_tooltip"),
                                    )
                                    .child(
                                        Icon::new(IconName::ImageUp)
                                            .size(px(16.0))
                                            .text_color(Theme::text_secondary()),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send_clipboard_image(send_clip_target.clone(), cx);
                                    })),
                            )
                            .when(state.download_dir.is_some(), |el| {
                                el.child(
                                    Button::new("btn-open-download-dir")
                                        .ghost()
                                        .compact()
                                        .size(px(28.0))
                                        .p(px(0.0))
                                        .tooltip(download_tooltip.clone())
                                        .accessibility_label(locale.text("file_share.open_folder"))
                                        .child(
                                            Icon::new(IconName::FolderOpen)
                                                .size(px(16.0))
                                                .text_color(Theme::text_secondary()),
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_download_dir(cx);
                                        })),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .min_w_0()
                    .child(
                        TabBar::new("file-transfer-filter-tabs")
                            .underline()
                            .selected_index(Self::filter_index(state.file_transfer_filter))
                            .on_click(cx.listener(|this, index, _, cx| {
                                let filter = Self::filter_from_index(*index);
                                if this.state.file_transfer_filter != filter {
                                    this.state.file_transfer_filter = filter;
                                    cx.notify();
                                }
                            }))
                            .child(Tab::new().label(locale.text("file_share.filter.all")))
                            .child(Tab::new().label(locale.text("file_share.filter.outgoing")))
                            .child(Tab::new().label(locale.text("file_share.filter.incoming"))),
                    )
                    .child(Self::render_target_selector(
                        state,
                        target_id.as_deref(),
                        locale,
                        cx,
                    )),
            )
            .child(if filtered.is_empty() {
                Self::render_empty_state(locale).into_any_element()
            } else {
                let mut rows = div()
                    .id("file-transfer-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pr(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0));
                for item in filtered {
                    rows = rows.child(Self::render_transfer_row(state, item, locale, cx));
                }
                rows.into_any_element()
            })
    }

    fn render_target_selector(
        state: &AppState,
        target_id: Option<&str>,
        locale: Locale,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let connected: Vec<&DeviceInfo> = state
            .known_devices
            .iter()
            .filter(|device| device.is_connected)
            .collect();
        if connected.is_empty() {
            return div().into_any_element();
        }
        let multi = connected.len() > 1;
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .min_w_0();
        for device in connected {
            let selected = target_id.is_some_and(|id| id.eq_ignore_ascii_case(&device.device_id));
            let ready = state.is_file_share_ready(&device.device_id);
            let status_label = locale.text(if ready {
                "file_share.ready"
            } else {
                "file_share.connecting"
            });
            let kind = device.kind();
            let select_id = device.device_id.clone();

            let mut chip = div()
                .id(SharedString::from(format!(
                    "file-target-{}",
                    device.device_id
                )))
                .flex()
                .items_center()
                .gap(px(6.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded_md()
                .child(super::device_icon(kind, px(14.0), Theme::text_secondary()))
                .child(
                    div()
                        .text_xs()
                        .font_weight(if selected && multi {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if selected {
                            Theme::text_primary()
                        } else {
                            Theme::text_muted()
                        })
                        .child(device.device_name.clone()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "file-target-dot-{}",
                            device.device_id
                        )))
                        .size(px(6.0))
                        .rounded_full()
                        .bg(if ready {
                            Theme::success()
                        } else {
                            Theme::warning()
                        })
                        .flex_shrink_0()
                        .aria_label(status_label),
                );

            if multi {
                chip = chip
                    .cursor_pointer()
                    .border_1()
                    .border_color(if selected {
                        Theme::border_subtle()
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .bg(if selected {
                        Theme::bg_card()
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .hover(|s| s.bg(Theme::bg_card_hover()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.file_transfer_target = Some(select_id.clone());
                        cx.notify();
                    }));
            }

            row = row.child(chip);
        }
        row.into_any_element()
    }

    fn render_transfer_row(
        state: &AppState,
        item: &FileTransferItem,
        locale: Locale,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let is_outgoing = item.direction == "outgoing";
        let dir_icon = if is_outgoing {
            IconName::Upload
        } else {
            IconName::Download
        };
        let (state_label, state_color) = match item.state.as_str() {
            "waiting" => (
                locale.text("file_share.status_waiting"),
                Theme::brand_blue(),
            ),
            "sending" => (
                locale.text("file_share.status_sending"),
                Theme::brand_blue(),
            ),
            "receiving" => (
                locale.text("file_share.status_receiving"),
                Theme::brand_blue(),
            ),
            "done" => (locale.text("file_share.status_done"), Theme::text_muted()),
            "cancelled" => (
                locale.text("file_share.status_cancelled"),
                Theme::text_muted(),
            ),
            "failed" => (locale.text("file_share.status_failed"), Theme::danger()),
            other => (other, Theme::text_muted()),
        };

        let summary = crate::summarize_transfer_files(&item.files, locale);
        let device_name = state
            .known_devices
            .iter()
            .find(|d| d.device_id.eq_ignore_ascii_case(&item.device_id))
            .map(|d| d.device_name.as_str());
        let bytes_label = if item.total_bytes > 0 {
            if item.is_active() {
                format!(
                    "{} / {}",
                    format_bytes(item.transferred_bytes),
                    format_bytes(item.total_bytes)
                )
            } else {
                format_bytes(item.total_bytes)
            }
        } else if item.transferred_bytes > 0 {
            format_bytes(item.transferred_bytes)
        } else {
            String::new()
        };
        let subtitle = match (device_name, bytes_label.is_empty()) {
            (Some(name), false) => format!("{name} · {bytes_label}"),
            (Some(name), true) => name.to_owned(),
            (None, false) => bytes_label,
            (None, true) => String::new(),
        };

        let mut right_side = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .flex_shrink_0()
            .child(
                div()
                    .text_xs()
                    .font_weight(if item.is_active() || item.state == "failed" {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(state_color)
                    .child(state_label.to_string()),
            );

        if item.can_cancel() {
            let cancel_id = item.id.clone();
            right_side = right_side.child(
                Button::new(SharedString::from(format!("btn-cancel-{}", item.id)))
                    .ghost()
                    .compact()
                    .size(px(24.0))
                    .p(px(0.0))
                    .tooltip(locale.text("file_share.cancel_transfer"))
                    .accessibility_label(locale.text("file_share.cancel_transfer"))
                    .child(
                        Icon::new(IconName::X)
                            .size(px(14.0))
                            .text_color(Theme::text_secondary()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cancel_file_transfer(cancel_id.clone(), cx);
                    })),
            );
        }

        let top_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .min_w_0()
                    .flex_1()
                    .child(
                        Icon::new(dir_icon)
                            .size(px(16.0))
                            .text_color(if item.is_active() {
                                Theme::brand_blue()
                            } else {
                                Theme::text_muted()
                            })
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Theme::text_primary())
                                    .child(summary),
                            )
                            .when(!subtitle.is_empty(), |el| {
                                el.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(Theme::text_muted())
                                        .child(subtitle),
                                )
                            }),
                    ),
            )
            .child(right_side);

        let mut row = div()
            .id(SharedString::from(format!("transfer-{}", item.id)))
            .p(px(12.0))
            .rounded_lg()
            .bg(Theme::bg_card())
            .border_1()
            .border_color(Theme::border_card())
            .hover(|s| {
                s.bg(Theme::bg_card_hover())
                    .border_color(Theme::border_subtle())
            })
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(top_row);

        if item.is_active() && item.total_bytes > 0 {
            let ratio = (item.transferred_bytes as f32 / item.total_bytes as f32).clamp(0.0, 1.0);
            row = row.child(
                div()
                    .w_full()
                    .h(px(3.0))
                    .rounded_full()
                    .bg(Theme::border_subtle())
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(relative(ratio))
                            .rounded_full()
                            .bg(Theme::brand_blue()),
                    ),
            );
        }

        if let Some(error) = &item.error {
            row = row.child(
                div()
                    .text_xs()
                    .text_color(Theme::danger())
                    .child(error.clone()),
            );
        }

        row
    }

    fn render_empty_state(locale: Locale) -> impl IntoElement {
        div()
            .flex_1()
            .h(px(300.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.0))
            .child(
                Icon::new(IconName::ArrowLeftRight)
                    .size(px(48.0))
                    .text_color(Theme::text_muted()),
            )
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Theme::text_secondary())
                    .child(locale.text("file_share.empty")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(Theme::text_muted())
                    .child(locale.text("file_share.drop_hint")),
            )
    }

    fn filter_index(filter: FileTransferFilter) -> usize {
        match filter {
            FileTransferFilter::All => 0,
            FileTransferFilter::Outgoing => 1,
            FileTransferFilter::Incoming => 2,
        }
    }

    fn filter_from_index(index: usize) -> FileTransferFilter {
        match index {
            1 => FileTransferFilter::Outgoing,
            2 => FileTransferFilter::Incoming,
            _ => FileTransferFilter::All,
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
