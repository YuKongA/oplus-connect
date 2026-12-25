use crate::client::DaemonClient;
use crate::diagnostic;
use crate::expand_cast_session::{ExpandCastPhase, ExpandCastViewState};
use crate::i18n::{Locale, tr};
use crate::kms_session::{KmsPhase, KmsViewState};
use crate::state::*;
use crate::theme::Theme;
use gpui_kit::assets::IconName;
use gpui_kit::component::Disableable;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::*;

pub struct DeviceDetailView;

impl DeviceDetailView {
    pub fn render(
        state: &AppState,
        kms: &KmsViewState,
        expand_cast: &ExpandCastViewState,
        _window: &mut Window,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let device_count = state.known_devices.len();
        let connected_count = state
            .known_devices
            .iter()
            .filter(|device| device.is_connected)
            .count();
        div()
            .id("device-detail-scroll")
            .flex_1()
            .h_full()
            .overflow_y_scroll()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::BOLD)
                            .text_color(Theme::text_primary())
                            .child(locale.text("devices.title")),
                    )
                    .child(div().text_xs().text_color(Theme::text_muted()).child(
                        if device_count == 0 {
                            locale.text("devices.none_connected").to_owned()
                        } else {
                            tr!(
                                locale,
                                "devices.summary",
                                connected = connected_count,
                                saved = device_count,
                            )
                        },
                    )),
            )
            .child(if state.known_devices.is_empty() {
                Self::render_no_device_view(locale).into_any_element()
            } else {
                let offline_count = device_count - connected_count;
                let mut groups =
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(16.0))
                        .child(Self::render_device_group(
                            state,
                            kms,
                            expand_cast,
                            cx,
                            true,
                            connected_count,
                        ));
                if offline_count > 0 {
                    groups = groups.child(Self::render_device_group(
                        state,
                        kms,
                        expand_cast,
                        cx,
                        false,
                        offline_count,
                    ));
                }
                groups.into_any_element()
            })
    }

    fn render_device_group(
        state: &AppState,
        kms: &KmsViewState,
        expand_cast: &ExpandCastViewState,
        cx: &mut Context<crate::RootView>,
        connected: bool,
        count: usize,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let title = locale.text(if connected {
            "device.connected"
        } else {
            "devices.offline"
        });
        let mut list = div().flex().flex_col().gap(px(8.0)).child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(Theme::text_secondary())
                .child(tr!(
                    locale,
                    "devices.group_count",
                    title = title,
                    count = count
                )),
        );
        if count == 0 {
            return list.child(
                div()
                    .text_sm()
                    .text_color(Theme::text_muted())
                    .child(locale.text("devices.offline_hint")),
            );
        }
        for device in state
            .known_devices
            .iter()
            .filter(|device| device.is_connected == connected)
        {
            list = list.child(Self::render_device_card(
                device,
                state,
                kms,
                expand_cast,
                cx,
            ));
        }
        list
    }

    fn render_device_card(
        device: &DeviceInfo,
        state: &AppState,
        kms: &KmsViewState,
        expand_cast: &ExpandCastViewState,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let is_connected = device.is_connected;
        let kind = device.kind();
        let address = device.reconnect_address();
        let ip_display = address.unwrap_or(locale.text("devices.address_unavailable"));
        let waiting = state
            .connect_pending
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(&device.device_id));
        let link = if device.connect_type == "usb" {
            "USB"
        } else {
            "Wi-Fi"
        };
        let meta = format!("{link} · {ip_display}");
        let status_label = locale.text(if is_connected {
            "device.connected"
        } else if waiting {
            "devices.connecting"
        } else {
            "devices.disconnected"
        });
        let status_color = if is_connected {
            Theme::primary()
        } else {
            Theme::text_muted()
        };
        let status_bg = if is_connected {
            Theme::primary_subtle()
        } else {
            Theme::bg_header()
        };

        let mut header_row = div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(px(12.0))
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.0))
                    .min_w_0()
                    .child(
                        div()
                            .size(px(48.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(super::device_icon(kind, px(48.0), Theme::text_secondary())),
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
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_lg()
                                            .line_height(rems(1.25))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(Theme::text_primary())
                                            .child(device.device_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded_full()
                                            .bg(status_bg)
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(status_color)
                                            .child(status_label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .line_height(rems(1.25))
                                    .text_color(Theme::text_secondary())
                                    .child(meta),
                            ),
                    ),
            );

        if is_connected {
            let device_id = device.device_id.clone();
            let mut actions = div().flex().flex_wrap().items_center().gap(px(8.0));
            if kind == DeviceKind::Phone {
                let casting = state.cast.device_id == device.device_id && state.cast.active();
                let cast_label = locale.text(if casting {
                    match state.cast.phase {
                        CastPhase::Stopping => "devices.stopping",
                        CastPhase::Displaying => "devices.cast_stop",
                        _ => "devices.cast_starting",
                    }
                } else {
                    "devices.cast_start"
                });
                let cast_id = device_id.clone();
                actions = actions.child(
                    Button::new("btn-cast")
                        .primary()
                        .disabled(
                            (state.cast.active() && !casting)
                                || kms.active()
                                || expand_cast.active()
                                || state.cast.phase == CastPhase::Stopping,
                        )
                        .label(cast_label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.state.cast.active() {
                                this.stop_cast(cx);
                            } else {
                                this.start_cast(cast_id.clone(), cx);
                            }
                            cx.notify();
                        })),
                );
            }

            if device.kms_capable() {
                actions =
                    actions.child(Self::render_kms_action(device, state, kms, expand_cast, cx));
            }

            if kind == DeviceKind::Tablet {
                let ext_active = expand_cast.device_id == device.device_id && expand_cast.active();
                if ext_active {
                    let ext_label = locale.text(match expand_cast.phase {
                        ExpandCastPhase::Stopping => "devices.stopping",
                        ExpandCastPhase::Streaming => match expand_cast.mode {
                            Some(1) => "devices.extend_stop",
                            Some(2) => "devices.mirror_stop",
                            _ => "devices.share_stop",
                        },
                        _ => "devices.share_starting",
                    });
                    actions = actions.child(
                        Button::new("btn-expand-cast-stop")
                            .primary()
                            .disabled(expand_cast.phase == ExpandCastPhase::Stopping)
                            .label(ext_label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.stop_expand_cast(cx);
                            })),
                    );
                } else {
                    let disabled = expand_cast.active() || state.cast.active() || kms.active();
                    let mirror_id = device_id.clone();
                    #[cfg(target_os = "linux")]
                    {
                        let ext_id = device_id.clone();
                        actions = actions.child(
                            Button::new("btn-expand-cast-virtual")
                                .primary()
                                .disabled(disabled)
                                .label(locale.text("devices.extend"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.start_expand_cast(ext_id.clone(), 1, cx);
                                })),
                        );
                    }
                    actions = actions.child(
                        Button::new("btn-expand-cast-mirror")
                            .primary()
                            .disabled(disabled)
                            .label(locale.text("devices.mirror"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.start_expand_cast(mirror_id.clone(), 2, cx);
                            })),
                    );
                }
            }
            let disconnect_id = device_id.clone();
            actions = actions.child(
                Button::new("btn-disconnect")
                    .secondary()
                    .label(locale.text("devices.disconnect"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.state.cast.device_id == disconnect_id {
                            this.stop_cast(cx);
                        }
                        if this.kms.device_id == disconnect_id {
                            this.stop_kms(cx);
                        }
                        if this.expand_cast.device_id == disconnect_id {
                            this.stop_expand_cast(cx);
                        }
                        let device_id = disconnect_id.clone();
                        cx.spawn(async move |this, app| {
                            let client = DaemonClient::new();
                            let result = app
                                .background_executor()
                                .spawn(async move { client.disconnect_device(&device_id).await })
                                .await;
                            let _ = this.update(app, |view, cx| {
                                view.state.set_toast(if result.is_ok() {
                                    "devices.disconnecting"
                                } else {
                                    "devices.disconnect_failed"
                                });
                                cx.notify();
                            });
                        })
                        .detach();
                    })),
            );
            header_row = header_row.child(actions);
        } else {
            header_row = header_row.child(Self::render_disconnected_actions(
                device, state, address, waiting, cx,
            ));
        }

        let card = div()
            .id(SharedString::from(device.device_id.clone()))
            .p(px(16.0))
            .rounded_xl()
            .bg(Theme::bg_card())
            .border_1()
            .border_color(Theme::border_card())
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(header_row);
        div().flex().flex_col().gap(px(8.0)).child(card)
    }

    fn render_kms_action(
        device: &DeviceInfo,
        state: &AppState,
        kms: &KmsViewState,
        expand_cast: &ExpandCastViewState,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let sharing = kms.device_id == device.device_id && kms.active();
        let label = locale.text(if sharing {
            match kms.phase {
                KmsPhase::Stopping => "devices.stopping",
                KmsPhase::Armed | KmsPhase::Sharing => "devices.input_share_stop",
                _ => "devices.share_starting",
            }
        } else {
            "devices.input_share"
        });
        let kms_id = device.device_id.clone();
        Button::new("btn-kms")
            .primary()
            .disabled(
                (kms.active() && !sharing)
                    || kms.phase == KmsPhase::Stopping
                    || state.cast.active()
                    || expand_cast.active(),
            )
            .label(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.kms.active() {
                    this.stop_kms(cx);
                } else {
                    this.start_kms(kms_id.clone(), cx);
                }
            }))
    }

    fn render_disconnected_actions(
        device: &DeviceInfo,
        state: &AppState,
        address: Option<&str>,
        waiting: bool,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let (target, confirm) = match device.kind() {
            DeviceKind::Phone => ("devices.connect.phone", "devices.connect.confirm_phone"),
            DeviceKind::Tablet => ("devices.connect.tablet", "devices.connect.confirm_tablet"),
            DeviceKind::Unknown => ("devices.connect.device", "devices.connect.confirm_device"),
        };

        let forget_id = device.device_id.clone();
        let forget = Button::new("btn-forget")
            .secondary()
            .label(locale.text("devices.forget"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.forget_device(forget_id.clone(), cx);
            }));

        let Some(address) = address else {
            return div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(div().text_xs().text_color(Theme::text_muted()).child(tr!(
                    locale,
                    "devices.connect.missing_address",
                    target = locale.text(target),
                )))
                .child(forget);
        };

        let click_id = device.device_id.clone();
        let address = address.to_owned();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                Button::new("btn-reverse-connect")
                    .primary()
                    .disabled(state.connect_pending.is_some())
                    .label(if waiting {
                        tr!(
                            locale,
                            "devices.connect.waiting",
                            target = locale.text(target)
                        )
                    } else {
                        locale.text("devices.connect.action").into()
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.state.connect_pending.is_some() {
                            return;
                        }
                        this.state.connect_pending = Some(click_id.clone());
                        this.state.set_toast(confirm);
                        let address = address.clone();
                        let device_id = click_id.clone();
                        cx.notify();
                        cx.spawn(async move |this, app| {
                            let result = DaemonClient::new()
                                .connect_device(&address, &device_id)
                                .await;
                            if let Err(error) = result {
                                let _ = this.update(app, |view, cx| {
                                    if view.state.take_pending_connect(&device_id) {
                                        view.state.set_toast(diagnostic::message(
                                            diagnostic::context("device.connection_failed", error),
                                        ));
                                        cx.notify();
                                    }
                                });
                            }
                        })
                        .detach();
                    })),
            )
            .child(forget)
    }

    fn render_no_device_view(locale: Locale) -> impl IntoElement {
        div()
            .flex_1()
            .min_h(px(320.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.0))
            .child(
                Icon::new(IconName::Smartphone)
                    .size(px(40.0))
                    .text_color(Theme::text_muted()),
            )
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::BOLD)
                    .text_color(Theme::text_secondary())
                    .child(locale.text("devices.empty")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(Theme::text_muted())
                    .child(locale.text("devices.empty_hint")),
            )
    }
}
