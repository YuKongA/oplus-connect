use crate::i18n::Locale;
use crate::state::*;
use crate::theme::Theme;
use gpui_kit::assets::IconName;
use gpui_kit::component::TitleBar as KitTitleBar;
use gpui_kit::component::sidebar::{
    Sidebar as KitSidebar, SidebarGroup, SidebarMenu, SidebarMenuItem,
};
use gpui_kit::*;

pub struct WindowFrame;
impl WindowFrame {
    pub fn render_titlebar(
        _state: &AppState,
        _window: &mut Window,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let title_content = div()
            .id("titlebar-content")
            .flex()
            .items_center()
            .gap(px(8.0))
            .min_w_0()
            .child(img("logo.png").size(px(18.0)).rounded(px(3.0)))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(Theme::text_primary())
                    .child(locale.text("app.title")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(Theme::text_muted())
                    .child(crate::APP_VERSION),
            );

        KitTitleBar::new().child(title_content)
    }

    pub fn render_sidebar(
        state: &AppState,
        _window: &mut Window,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let online = state
            .known_devices
            .iter()
            .filter(|device| device.is_connected)
            .count();
        KitSidebar::new("app-sidebar")
            .w_full()
            .border_0()
            .collapsible(false)
            .child(
                SidebarGroup::new(locale.text("sidebar.navigation")).child(
                    SidebarMenu::new()
                        .child(Self::nav_item(
                            NavTab::DeviceDetail,
                            IconName::Monitor,
                            locale.text("devices.title"),
                            Some(online),
                            state.active_tab == NavTab::DeviceDetail,
                            cx,
                        ))
                        .child(Self::nav_item(
                            NavTab::FileTransfer,
                            IconName::ArrowLeftRight,
                            locale.text("file_share.section_title"),
                            Some(state.file_transfers.len()),
                            state.active_tab == NavTab::FileTransfer,
                            cx,
                        ))
                        .child(Self::nav_item(
                            NavTab::Clipboard,
                            IconName::Clipboard,
                            locale.text("clipboard.title"),
                            Some(state.clipboard_history.len()),
                            state.active_tab == NavTab::Clipboard,
                            cx,
                        ))
                        .child(Self::nav_item(
                            NavTab::Notifications,
                            IconName::Bell,
                            locale.text("notification.title"),
                            Some(state.notification_history.len()),
                            state.active_tab == NavTab::Notifications,
                            cx,
                        ))
                        .child(Self::nav_item(
                            NavTab::Settings,
                            IconName::Settings,
                            locale.text("sidebar.settings"),
                            None,
                            state.active_tab == NavTab::Settings,
                            cx,
                        )),
                ),
            )
            .footer(Self::render_daemon_status(state, locale))
    }

    fn render_daemon_status(state: &AppState, locale: Locale) -> impl IntoElement {
        let (status_color, status_label) = if state.daemon_running {
            (Theme::success(), "sidebar.daemon_running")
        } else if state.daemon_starting {
            (Theme::warning(), "sidebar.daemon_starting")
        } else {
            (Theme::danger(), "sidebar.daemon_stopped")
        };

        div()
            .id("sidebar-daemon-status")
            .w_full()
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(8.0))
            .py(px(6.0))
            .rounded_lg()
            .bg(Theme::bg_card_hover())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(Theme::text_secondary())
                    .child(locale.text("sidebar.daemon")),
            )
            .child(
                // The dot alone carries the state; the label stays for a11y.
                div()
                    .id("sidebar-daemon-status-dot")
                    .size(px(8.0))
                    .rounded_full()
                    .bg(status_color)
                    .flex_shrink_0()
                    .aria_label(locale.text(status_label)),
            )
    }

    fn nav_item(
        tab: NavTab,
        icon: IconName,
        label: &'static str,
        badge_count: Option<usize>,
        is_active: bool,
        cx: &mut Context<crate::RootView>,
    ) -> SidebarMenuItem {
        let item = SidebarMenuItem::new(label)
            .icon(icon)
            .active(is_active)
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.state.active_tab = tab;
                cx.notify();
            }));

        if let Some(count) = badge_count.filter(|count| *count > 0 || tab == NavTab::DeviceDetail) {
            item.suffix(move |_, _| {
                div()
                    .px(px(6.0))
                    .rounded_full()
                    .text_xs()
                    .text_color(Theme::text_muted())
                    .child(if count > 99 {
                        "99+".to_string()
                    } else {
                        count.to_string()
                    })
            })
        } else {
            item
        }
    }
}
