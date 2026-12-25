pub mod cast_window;
pub mod clipboard_view;
pub mod confirm_modal;
pub mod device_detail_view;
pub mod file_transfer_view;
pub mod notification_view;
pub mod settings_view;
pub mod window_frame;

use crate::i18n::LanguagePreference;
use crate::kms_settings::ExitDirection;
use crate::state::{AppState, DeviceKind, NavTab};
use crate::theme::Theme;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_kit::component::select::SelectState;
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

#[derive(Clone)]
pub(crate) struct SettingChoice<T> {
    pub(crate) value: T,
    pub(crate) label: &'static str,
}

impl<T: Clone + PartialEq> SearchableListItem for SettingChoice<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.label.into()
    }

    fn value(&self) -> &T {
        &self.value
    }
}

pub(crate) type SettingsSelect<T> = SelectState<SearchableVec<T>>;

/// Widgets the root view owns so the settings page can drive them.
#[derive(Clone, Copy)]
pub struct SettingsControls<'a> {
    pub(crate) codec: &'a Entity<SettingsSelect<&'static str>>,
    pub(crate) kms_direction: &'a Entity<SettingsSelect<SettingChoice<ExitDirection>>>,
    pub(crate) language: &'a Entity<SettingsSelect<SettingChoice<LanguagePreference>>>,
    pub expand_cast_fps: &'a Entity<gpui_kit::component::input::InputState>,
    pub expand_cast_bitrate: &'a Entity<gpui_kit::component::input::InputState>,
    pub adaptive: bool,
    pub validation: [Option<&'static str>; 2],
}

pub struct MainContainer;

impl MainContainer {
    pub fn render(
        state: &AppState,
        kms: &crate::kms_session::KmsViewState,
        expand_cast: &crate::expand_cast_session::ExpandCastViewState,
        controls: Option<SettingsControls<'_>>,
        window: &mut Window,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let active_view: AnyElement = match state.active_tab {
            NavTab::Clipboard => {
                clipboard_view::ClipboardView::render(state, window, cx).into_any_element()
            }
            NavTab::Notifications => {
                notification_view::NotificationView::render(state, window, cx).into_any_element()
            }
            NavTab::DeviceDetail => {
                device_detail_view::DeviceDetailView::render(state, kms, expand_cast, window, cx)
                    .into_any_element()
            }
            NavTab::FileTransfer => {
                file_transfer_view::FileTransferView::render(state, window, cx).into_any_element()
            }
            NavTab::Settings => settings_view::SettingsView::render(
                state,
                controls.expect("settings controls"),
                window,
                cx,
            )
            .into_any_element(),
        };

        div()
            .size_full()
            .bg(Theme::bg_base())
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(window_frame::WindowFrame::render_titlebar(
                state, window, cx,
            ))
            .child(
                div().flex_1().min_h_0().overflow_hidden().child(
                    h_resizable("main-sidebar-split")
                        .child(
                            resizable_panel()
                                .size(px(230.0))
                                .size_range(px(200.0)..px(360.0))
                                .fixed()
                                .child(window_frame::WindowFrame::render_sidebar(
                                    state, window, cx,
                                )),
                        )
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(active_view),
                            ),
                        ),
                ),
            )
    }
}
