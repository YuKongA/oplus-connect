use super::*;
use crate::views::components::WindowCornersExt;
use gpui_kit::prelude::FluentBuilder;

/// Keep the application model alive across tray closes. Only this loop opens
/// or reactivates the primary window, so concurrent requests are serialized.
pub fn run_windows(
    cx: &mut App,
    commands: mpsc::UnboundedSender<TrayCommand>,
    tray_rx: mpsc::UnboundedReceiver<TrayCommand>,
) {
    let root = cx.new(services::start);
    manage_windows(cx, root, commands, tray_rx);
}

fn manage_windows(
    cx: &mut App,
    root: Entity<RootView>,
    commands: mpsc::UnboundedSender<TrayCommand>,
    mut tray_rx: mpsc::UnboundedReceiver<TrayCommand>,
) {
    cx.subscribe(&root, move |_, _: &ApprovalPending, _| {
        let _ = commands.send(TrayCommand::ApprovalPending);
    })
    .detach();
    let startup = open_main_window(cx, root.clone());
    cx.spawn(async move |app| {
        let (mut window, _) = match startup.await {
            Ok(opened) => opened,
            Err(error) => {
                warn!("cannot open main window: {error:#}");
                app.update(|cx| cx.quit());
                return;
            }
        };
        app.update(|cx| cx.activate(true));

        while let Some(command) = tray_rx.recv().await {
            if matches!(command, TrayCommand::Quit) {
                app.update(|cx| cx.quit());
                break;
            }
            let approval = matches!(command, TrayCommand::ApprovalPending);
            if approval && !app.update(|cx| root.read(cx).state.connection_request.is_some()) {
                continue;
            }
            let toggle = matches!(command, TrayCommand::ToggleMainWindow);
            let existing = app.update(|cx| {
                window.update(cx, |_, window, _| {
                    if approval && window.is_window_active() && window.is_visible() {
                        return false;
                    }
                    #[cfg(target_os = "macos")]
                    if approval && window.is_visible() {
                        window.request_attention();
                        return false;
                    }
                    // GPUI Wayland's request_attention is a no-op. Activation
                    // asks the compositor to focus or mark the window urgent.
                    if toggle && window.is_visible() {
                        window.remove_window();
                        false
                    } else {
                        window.activate_window();
                        true
                    }
                })
            });
            let activate = match existing {
                Ok(activate) => activate,
                Err(_) => {
                    let opening = app.update(|cx| open_main_window(cx, root.clone()));
                    match opening.await {
                        Ok((opened, _)) => {
                            window = opened;
                            true
                        }
                        Err(error) => {
                            warn!("cannot reopen main window: {error:#}");
                            false
                        }
                    }
                }
            };
            if activate {
                app.update(|cx| cx.activate(true));
            }
        }
    })
    .detach();
}

struct MainWindow {
    root: Entity<RootView>,
    title_locale: Locale,
    approval: views::confirm_modal::ConfirmModal,
    transitions: UiTransitions,
}

/// Opens or reattaches the main window without dropping active sharing sessions.
fn open_main_window(
    cx: &mut App,
    root: Entity<RootView>,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<MainWindow>)>> {
    let bounds = Bounds::centered(None, size(px(920.0), px(600.0)), cx);
    let traffic_light_position = {
        #[cfg(target_os = "macos")]
        {
            use views::components::{PAGE_HEADER_HEIGHT_PX, SIDEBAR_PADDING_X_PX};
            const MACOS_TRAFFIC_LIGHT_HEIGHT_PX: f32 = 14.0;
            Some(point(
                px(SIDEBAR_PADDING_X_PX * 2.0),
                px((PAGE_HEADER_HEIGHT_PX - MACOS_TRAFFIC_LIGHT_HEIGHT_PX) / 2.0),
            ))
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    };
    let window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(820.0), px(560.0))),
        window_decorations: (!cfg!(target_os = "macos")).then_some(WindowDecorations::Client),
        window_background: if cfg!(target_os = "linux") {
            WindowBackgroundAppearance::Transparent
        } else {
            WindowBackgroundAppearance::Opaque
        },
        app_id: Some("oplus-connect".into()),
        titlebar: Some(TitlebarOptions {
            title: Some(Locale::current(cx).text("app.title").into()),
            appears_transparent: true,
            traffic_light_position,
        }),
        focus: true,
        show: true,
        ..Default::default()
    };
    gpui_kit::open_window(window_options, cx, move |window, cx| {
        root.read(cx).focus_handle.clone().focus(window, cx);
        cx.new(|cx| {
            cx.observe_window_appearance(window, |_, window, cx| {
                theme::Theme::sync_for_window(window, cx);
                window.refresh();
            })
            .detach();
            MainWindow {
                root,
                title_locale: Locale::current(cx),
                approval: Default::default(),
                transitions: Default::default(),
            }
        })
    })
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = Locale::current(cx);
        let palette = theme::Theme::sync_for_window(window, cx);
        if self.title_locale != locale {
            self.title_locale = locale;
            window.set_window_title(locale.text("app.title"));
        }
        let root = self.root.clone();
        root.update(cx, |workspace, cx| {
            let now = Instant::now();
            let recipient = workspace
                .recipient
                .as_ref()
                .map(|picker| picker.render(palette, window, cx));
            let has_dialog = gpui_kit::component::WindowExt::has_active_dialog(window, cx);
            let pending = workspace.state.connection_request.as_ref();
            self.transitions
                .set_target("dialog", has_dialog, TransitionSpeed::Modal, now);
            self.transitions.set_target(
                "approval",
                pending.is_some() && !has_dialog,
                TransitionSpeed::Modal,
                now,
            );
            self.transitions.animate(now, window, cx);
            let dialog_scrim = self.transitions.progress("dialog");
            let approval = self.approval.render(
                pending,
                self.transitions.progress("approval"),
                palette,
                window,
                cx,
            );
            let inner = views::components::inner_window_radii(window, cx);
            theme::Theme::apply_ui_font(
                div()
                    .id("root-drop-zone")
                    .relative()
                    .track_focus(&workspace.focus_handle)
                    .size_full()
                    .overflow_hidden()
                    .rounded_window_corners(inner),
                cx,
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key != "escape" || this.state.connection_request.is_some() {
                    return;
                }
                if this.recipient.is_some() {
                    cx.stop_propagation();
                    this.finish_recipient(None, window, cx);
                    return;
                }
                if this.state.settings_open {
                    return;
                }
                if this.state.confirm_action.take().is_none() && !this.state.collapse_toolbar() {
                    return;
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .when(workspace.workspace_interactive(), |el| {
                el.drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.border_2().border_color(palette.accent)
                })
                .on_drop(cx.listener(
                    |this, paths: &ExternalPaths, window, cx| {
                        this.drop_files(paths.paths().to_vec(), window, cx);
                    },
                ))
            })
            .child(if workspace.state.active_tab == NavTab::FileTransfer {
                // Progress updates dirty every ancestor. The transfer page caches
                // sibling regions instead of invalidating a cached workspace.
                cx.entity().into_any_element()
            } else {
                cx.entity()
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element()
            })
            .children(workspace.settings_window.as_ref().map(|s| s.panel.clone()))
            .child(workspace.toast.clone())
            .children(recipient)
            .children(approval)
            .when(dialog_scrim > 0.01, |el| {
                el.child(
                    views::components::modal_scrim(palette, dialog_scrim, window, cx)
                        .id("dialog-modal-scrim")
                        .test_support(),
                )
            })
            .into_any_element()
        })
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let toolbar = self.state.toolbar_key();
        self.state.ui_transitions.sync_exclusive_prefix(
            "toolbar:",
            toolbar.as_deref(),
            TransitionSpeed::Popover,
            now,
        );
        if self.state.active_tab != NavTab::DeviceDetail || self.state.settings_open {
            self.state.ui_transitions.clear_prefix("hover:");
        }
        self.state.ui_transitions.animate(now, window, cx);
        views::MainContainer::render(
            views::MainViewProps {
                state: &self.state,
                regions: &self.regions,
                kms: &self.kms,
                expand_cast: &self.expand_cast,
                palette: theme::Theme::palette(window, cx),
            },
            window,
            cx,
        )
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(in crate::app) mod tests;
