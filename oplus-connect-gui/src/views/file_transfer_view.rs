use crate::i18n::{Locale, tr};
use crate::state::*;
use crate::theme::ThemePalette;
use crate::views::components::{
    FONT_CAPTION, FONT_TITLE, PAGE_CONTROL_HEIGHT_PX, PageLayout, RADIUS_CARD_LG,
    RECORD_CONTENT_GAP_PX, RECORD_HEIGHT_PX, RECORD_ICON_PX, RECORD_SIDE_PADDING_PX,
    RECORD_TITLE_OFFSET_PX, SegmentedOption, SegmentedSize, UiButtonVariant, record_meta,
    record_surface, record_text, record_title, ui_danger_pill, ui_icon_button, ui_pill_button,
    ui_progress_bar, ui_segmented_control,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

const DEVICE_CARD_HEIGHT_PX: f32 = 82.0;

pub struct FileTransferView;

impl FileTransferView {
    pub fn render(
        state: &AppState,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let width = f32::from(window.bounds().size.width);
        let layout = PageLayout::for_records(width);
        let target = state.resolved_file_transfer_target();
        let target_id = target.map(|d| d.device_id.clone());
        let can_send = target.is_some_and(|d| state.is_file_share_ready(&d.device_id));

        let send_folder_target = target_id.clone();
        let send_clip_target = target_id.clone();
        let download_tooltip = state
            .download_dir
            .as_deref()
            .map(|dir| tr!(locale, "file_share.saved_to", dir = dir))
            .unwrap_or_else(|| locale.text("file_share.open_folder").to_owned());

        let (active_items, history_items): (Vec<&FileTransferItem>, Vec<&FileTransferItem>) =
            state.file_transfers.iter().partition(|item| item.is_active());

        let filtered_history: Vec<&FileTransferItem> = history_items
            .into_iter()
            .filter(|item| match state.file_transfer_filter {
                FileTransferFilter::All => true,
                FileTransferFilter::Outgoing => item.direction == "outgoing",
                FileTransferFilter::Incoming => item.direction == "incoming",
            })
            .collect();

        let tools = div().child(
            PageLayout::actions()
                .ml_auto()
                .child(
                    ui_icon_button(
                        "btn-file-send-clipboard-image",
                        IconName::ImageUp,
                        palette.text_secondary,
                        locale.text("file_share.send_clipboard_image_tooltip"),
                        !can_send,
                        palette,
                    )
                    .when(can_send, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.send_clipboard_image(send_clip_target.clone(), cx);
                        }))
                    }),
                )
                .child(
                    ui_pill_button(
                        "btn-file-send-folder",
                        IconName::FolderUp,
                        locale.text("file_share.send_folder"),
                        UiButtonVariant::Subtle,
                        !can_send,
                        palette,
                    )
                    .when(can_send, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(id) = send_folder_target.clone() {
                                this.pick_and_send_files(id, true, cx);
                            }
                        }))
                    }),
                )
                .when(state.download_dir.is_some(), |el| {
                    el.child(
                        ui_pill_button(
                            "btn-open-download-dir",
                            IconName::FolderOpen,
                            locale.text("file_share.open_folder"),
                            UiButtonVariant::Subtle,
                            false,
                            palette,
                        )
                        .aria_label(download_tooltip)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_download_dir(cx);
                        })),
                    )
                }),
        );

        let cols: u16 = if layout.content_width >= 820.0 { 3 } else { 2 };

        layout
            .page(locale.text("file_share.section_title"), palette, tools)
            .bg(palette.list_canvas)
            .child(
                div()
                    .id("file-transfer-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .px(layout.inset)
                    .pb(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(Self::render_target_cards(state, cols, locale, palette, cx))
                    .child(Self::render_transfer_panel(
                        state,
                        &active_items,
                        &filtered_history,
                        locale,
                        palette,
                        cx,
                    )),
            )
    }

    fn render_target_cards(
        state: &AppState,
        cols: u16,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let connected: Vec<&DeviceInfo> = state
            .known_devices
            .iter()
            .filter(|d| d.is_connected)
            .collect();

        if connected.is_empty() {
            return record_surface(palette)
                .h(px(DEVICE_CARD_HEIGHT_PX))
                .px(px(RECORD_SIDE_PADDING_PX))
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(
                    Icon::new(IconName::Smartphone)
                        .size(px(30.0))
                        .text_color(palette.text_muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(FONT_TITLE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(locale.text("devices.empty")),
                        )
                        .child(
                            div()
                                .text_size(px(FONT_CAPTION))
                                .text_color(palette.text_secondary)
                                .child(locale.text("devices.empty_hint")),
                        ),
                )
                .into_any_element();
        }

        let mut grid = div().w_full().grid().grid_cols(cols).gap(px(10.0));
        for device in connected {
            grid = grid.child(Self::render_device_drop_card(
                state, device, locale, palette, cx,
            ));
        }
        grid.into_any_element()
    }

    fn render_device_drop_card(
        state: &AppState,
        device: &DeviceInfo,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let ready = state.is_file_share_ready(&device.device_id);
        let link = if device.connect_type == "usb" {
            "USB"
        } else {
            "Wi-Fi"
        };
        let status_text = format!(
            "{link} · {}",
            locale.text(if ready {
                "file_share.ready"
            } else {
                "file_share.connecting"
            })
        );
        let drop_id = device.device_id.clone();
        let click_id = device.device_id.clone();
        let group_name = SharedString::from(format!("ft-dev-{}", device.device_id));
        let group_for_btn = group_name.clone();
        let group_for_status = group_name.clone();
        let group_for_prompt = group_name.clone();
        let group_for_hide_btn = group_name.clone();

        let status_row = div()
            .h(px(18.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(FONT_CAPTION))
            .text_color(palette.device_connection)
            .child(
                div()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(if ready {
                        palette.connected
                    } else {
                        palette.warning
                    })
                    .flex_shrink_0(),
            )
            .child(div().min_w_0().truncate().child(status_text));

        let drop_prompt = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .text_color(palette.drop_label)
            .text_size(px(FONT_CAPTION))
            .line_height(px(18.0))
            .font_weight(FontWeight::MEDIUM)
            .child(
                Icon::new(IconName::FileUp)
                    .size(px(13.0))
                    .text_color(if palette.is_dark {
                        palette.drop_label
                    } else {
                        palette.drop_tint
                    }),
            )
            .child(locale.text("file_share.drop_to_send"));

        let accent = palette.accent;
        let accent_bg = palette.accent_bg;
        let send_btn = div()
            .flex_shrink_0()
            .whitespace_nowrap()
            .h(px(30.0))
            .px(px(12.0))
            .rounded_full()
            .bg(palette.subtle_btn_bg)
            .flex()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .text_size(px(FONT_CAPTION))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if ready {
                palette.text_primary
            } else {
                palette.text_muted
            })
            .when(!ready, |el| el.opacity(0.55))
            .when(ready, |el| {
                el.group_hover(group_for_btn, move |s| s.bg(accent_bg).text_color(accent))
            })
            .child(Icon::new(IconName::FileUp).size(px(13.0)))
            .child(locale.text("file_share.send_action"));

        record_surface(palette)
            .id(SharedString::from(format!("ft-card-{}", device.device_id)))
            .group(group_name)
            .h(px(DEVICE_CARD_HEIGHT_PX))
            .px(px(RECORD_SIDE_PADDING_PX - 1.0))
            .border_1()
            .border_color(transparent_black())
            .when(ready, |card| {
                card.cursor_pointer()
                    .hover(move |s| {
                        s.bg(palette.elevated_bg.blend(palette.surface_hover))
                            .border_color(palette.accent.opacity(0.38))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.file_transfer_target = Some(click_id.clone());
                        this.pick_and_send_files(click_id.clone(), false, cx);
                    }))
            })
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                let tint = palette.drop_tint;
                style
                    .bg(palette
                        .elevated_bg
                        .blend(tint.opacity(if palette.is_dark { 0.10 } else { 0.055 })))
                    .border_1()
                    .border_color(tint.opacity(0.45))
            })
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                let existing: Vec<std::path::PathBuf> = paths
                    .paths()
                    .iter()
                    .filter(|p| p.exists())
                    .cloned()
                    .collect();
                if !existing.is_empty() {
                    this.state.file_transfer_target = Some(drop_id.clone());
                    this.send_paths_to_device(Some(drop_id.clone()), existing, false, cx);
                }
            }))
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .size(px(46.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(!ready, |el| el.opacity(0.55))
                    .child(super::device_icon(
                        device.kind(),
                        px(42.0),
                        palette.text_secondary,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(FONT_TITLE))
                            .line_height(px(21.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(device.device_name.clone()),
                    )
                    .child(
                        div()
                            .relative()
                            .child(
                                status_row.group_drag_over::<ExternalPaths>(
                                    group_for_status,
                                    |s| s.opacity(0.0),
                                ),
                            )
                            .child(
                                drop_prompt
                                    .absolute()
                                    .inset_0()
                                    .opacity(0.0)
                                    .group_drag_over::<ExternalPaths>(group_for_prompt, |s| {
                                        s.opacity(1.0)
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .group_drag_over::<ExternalPaths>(group_for_hide_btn, |s| s.opacity(0.0))
                    .child(send_btn),
            )
    }

    fn render_transfer_panel(
        state: &AppState,
        active_items: &[&FileTransferItem],
        filtered_history: &[&FileTransferItem],
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let has_active = !active_items.is_empty();
        let history_count = filtered_history.len();

        let filter_options = [
            (FileTransferFilter::All, "file_share.filter.all", "ft-all"),
            (
                FileTransferFilter::Outgoing,
                "file_share.filter.outgoing",
                "ft-out",
            ),
            (
                FileTransferFilter::Incoming,
                "file_share.filter.incoming",
                "ft-in",
            ),
        ]
        .into_iter()
        .map(|(filter, key, id)| SegmentedOption {
            id: id.into(),
            label: locale.text(key).into(),
            selected: state.file_transfer_filter == filter,
            on_click: Box::new(cx.listener(move |this, _, _, cx| {
                if this.state.file_transfer_filter != filter {
                    this.state.file_transfer_filter = filter;
                    cx.notify();
                }
            })),
        })
        .collect();

        let history_header = div()
            .w_full()
            .px(px(RECORD_SIDE_PADDING_PX))
            .pt(px(12.0))
            .pb(px(8.0))
            .child(
                div()
                    .w_full()
                    .h(px(PAGE_CONTROL_HEIGHT_PX))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(FONT_TITLE))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(locale.text("file_share.history_title")),
                            )
                            .when(history_count > 0, |row| {
                                row.child(
                                    div()
                                        .text_size(px(FONT_CAPTION))
                                        .text_color(palette.text_muted)
                                        .child(history_count.to_string()),
                                )
                            }),
                    )
                    .child(ui_segmented_control(
                        SegmentedSize::PageInline,
                        palette,
                        filter_options,
                    )),
            );

        let mut panel = record_surface(palette).flex().flex_col().overflow_hidden();

        if has_active {
            for (i, item) in active_items.iter().enumerate() {
                panel = panel.child(Self::render_transfer_row(
                    state,
                    item,
                    i == 0,
                    false,
                    locale,
                    palette,
                    cx,
                ));
            }
            panel = panel.child(
                div()
                    .w_full()
                    .px(px(20.0))
                    .child(div().w_full().h(px(1.0)).bg(palette.border.opacity(0.6))),
            );
        }

        panel = panel.child(history_header);

        if filtered_history.is_empty() {
            panel = panel.child(
                PageLayout::empty_state(
                    IconName::ArrowLeftRight,
                    locale.text("file_share.empty"),
                    locale.text("file_share.drop_hint"),
                    palette,
                )
                .py(px(36.0)),
            );
        } else {
            let last_idx = filtered_history.len() - 1;
            for (i, item) in filtered_history.iter().enumerate() {
                panel = panel.child(Self::render_transfer_row(
                    state,
                    item,
                    i == 0,
                    i == last_idx,
                    locale,
                    palette,
                    cx,
                ));
            }
        }

        panel
    }

    #[allow(clippy::too_many_arguments)]
    fn render_transfer_row(
        state: &AppState,
        item: &FileTransferItem,
        first: bool,
        last: bool,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let active = item.is_active();
        let is_outgoing = item.direction == "outgoing";
        let dir_icon = if is_outgoing {
            IconName::Upload
        } else {
            IconName::Download
        };

        let summary = crate::summarize_transfer_files(&item.files, locale);
        let device_name = state
            .known_devices
            .iter()
            .find(|d| d.device_id.eq_ignore_ascii_case(&item.device_id))
            .map(|d| d.device_name.as_str());
        let bytes_label = if item.total_bytes > 0 {
            if active {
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

        let right_actions = Self::render_row_actions(item, locale, palette, cx);

        let top_row = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(RECORD_CONTENT_GAP_PX))
            .child(
                div()
                    .size(px(RECORD_ICON_PX))
                    .flex_shrink_0()
                    .rounded(px(10.0))
                    .bg(if active {
                        palette.accent_bg
                    } else {
                        palette.surface_subtle
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(dir_icon)
                            .size(px(17.0))
                            .text_color(if active {
                                palette.accent
                            } else {
                                palette.text_secondary
                            }),
                    ),
            )
            .child(
                record_text()
                    .child(record_title(palette).child(summary))
                    .when(!subtitle.is_empty(), |col| {
                        col.child(record_meta(palette).truncate().child(subtitle))
                    }),
            )
            .child(right_actions);

        div()
            .id(SharedString::from(format!("transfer-{}", item.id)))
            .w_full()
            .relative()
            .min_h(px(if active { 84.0 } else { RECORD_HEIGHT_PX }))
            .px(px(RECORD_SIDE_PADDING_PX))
            .py(px(10.0))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(8.0))
            .hover(move |s| s.bg(palette.surface_hover))
            .when(first && active, |r| r.rounded_t(px(RADIUS_CARD_LG)))
            .when(last, |r| r.rounded_b(px(RADIUS_CARD_LG)))
            .when(!first, |row| {
                row.child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(RECORD_TITLE_OFFSET_PX))
                        .right(px(20.0))
                        .h(px(1.0))
                        .bg(palette.border.opacity(0.5)),
                )
            })
            .child(top_row)
            .when(active && item.total_bytes > 0, |row| {
                let ratio =
                    (item.transferred_bytes as f32 / item.total_bytes as f32).clamp(0.0, 1.0);
                row.child(
                    div()
                        .pl(px(RECORD_TITLE_OFFSET_PX - RECORD_SIDE_PADDING_PX))
                        .w_full()
                        .child(ui_progress_bar(ratio, palette)),
                )
            })
            .when_some(item.error.clone(), |row, error| {
                row.child(
                    div()
                        .pl(px(RECORD_TITLE_OFFSET_PX - RECORD_SIDE_PADDING_PX))
                        .text_size(px(FONT_CAPTION))
                        .text_color(palette.danger)
                        .child(error),
                )
            })
    }

    fn render_row_actions(
        item: &FileTransferItem,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> Div {
        let mut actions = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(8.0));

        if item.is_active() {
            let pct_label = if item.total_bytes > 0 && item.transferred_bytes > 0 {
                format!(
                    "{}%",
                    ((item.transferred_bytes as f64 / item.total_bytes as f64) * 100.0)
                        .round()
                        .clamp(0.0, 100.0) as u32
                )
            } else {
                match item.state.as_str() {
                    "waiting" => locale.text("file_share.status_waiting").to_owned(),
                    "sending" => locale.text("file_share.status_sending").to_owned(),
                    "receiving" => locale.text("file_share.status_receiving").to_owned(),
                    other => other.to_owned(),
                }
            };
            actions = actions.child(
                div()
                    .whitespace_nowrap()
                    .text_size(px(FONT_CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_secondary)
                    .child(pct_label),
            );
            if item.can_cancel() {
                let cancel_id = item.id.clone();
                actions = actions.child(
                    ui_icon_button(
                        SharedString::from(format!("btn-cancel-{}", item.id)),
                        IconName::X,
                        palette.text_secondary,
                        locale.text("file_share.cancel_transfer"),
                        false,
                        palette,
                    )
                    .bg(palette.subtle_btn_bg)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cancel_file_transfer(cancel_id.clone(), cx);
                    })),
                );
            }
            return actions;
        }

        match item.state.as_str() {
            "failed" => actions.child(
                ui_danger_pill(locale.text("file_share.status_failed"), palette)
                    .bg(palette.danger_bg.opacity(0.65)),
            ),
            "cancelled" => actions.child(
                div()
                    .whitespace_nowrap()
                    .text_size(px(FONT_CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.device_connection)
                    .child(locale.text("file_share.status_cancelled")),
            ),
            "done" => actions.child(
                div()
                    .whitespace_nowrap()
                    .text_size(px(FONT_CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_muted)
                    .child(locale.text("file_share.status_done")),
            ),
            other => actions.child(
                div()
                    .whitespace_nowrap()
                    .text_size(px(FONT_CAPTION))
                    .text_color(palette.text_muted)
                    .child(other.to_owned()),
            ),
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
