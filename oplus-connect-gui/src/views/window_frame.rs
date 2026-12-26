use crate::i18n::Locale;
use crate::state::*;
use crate::theme::ThemePalette;
#[cfg(not(target_os = "macos"))]
use crate::views::components::FONT_BODY_LG;
use crate::views::components::{
    FONT_BODY_COMPACT, FONT_CAPTION_COMPACT, PAGE_HEADER_HEIGHT_PX, RADIUS_CARD_SM,
    SIDEBAR_ITEM_HEIGHT_PX, SIDEBAR_PADDING_X_PX, SIDEBAR_WIDTH_PX, WindowDragExt,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

pub struct WindowFrame;

impl WindowFrame {
    /// Full-height seamless left sidebar (174px, white in light mode / dark slate
    /// in dark mode). Top drag area centers native traffic lights on macOS and
    /// shows the app brand header on platforms with right-aligned window controls;
    /// bottom footer opens Settings and shows a subtle status dot when attention
    /// is needed.
    pub fn render_sidebar(
        state: &AppState,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let notif_count = state.notification_history.len();

        div()
            .id("left-sidebar-pane")
            .relative()
            .w(px(SIDEBAR_WIDTH_PX))
            .flex_shrink_0()
            .h_full()
            .bg(palette.sidebar_surface())
            .pb(px(SIDEBAR_PADDING_X_PX))
            .flex()
            .flex_col()
            .justify_between()
            .on_mouse_down(MouseButton::Right, |e, window, _| {
                window.show_window_menu(e.position);
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(Self::render_header(locale, palette))
                    .child(
                        div()
                            .w_full()
                            .px(px(SIDEBAR_PADDING_X_PX))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(Self::nav_item(
                                "sb-devices",
                                NavTab::DeviceDetail,
                                IconName::Monitor,
                                locale.text("devices.title"),
                                None,
                                state.active_tab == NavTab::DeviceDetail,
                                palette,
                                cx,
                            ))
                            .child(Self::nav_item(
                                "sb-notifications",
                                NavTab::Notifications,
                                IconName::Bell,
                                locale.text("notification.title"),
                                (notif_count > 0).then_some(notif_count),
                                state.active_tab == NavTab::Notifications,
                                palette,
                                cx,
                            ))
                            .child(Self::nav_item(
                                "sb-clipboard",
                                NavTab::Clipboard,
                                IconName::Clipboard,
                                locale.text("clipboard.title"),
                                None,
                                state.active_tab == NavTab::Clipboard,
                                palette,
                                cx,
                            ))
                            .child(Self::nav_item(
                                "sb-file-transfer",
                                NavTab::FileTransfer,
                                IconName::ArrowLeftRight,
                                locale.text("file_share.section_title"),
                                None,
                                state.active_tab == NavTab::FileTransfer,
                                palette,
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .px(px(SIDEBAR_PADDING_X_PX))
                    .child(Self::render_footer(state, locale, palette, cx)),
            )
    }

    fn render_header(
        #[cfg_attr(target_os = "macos", allow(unused_variables))] locale: Locale,
        #[cfg_attr(target_os = "macos", allow(unused_variables))] palette: ThemePalette,
    ) -> Stateful<Div> {
        let header = div()
            .id("left-sidebar-drag-area")
            .w_full()
            .h(px(PAGE_HEADER_HEIGHT_PX))
            .flex_shrink_0()
            .window_drag_area();

        #[cfg(target_os = "macos")]
        {
            header
        }

        #[cfg(not(target_os = "macos"))]
        {
            header
                .pl(px(SIDEBAR_PADDING_X_PX * 2.0))
                .pr(px(12.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .size(px(20.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            img("logo.png")
                                .size(px(20.0))
                                .object_fit(ObjectFit::Contain),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(FONT_BODY_LG))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(locale.text("app.title")),
                )
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn nav_item(
        id: &'static str,
        tab: NavTab,
        icon: IconName,
        label: &'static str,
        badge_count: Option<usize>,
        selected: bool,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let active_bg = palette.selection_overlay;
        let hover_bg = palette.sidebar_item_hover_bg;
        let text_col = if selected {
            palette.text_primary
        } else {
            palette.sidebar_item_fg
        };
        let icon_col = if selected {
            palette.text_primary
        } else {
            palette.sidebar_item_icon_fg
        };

        div()
            .id(id)
            .w_full()
            .h(px(SIDEBAR_ITEM_HEIGHT_PX))
            .px(px(SIDEBAR_PADDING_X_PX))
            .rounded(px(RADIUS_CARD_SM))
            .bg(if selected {
                active_bg
            } else {
                transparent_black()
            })
            .cursor_pointer()
            .aria_label(label)
            .hover(move |s| if selected { s } else { s.bg(hover_bg) })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.state.active_tab = tab;
                this.state.clear_confirm();
                this.focus_root(window, cx);
                cx.notify();
            }))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .min_w_0()
                    .child(
                        div()
                            .size(px(20.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(icon).size(px(17.0)).text_color(icon_col)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(FONT_BODY_COMPACT))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(text_col)
                            .child(label),
                    ),
            )
            .when_some(badge_count, |el, count| {
                el.child(
                    div()
                        .pr(px(2.0))
                        .text_size(px(FONT_CAPTION_COMPACT))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_muted)
                        .child(if count > 99 {
                            "99+".to_string()
                        } else {
                            count.to_string()
                        }),
                )
            })
    }

    /// Minimal bottom Settings entry aligned with the primary navigation items.
    /// Surfaces a subtle indicator dot only when the daemon is not yet running;
    /// full daemon status lives in Settings -> About.
    fn render_footer(
        state: &AppState,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let hover_bg = palette.sidebar_item_hover_bg;
        let active_bg = palette.selection_overlay;
        let is_open = state.settings_open;
        let text_col = if is_open {
            palette.text_primary
        } else {
            palette.sidebar_item_fg
        };
        let icon_col = if is_open {
            palette.text_primary
        } else {
            palette.sidebar_item_icon_fg
        };
        let alert_dot = if state.daemon_running {
            None
        } else if state.daemon_starting {
            Some((palette.warning, "sidebar.daemon_starting"))
        } else {
            Some((palette.danger, "sidebar.daemon_stopped"))
        };

        div()
            .id("sidebar-settings-footer")
            .w_full()
            .h(px(SIDEBAR_ITEM_HEIGHT_PX))
            .px(px(SIDEBAR_PADDING_X_PX))
            .rounded(px(RADIUS_CARD_SM))
            .bg(if is_open {
                active_bg
            } else {
                transparent_black()
            })
            .cursor_pointer()
            .aria_label(locale.text("sidebar.settings"))
            .hover(move |s| if is_open { s } else { s.bg(hover_bg) })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_settings(window, cx);
            }))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .min_w_0()
                    .child(
                        div()
                            .size(px(20.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::Settings)
                                    .size(px(17.0))
                                    .text_color(icon_col),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(FONT_BODY_COMPACT))
                            .font_weight(if is_open {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(text_col)
                            .child(locale.text("sidebar.settings")),
                    ),
            )
            .when_some(alert_dot, |el, (color, label_key)| {
                el.child(
                    div()
                        .id("sidebar-daemon-status-dot")
                        .size(px(7.0))
                        .rounded_full()
                        .bg(color)
                        .flex_shrink_0()
                        .aria_label(locale.text(label_key)),
                )
            })
    }

    /// 8-way resize hit zones for client-decorated windows on Linux / Windows.
    #[cfg(not(target_os = "macos"))]
    pub fn render_resize_handles() -> [Stateful<Div>; 8] {
        let edge_strip = |id: &'static str,
                          edge: ResizeEdge,
                          cursor: CursorStyle,
                          builder: fn(Stateful<Div>) -> Stateful<Div>| {
            builder(div().id(id).absolute().cursor(cursor).on_mouse_down(
                MouseButton::Left,
                move |_, window, cx| {
                    cx.stop_propagation();
                    window.start_window_resize(edge);
                },
            ))
        };
        [
            edge_strip(
                "resize-top",
                ResizeEdge::Top,
                CursorStyle::ResizeUpDown,
                |d| d.top_0().left(px(10.0)).right(px(10.0)).h(px(5.0)),
            ),
            edge_strip(
                "resize-bottom",
                ResizeEdge::Bottom,
                CursorStyle::ResizeUpDown,
                |d| d.bottom_0().left(px(10.0)).right(px(10.0)).h(px(5.0)),
            ),
            edge_strip(
                "resize-left",
                ResizeEdge::Left,
                CursorStyle::ResizeLeftRight,
                |d| d.left_0().top(px(10.0)).bottom(px(10.0)).w(px(5.0)),
            ),
            edge_strip(
                "resize-right",
                ResizeEdge::Right,
                CursorStyle::ResizeLeftRight,
                |d| d.right_0().top(px(10.0)).bottom(px(10.0)).w(px(5.0)),
            ),
            edge_strip(
                "resize-tl",
                ResizeEdge::TopLeft,
                CursorStyle::ResizeUpLeftDownRight,
                |d| d.top_0().left_0().w(px(10.0)).h(px(10.0)),
            ),
            edge_strip(
                "resize-tr",
                ResizeEdge::TopRight,
                CursorStyle::ResizeUpRightDownLeft,
                |d| d.top_0().right_0().w(px(10.0)).h(px(10.0)),
            ),
            edge_strip(
                "resize-bl",
                ResizeEdge::BottomLeft,
                CursorStyle::ResizeUpRightDownLeft,
                |d| d.bottom_0().left_0().w(px(10.0)).h(px(10.0)),
            ),
            edge_strip(
                "resize-br",
                ResizeEdge::BottomRight,
                CursorStyle::ResizeUpLeftDownRight,
                |d| d.bottom_0().right_0().w(px(10.0)).h(px(10.0)),
            ),
        ]
    }
}
