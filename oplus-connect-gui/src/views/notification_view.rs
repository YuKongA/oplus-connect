use crate::i18n::Locale;
use crate::state::*;
use crate::theme::ThemePalette;
use crate::views::components::ControlExt;
use crate::views::components::{
    FONT_BODY_COMPACT, FONT_BODY_LG, FONT_CAPTION, PageLayout, RADIUS_CARD_SM, RECORD_ICON_PX,
    record_block_button, record_delete_button, record_list, record_meta, record_panel_header,
    record_remove_button, record_row, record_surface, record_text, record_title,
    ui_clear_history_button,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

fn blocked_app_icon(
    state: &AppState,
    app: &BlockedNotificationApp,
    cx: &mut Context<crate::RootView>,
) -> Option<std::sync::Arc<crate::icons::NotificationIcon>> {
    if let Some(cached) = state.blocked_icons.borrow().get(&app.package) {
        return Some(cached.clone());
    }
    let icon = app
        .icon
        .as_deref()
        .and_then(|encoded| crate::icons::NotificationIcons::default().decode(encoded))
        .or_else(|| {
            state
                .notification_history
                .iter()
                .find(|record| {
                    record.icon.is_some() && record.pkg.eq_ignore_ascii_case(&app.package)
                })
                .and_then(|record| record.icon.clone())
        });
    if let Some(icon) = &icon {
        icon.attach(cx);
        // Do not cache a miss: a later notification may supply the icon.
        state
            .blocked_icons
            .borrow_mut()
            .insert(app.package.clone(), icon.clone());
    }
    icon
}

fn notification_icon(
    icon: Option<&std::sync::Arc<crate::icons::NotificationIcon>>,
    palette: ThemePalette,
) -> AnyElement {
    match icon {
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
    }
}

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
        let total_count = state.visible_notification_count();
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
                                this.clear_notifications(cx);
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

        let blocked_expanded = state.blocked_apps_expanded;
        let blocked_title = locale.text("notification.blocked_title");
        let blocked_count = state.notification_blocklist.len();
        let blocked_action = locale.text(if blocked_expanded {
            "notification.blocked_hide"
        } else {
            "notification.blocked_show"
        });
        let blocked_chevron = div()
            .size(px(28.0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                Icon::new(if blocked_expanded {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .size(px(16.0))
                .text_color(palette.text_secondary),
            );
        let blocked_panel =
            record_surface(palette)
                .mb(px(12.0))
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(
                    record_panel_header(
                        blocked_title,
                        blocked_count,
                        palette,
                        Some(blocked_chevron.into_any_element()),
                    )
                    .id("toggle-blocked-apps")
                    .control(
                        format!("{blocked_title} ({blocked_count}) — {blocked_action}"),
                        true,
                        palette,
                    )
                    .aria_expanded(blocked_expanded)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.blocked_apps_expanded = !this.state.blocked_apps_expanded;
                        cx.notify();
                    })),
                )
                .when(blocked_expanded, |el| {
                    el.child(
                        div()
                            .id("blocked-apps-scroll")
                            .w_full()
                            .max_h(px(176.0))
                            .overflow_y_scroll()
                            .child(div().pb(px(8.0)).children(
                                state.notification_blocklist.iter().enumerate().map(
                                    |(idx, app)| {
                                        let label = if app.label.trim().is_empty() {
                                            SharedString::new_static(
                                                locale.text("notification.default_app"),
                                            )
                                        } else {
                                            SharedString::from(app.label.clone())
                                        };
                                        let icon = blocked_app_icon(state, app, cx);
                                        let last = idx + 1 == state.notification_blocklist.len();
                                        let button_id = format!("unblock-{}", app.package);
                                        let package = app.package.clone();
                                        div()
                                            .group("blocked-app-row")
                                            .relative()
                                            .w_full()
                                            .h(px(56.0))
                                            .px(px(16.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(12.0))
                                            .hover(move |s| s.bg(palette.surface_hover))
                                            .when(!last, |row| {
                                                row.child(
                                                    div()
                                                        .absolute()
                                                        .bottom_0()
                                                        .left_0()
                                                        .right_0()
                                                        .h(px(1.0))
                                                        .bg(palette.border.opacity(0.5)),
                                                )
                                            })
                                            .child(notification_icon(icon.as_ref(), palette))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_size(px(FONT_BODY_LG))
                                                            .line_height(px(20.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(palette.text_primary)
                                                            .child(label.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .max_w(px(160.0))
                                                            .truncate()
                                                            .text_size(px(FONT_CAPTION))
                                                            .line_height(px(18.0))
                                                            .text_color(palette.text_muted)
                                                            .child(app.package.clone()),
                                                    ),
                                            )
                                            .child(
                                                record_remove_button(
                                                    SharedString::from(button_id),
                                                    locale.text("notification.unblock"),
                                                    palette,
                                                )
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.unblock_notification_app(&package, cx);
                                                })),
                                            )
                                    },
                                ),
                            )),
                    )
                });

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
                    .when(!state.notification_blocklist.is_empty(), |el| {
                        el.child(blocked_panel)
                    })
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
        let key_for_block = item.key.clone();
        let pkg_for_block = item.pkg.to_string();
        let label_for_block = item.label.to_string();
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

        let icon_el = notification_icon(item.icon.as_ref(), palette);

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
                            .when(!item.pkg.is_empty(), |row| {
                                row.child(
                                    record_block_button(
                                        SharedString::from(format!(
                                            "notif-block-{}",
                                            key_for_block
                                        )),
                                        locale.text("notification.block_app"),
                                        palette,
                                    )
                                    .size(px(24.0))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.block_notification_app(
                                                pkg_for_block.clone(),
                                                label_for_block.clone(),
                                                cx,
                                            );
                                        },
                                    )),
                                )
                            })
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
                                        this.delete_notification(&key_for_del, cx);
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
