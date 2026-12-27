use crate::i18n::{Locale, tr};
use crate::state::*;
use crate::theme::ThemePalette;
use crate::views::components::ControlExt;
use crate::views::components::{
    PageLayout, RADIUS_CARD_SM, RECORD_ICON_PX, SegmentedOption, SegmentedSize, UiButtonVariant,
    record_delete_button, record_list, record_meta, record_panel_header, record_row,
    record_surface, record_text, record_title, ui_clear_history_button, ui_icon_button,
    ui_pill_button, ui_segmented_control,
};
use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

pub struct ClipboardView;

impl ClipboardView {
    pub fn render(
        state: &AppState,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let layout = PageLayout::for_records(window, cx);
        let rows = state.clipboard_list_state(window, cx);
        let has_clearable_records = state
            .clipboard_history
            .iter()
            .any(|record| !record.is_favorite);
        let has_connected_device = state.ready_recipients().next().is_some();
        let confirming_clear = state.is_confirming("clear_clipboard");

        let tools = div().child(
            PageLayout::actions()
                .ml_auto()
                .when(has_connected_device, |el| {
                    el.child(
                        ui_pill_button(
                            "btn-clipboard-send-image",
                            IconName::Image,
                            locale.text("file_share.send_clipboard_image"),
                            UiButtonVariant::Subtle,
                            false,
                            palette,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.state.clear_confirm();
                            this.send_clipboard_image(window, cx);
                        })),
                    )
                })
                .when(has_clearable_records, |el| {
                    el.child(ui_clear_history_button(
                        "btn-clear-clipboards",
                        locale.text("clipboard.clear_history"),
                        locale.text("clipboard.clear_confirm"),
                        confirming_clear,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            if this.state.request_confirm("clear_clipboard") {
                                this.state.clear_clipboard_records();
                                this.toast(cx, "history.clipboard_cleared");
                            }
                            cx.notify();
                        }),
                    ))
                }),
        );

        let filters = ui_segmented_control(
            SegmentedSize::PageInline,
            palette,
            [
                (ClipboardFilter::All, "clipboard.filter.all", "clip-all"),
                (
                    ClipboardFilter::Favorites,
                    "clipboard.filter.favorites",
                    "clip-fav",
                ),
                (
                    ClipboardFilter::Local,
                    "clipboard.filter.desktop",
                    "clip-local",
                ),
                (
                    ClipboardFilter::Remote,
                    "clipboard.filter.mobile",
                    "clip-remote",
                ),
            ]
            .into_iter()
            .map(|(filter, key, id)| SegmentedOption {
                id: id.into(),
                label: locale.text(key).into(),
                selected: state.clipboard_filter == filter,
                on_click: Box::new(cx.listener(move |this, _, _, cx| {
                    if this.state.clipboard_filter != filter {
                        this.state.clipboard_filter = filter;
                        this.state.clear_confirm();
                        cx.notify();
                    }
                })),
            })
            .collect(),
        );

        let item_count = rows.item_count();
        let panel_header = record_panel_header(
            locale.text("clipboard.history_title"),
            item_count,
            palette,
            Some(filters.into_any_element()),
        );

        let panel = if item_count == 0 {
            record_surface(palette)
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(panel_header)
                .child(
                    PageLayout::empty_state(
                        IconName::Clipboard,
                        locale.text("clipboard.empty"),
                        locale.text("clipboard.empty_hint"),
                        palette,
                    )
                    .py(px(36.0)),
                )
        } else {
            record_surface(palette)
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(panel_header)
                .child(
                    record_list(cx).child(
                        list(
                            rows,
                            cx.processor(move |this, index, _, cx| {
                                let (row, focus) = this.state.clipboard_row(index);
                                Self::render_card(row, &focus, index == 0, &this.state, palette, cx)
                                    .into_any_element()
                            }),
                        )
                        .size_full(),
                    ),
                )
        };

        layout
            .page(locale.text("clipboard.title"), palette, tools)
            .bg(palette.list_canvas)
            .child(
                PageLayout::body()
                    .px(layout.inset)
                    .pb(px(20.0))
                    .flex()
                    .flex_col()
                    .child(panel),
            )
    }

    fn render_card(
        record: &ClipboardRecord,
        focus: &FocusHandle,
        first: bool,
        state: &AppState,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let is_favorite = record.is_favorite;
        let id_for_fav = record.id.clone();
        let id_for_del = record.id.clone();
        let id_for_copy = record.id.clone();

        let (source_icon, source_label) = match &record.source {
            ClipboardSource::Local => (
                super::device_artwork("devices/pc.svg", px(22.0)).into_any_element(),
                SharedString::new_static(locale.text("clipboard.this_computer")),
            ),
            ClipboardSource::Remote { device_id, name } => {
                let kind = device_id
                    .as_ref()
                    .and_then(|id| {
                        state
                            .known_devices
                            .iter()
                            .find(|device| device.device_id.eq_ignore_ascii_case(id.as_str()))
                    })
                    .map_or(DeviceKind::Unknown, DeviceInfo::kind);
                (
                    super::device_icon(kind, px(22.0), palette.text_muted),
                    name.clone()
                        .unwrap_or_else(|| SharedString::new_static(locale.text("device.mobile"))),
                )
            }
        };

        let metadata_key = if record.char_count == 1 {
            "clipboard.metadata_one"
        } else {
            "clipboard.metadata_many"
        };
        let meta_detail = tr!(
            locale,
            metadata_key,
            time = record.timestamp.format("%H:%M:%S"),
            count = record.char_count,
        );
        let meta_line = format!("{source_label} · {meta_detail}");

        record_row(record.id.clone(), focus, first, palette)
            .control(locale.text("clipboard.copy_content"), true, palette)
            .py(px(10.0))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.state.clear_confirm();
                let Some(row) = this
                    .state
                    .clipboard_history
                    .iter()
                    .find(|r| r.id == id_for_copy)
                else {
                    return;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(row.content.to_string()));
                this.toast(cx, "common.copied");
                cx.notify();
            }))
            .child(
                div()
                    .size(px(RECORD_ICON_PX))
                    .flex_shrink_0()
                    .rounded(px(RADIUS_CARD_SM))
                    .bg(palette.surface_subtle)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(source_icon),
            )
            .child(
                record_text()
                    .child(record_title(palette).child(record.preview.clone()))
                    .child(record_meta(palette).truncate().child(meta_line)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        ui_icon_button(
                            SharedString::from(format!("fav-{}", record.id)),
                            if is_favorite {
                                IconName::StarFill
                            } else {
                                IconName::Star
                            },
                            if is_favorite {
                                palette.favorite_star
                            } else {
                                palette.text_muted
                            },
                            locale.text(if is_favorite {
                                "clipboard.unfavorite"
                            } else {
                                "clipboard.favorite"
                            }),
                            false,
                            palette,
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.clear_confirm();
                            this.state.toggle_clipboard_favorite(&id_for_fav);
                            cx.notify();
                        })),
                    )
                    .child(
                        record_delete_button(
                            SharedString::from(format!("del-{}", record.id)),
                            locale.text("clipboard.delete_record"),
                            palette,
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.clear_confirm();
                            this.state.delete_clipboard_record(&id_for_del);
                            cx.notify();
                        })),
                    ),
            )
    }
}
