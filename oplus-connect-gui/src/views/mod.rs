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

/// Borrowed projection of the modal controls for one frame.
#[derive(Clone, Copy)]
pub(crate) struct SettingsControls<'a> {
    pub(crate) tab: crate::state::SettingsTab,
    pub(crate) language_menu_open: bool,
    pub(crate) language_trigger: &'a FocusHandle,
    pub(crate) language_scope: &'a FocusHandle,
    pub(crate) language_options: &'a [FocusHandle],
    pub(crate) kms_direction: ExitDirection,
    pub(crate) language: LanguagePreference,
    pub(crate) download_dir_setting: Option<&'a str>,
    pub(crate) saving_download_dir: bool,
    pub expand_cast_fps: &'a Entity<gpui_kit::component::input::InputState>,
    pub expand_cast_bitrate: &'a Entity<gpui_kit::component::input::InputState>,
    pub adaptive: bool,
    pub switches: &'a crate::state::SwitchSprings,
    pub language_progress: f32,
    pub validation: [Option<&'static str>; 2],
}

/// A dirty GPUI child invalidates every cached ancestor. Only cache siblings
/// of the live rows here; each has a definite size from its page layout.
pub(crate) struct WorkspaceRegions {
    sidebar: Entity<Region>,
    targets: Entity<Region>,
    active: Entity<Region>,
    history: Entity<Region>,
}

type RenderRegion =
    fn(&AppState, ThemePalette, &Window, &mut Context<crate::RootView>) -> AnyElement;

struct Region {
    render: RenderRegion,
    root: WeakEntity<crate::RootView>,
    #[cfg(test)]
    renders: usize,
}

impl WorkspaceRegions {
    pub(crate) fn new(cx: &mut Context<crate::RootView>) -> Self {
        use file_transfer_view::FileTransferView;
        let root = cx.entity();
        let mut region = |render: RenderRegion| {
            cx.new(|cx| {
                cx.observe(&root, |_, _, cx| cx.notify()).detach();
                Region {
                    render,
                    root: root.downgrade(),
                    #[cfg(test)]
                    renders: 0,
                }
            })
        };
        Self {
            sidebar: region(|state, palette, window, cx| {
                window_frame::WindowFrame::render_sidebar(
                    state,
                    components::inner_window_radii(window, cx),
                    palette,
                    cx,
                )
                .into_any_element()
            }),
            targets: region(|state, palette, window, cx| {
                FileTransferView::render_targets(state, palette, window, cx).into_any_element()
            }),
            active: region(FileTransferView::render_active),
            history: region(|state, palette, _, cx| {
                FileTransferView::render_history(
                    state,
                    crate::i18n::Locale::current(cx),
                    palette,
                    cx,
                )
                .into_any_element()
            }),
        }
    }

    pub(crate) fn transfers_changed(&self, change: crate::state::TransferChange, cx: &mut App) {
        use crate::state::TransferChange;
        if change != TransferChange::None {
            self.active.update(cx, |_, cx| cx.notify());
        }
        if change == TransferChange::Structure {
            self.history.update(cx, |_, cx| cx.notify());
        }
    }

    #[cfg(test)]
    pub(crate) fn render_counts(&self, cx: &App) -> [usize; 4] {
        [&self.sidebar, &self.targets, &self.active, &self.history].map(|s| s.read(cx).renders)
    }
}

impl Render for Region {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(root) = self.root.upgrade() else {
            return div().into_any_element();
        };
        let palette = crate::theme::Theme::palette(window, cx);
        root.update(cx, |view, cx| {
            (self.render)(&view.state, palette, window, cx)
        })
    }
}

pub struct MainViewProps<'a> {
    pub state: &'a AppState,
    pub(crate) regions: &'a WorkspaceRegions,
    pub kms: &'a crate::kms_session::KmsViewState,
    pub expand_cast: &'a crate::expand_cast_session::ExpandCastViewState,
    pub palette: ThemePalette,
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
            regions,
            kms,
            expand_cast,
            palette,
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
                file_transfer_view::FileTransferView::render(state, regions, palette, window, cx)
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
            // Retain the same focus path when the active page changes.
            .child(
                regions.sidebar.clone().cached(
                    StyleRefinement::default()
                        .w(px(components::SIDEBAR_WIDTH_PX))
                        .h_full()
                        .flex_shrink_0(),
                ),
            )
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
                        crate::i18n::Locale::current(cx),
                    )),
            )
    }
}
