pub mod cast_window;
pub mod clipboard_view;
pub mod components;
pub mod confirm_modal;
pub mod device_detail_view;
pub mod file_transfer_view;
pub mod notification_view;
pub mod settings_view;
pub mod window_frame;

use crate::i18n::LanguagePreference;
use crate::kms_settings::ExitDirection;
use crate::state::{AppState, DeviceKind, NavTab};
use crate::theme::ThemePalette;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

fn device_icon(kind: DeviceKind, size: Pixels, fallback_color: Hsla) -> AnyElement {
    let path = match kind {
        DeviceKind::Phone => "devices/phone.svg",
        DeviceKind::Tablet => "devices/pad.svg",
        DeviceKind::Unknown => {
            return Icon::new(IconName::Smartphone)
                .size(size)
                .text_color(fallback_color)
                .into_any_element();
        }
    };
    device_artwork(path, size).into_any_element()
}

fn device_artwork(path: &'static str, size: Pixels) -> impl IntoElement {
    img(path).size(size).object_fit(ObjectFit::Contain)
}

/// Widgets the root view owns so the settings modal can drive them.
#[derive(Clone, Copy)]
pub struct SettingsControls<'a> {
    pub(crate) kms_direction: ExitDirection,
    pub(crate) language: LanguagePreference,
    pub(crate) download_dir_setting: Option<&'a str>,
    pub expand_cast_fps: &'a Entity<gpui_kit::component::input::InputState>,
    pub expand_cast_bitrate: &'a Entity<gpui_kit::component::input::InputState>,
    pub adaptive: bool,
    pub validation: [Option<&'static str>; 2],
}

pub struct MainViewProps<'a> {
    pub state: &'a AppState,
    pub kms: &'a crate::kms_session::KmsViewState,
    pub expand_cast: &'a crate::expand_cast_session::ExpandCastViewState,
    pub controls: Option<SettingsControls<'a>>,
    pub palette: ThemePalette,
    pub toast: Option<SharedString>,
}

pub struct MainContainer;

impl MainContainer {
    pub fn render(
        props: MainViewProps<'_>,
        window: &mut Window,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let MainViewProps {
            state,
            kms,
            expand_cast,
            controls,
            palette,
            toast,
        } = props;

        let active_view: AnyElement = match state.active_tab {
            NavTab::DeviceDetail => device_detail_view::DeviceDetailView::render(
                state,
                kms,
                expand_cast,
                palette,
                window,
                cx,
            )
            .into_any_element(),
            NavTab::Clipboard => {
                clipboard_view::ClipboardView::render(state, palette, window, cx).into_any_element()
            }
            NavTab::FileTransfer => {
                file_transfer_view::FileTransferView::render(state, palette, window, cx)
                    .into_any_element()
            }
            NavTab::Notifications => {
                notification_view::NotificationView::render(state, palette, window, cx)
                    .into_any_element()
            }
        };

        let inner = components::inner_window_radii(window, cx);

        div()
            .relative()
            .size_full()
            .rounded_tl(inner.top_left)
            .rounded_tr(inner.top_right)
            .rounded_bl(inner.bottom_left)
            .rounded_br(inner.bottom_right)
            .bg(palette.bg_canvas)
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(window_frame::WindowFrame::render_sidebar(
                state, inner, palette, cx,
            ))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .rounded_tr(inner.top_right)
                    .rounded_br(inner.bottom_right)
                    .bg(palette.bg_canvas)
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(active_view),
                    )
                    .child(components::ui_floating_window_controls(
                        "float-win",
                        palette,
                        window,
                    )),
            )
            .when(
                state.ui_transitions.progress("modal:settings") > 0.01,
                |el| {
                    let modal_t = state.ui_transitions.progress("modal:settings");
                    el.children(controls.map(|ctrl| {
                        settings_view::SettingsView::render(
                            state, ctrl, modal_t, palette, window, cx,
                        )
                    }))
                },
            )
            .when_some(toast, |el, msg| {
                let toast_t = state.ui_transitions.progress("popover:toast");
                el.when(toast_t > 0.01, |el| {
                    el.child(components::render_feedback_toast(msg, toast_t, palette))
                })
            })
    }
}
