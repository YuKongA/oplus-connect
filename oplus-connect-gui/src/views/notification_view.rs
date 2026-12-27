use crate::i18n::Locale;
use crate::state::*;
use crate::theme::ThemePalette;
use crate::views::components::ControlExt;
use crate::views::components::{
    FONT_BODY_COMPACT, FONT_CAPTION, PageLayout, RADIUS_CARD_SM, RECORD_ICON_PX,
    record_delete_button, record_list, record_meta, record_panel_header, record_row,
    record_surface, record_text, record_title, ui_clear_history_button,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

pub struct NotificationView;

impl NotificationView {
    pub fn render(
        state: &AppState,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let layout = PageLayout::for_records(window, cx);
        let rows = state.notification_list_state(window, cx);
        let total_count = state.notification_history.len();
        let confirming_clear = state.is_confirming("clear_notifications");

        let tools = div().when(total_count > 0, |row| {
            row.child(
                PageLayout::actions()
                    .ml_auto()
                    .child(ui_clear_history_button(
                        "btn-clear-notifications",
                        locale.text("notification.clear_all"),
                        locale.text("clipboard.clear_confirm"),
                        confirming_clear,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            if this.state.request_confirm("clear_notifications") {
                                this.state.clear_notifications();
                                this.toast(cx, "history.notifications_cleared");
                            }
                            cx.notify();
                        }),
                    )),
            )
        });

        let item_count = rows.item_count();
        let panel_header = record_panel_header(
            locale.text("notification.history_title"),
            item_count,
            palette,
            None,
        );

        let panel = if item_count == 0 {
            record_surface(palette)
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(panel_header)
                .child(
                    PageLayout::empty_state(
                        IconName::Bell,
                        locale.text("notification.empty"),
                        locale.text("notification.empty_hint"),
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
                                let (row, focus) = this.state.notification_row(index);
                                Self::render_card(row, &focus, index == 0, palette, cx)
                                    .into_any_element()
                            }),
                        )
                        .size_full(),
                    ),
                )
        };

        layout
            .page(locale.text("notification.title"), palette, tools)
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
        item: &NotificationRecord,
        focus: &FocusHandle,
        first: bool,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let key_for_del = item.key.clone();
        let key_for_copy = item.key.clone();
        let app_label = if item.label.is_empty() {
            SharedString::new_static(locale.text("notification.default_app"))
        } else {
            item.label.clone()
        };
        let title_text = if item.title.is_empty() {
            SharedString::new_static(locale.text("notification.default_title"))
        } else {
            item.title.clone()
        };
        let has_body = !item.content.is_empty();

        let icon_el: AnyElement = match &item.icon {
            Some(icon) => div()
                .relative()
                .size(px(RECORD_ICON_PX))
                .flex_shrink_0()
                .rounded(px(RADIUS_CARD_SM))
                .child(
                    img(icon.image().clone())
                        .size_full()
                        .rounded(px(RADIUS_CARD_SM))
                        .object_fit(ObjectFit::Contain),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(RADIUS_CARD_SM))
                        .border_1()
                        .border_color(palette.surface_hover),
                )
                .into_any_element(),
            None => div()
                .size(px(RECORD_ICON_PX))
                .flex_shrink_0()
                .rounded(px(RADIUS_CARD_SM))
                .bg(palette.surface_hover)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::Bell)
                        .size(px(18.0))
                        .text_color(palette.text_secondary),
                )
                .into_any_element(),
        };

        record_row(item.key.clone(), focus, first, palette)
            .control(title_text.clone(), true, palette)
            .py(px(10.0))
            .cursor_pointer()
            .when(has_body, |el| el.items_start())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.state.clear_confirm();
                let Some(row) = this
                    .state
                    .notification_history
                    .iter()
                    .find(|r| r.key == key_for_copy)
                else {
                    return;
                };
                let text = if row.content.is_empty() {
                    row.title.to_string()
                } else {
                    format!("{}\n{}", row.title, row.content)
                };
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                this.toast(cx, "common.copied");
                cx.notify();
            }))
            .child(div().when(has_body, |el| el.mt(px(2.0))).child(icon_el))
            .child(
                record_text()
                    .child(
                        div()
                            .w_full()
                            .h(px(20.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(record_title(palette).child(title_text))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .max_w(px(104.0))
                                            .truncate()
                                            .text_color(palette.text_muted)
                                            .text_size(px(FONT_CAPTION))
                                            .line_height(px(18.0))
                                            .child(app_label),
                                    ),
                            )
                            .child(
                                record_delete_button(
                                    SharedString::from(format!("notif-del-{}", item.key)),
                                    locale.text("notification.delete"),
                                    palette,
                                )
                                .size(px(24.0))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.clear_confirm();
                                        this.state.delete_notification_by_key(&key_for_del);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                record_meta(palette)
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .child(item.timestamp.format("%H:%M:%S").to_string()),
                            ),
                    )
                    .when(has_body, |col| {
                        col.child(
                            div()
                                .w_full()
                                .text_size(px(FONT_BODY_COMPACT))
                                .line_height(px(20.0))
                                .text_color(palette.text_secondary)
                                .child(item.content.clone()),
                        )
                    }),
            )
    }
}
