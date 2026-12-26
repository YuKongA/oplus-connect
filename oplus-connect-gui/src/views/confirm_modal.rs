use crate::RootView;
use crate::client::DaemonClient;
use crate::diagnostic;
use crate::i18n::Locale;
use crate::state::{ConnectionRequest, PendingApproval};
use crate::theme::ThemePalette;
use crate::views::components::{
    RADIUS_DIALOG, UiButtonSize, UiButtonVariant, ui_button, ui_grouped_card, ui_icon_button,
    ui_kv_row,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Dialog, DialogPopup};
use gpui_kit::component::{WindowExt, window_paddings};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::rc::Rc;

#[derive(Default)]
pub struct ConfirmModal {
    shown: Option<ShownApproval>,
    closing: Option<Rc<ConnectionRequest>>,
}

struct ShownApproval {
    window_id: WindowId,
    request: Rc<ConnectionRequest>,
    focus: FocusHandle,
    restore: Option<WeakFocusHandle>,
}

#[derive(Clone, Copy)]
enum Decision {
    Accept,
    Reject,
    Dismiss,
}

impl ConfirmModal {
    // Mount our own dialog from state. WindowExt::close_dialog can only pop the
    // topmost dialog, which may belong to an unrelated action.
    pub(crate) fn render(
        &mut self,
        pending: Option<&PendingApproval>,
        progress: f32,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) -> Option<AnyElement> {
        let id = window.window_handle().window_id();
        let visible = pending.filter(|_| !window.has_active_dialog(cx));
        if let Some(shown) = &self.shown
            && (shown.window_id != id
                || visible.is_none_or(|p| !Rc::ptr_eq(&p.request, &shown.request)))
        {
            if shown.window_id == id && shown.focus.contains_focused(window, cx) {
                if let Some(previous) = shown.restore.as_ref().and_then(WeakFocusHandle::upgrade) {
                    previous.focus(window, cx);
                } else {
                    window.blur(cx);
                }
            }
            if visible.is_none() && progress > 0.01 {
                self.closing = Some(shown.request.clone());
            }
            self.shown = None;
        }
        if progress <= 0.01 && visible.is_none() {
            self.closing = None;
            return None;
        }
        let locale = Locale::current(cx);
        let inner = crate::views::components::inner_window_radii(window, cx);
        let paddings = window_paddings(window);
        let view_size = window.viewport_size()
            - size(
                paddings.left + paddings.right,
                paddings.top + paddings.bottom,
            );
        let title = locale.text("approval.title");
        let card_bg = if palette.is_dark {
            palette.bg_canvas
        } else {
            palette.card_bg
        };

        let Some(pending) = visible else {
            let req = self.closing.as_ref()?;
            let device_name = if req.device_name.is_empty() {
                locale.text("approval.default_name")
            } else {
                req.device_name.as_str()
            };
            let card = div()
                .w(px(420.).min(view_size.width))
                .max_h(view_size.height)
                .mt(px((1.0 - progress) * 12.0))
                .opacity(progress)
                .rounded(px(RADIUS_DIALOG))
                .bg(card_bg)
                .shadow(vec![BoxShadow {
                    color: palette.shadow_lg.opacity(progress),
                    blur_radius: px(24.0),
                    spread_radius: px(0.0),
                    offset: point(px(0.0), px(8.0)),
                    inset: false,
                }])
                .p(px(20.0))
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(17.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(title),
                        )
                        .child(ui_icon_button(
                            "dismiss-connection-closing",
                            IconName::X,
                            palette.text_secondary,
                            locale.text("approval.close"),
                            true,
                            palette,
                        )),
                )
                .child(Self::details_card(req, device_name, locale, palette))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.0))
                        .child(ui_button(
                            "reject-connection-closing",
                            locale.text("approval.reject"),
                            UiButtonVariant::Subtle,
                            UiButtonSize::Md,
                            true,
                            palette,
                        ))
                        .child(ui_button(
                            "accept-connection-closing",
                            locale.text("approval.allow"),
                            UiButtonVariant::Primary,
                            UiButtonSize::Md,
                            true,
                            palette,
                        )),
                );
            return Some(
                div()
                    .id("approval-closing")
                    .absolute()
                    .inset_0()
                    .rounded_tl(inner.top_left)
                    .rounded_tr(inner.top_right)
                    .rounded_bl(inner.bottom_left)
                    .rounded_br(inner.bottom_right)
                    .bg(palette.scrim_light.opacity(progress))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(card)
                    .into_any_element(),
            );
        };

        self.closing = None;
        let req = &pending.request;
        let device_name = if req.device_name.is_empty() {
            locale.text("approval.default_name")
        } else {
            req.device_name.as_str()
        };
        let shown = self.shown.get_or_insert_with(|| {
            let restore = window.focused(cx).map(|focus| focus.downgrade());
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            ShownApproval {
                window_id: id,
                request: req.clone(),
                focus,
                restore,
            }
        });

        let respond = |decision| {
            let request = req.clone();
            cx.listener(move |view, _: &ClickEvent, _, cx| {
                Self::respond(view, &request, decision, cx);
            })
        };
        let popup = DialogPopup::new()
            .w(px(420.).min(view_size.width))
            .max_h(view_size.height)
            .mt(px((1.0 - progress) * 12.0))
            .opacity(progress)
            .rounded(px(RADIUS_DIALOG))
            .bg(card_bg)
            .shadow(vec![BoxShadow {
                color: palette.shadow_lg.opacity(progress),
                blur_radius: px(24.0),
                spread_radius: px(0.0),
                offset: point(px(0.0), px(8.0)),
                inset: false,
            }])
            .child(
                div()
                    .id("approval-content")
                    .max_h(view_size.height)
                    .overflow_y_scroll()
                    .p(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(17.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(title),
                            )
                            .child(
                                ui_icon_button(
                                    "dismiss-connection",
                                    IconName::X,
                                    palette.text_secondary,
                                    locale.text("approval.close"),
                                    pending.responding,
                                    palette,
                                )
                                .when(!pending.responding, |el| {
                                    el.on_click(respond(Decision::Dismiss))
                                }),
                            ),
                    )
                    .child(Self::details_card(req, device_name, locale, palette))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                ui_button(
                                    "reject-connection",
                                    locale.text("approval.reject"),
                                    UiButtonVariant::Subtle,
                                    UiButtonSize::Md,
                                    pending.responding,
                                    palette,
                                )
                                .when(!pending.responding, |el| {
                                    el.on_click(respond(Decision::Reject))
                                }),
                            )
                            .child(
                                ui_button(
                                    "accept-connection",
                                    locale.text(if pending.responding {
                                        "approval.responding"
                                    } else {
                                        "approval.allow"
                                    }),
                                    UiButtonVariant::Primary,
                                    UiButtonSize::Md,
                                    pending.responding,
                                    palette,
                                )
                                .when(!pending.responding, |el| {
                                    el.on_click(respond(Decision::Accept))
                                }),
                            ),
                    ),
            );
        let dialog = Dialog::new(cx)
            .top(paddings.top)
            .left(paddings.left)
            .w(view_size.width)
            .h(view_size.height)
            .accessibility_label(title)
            .focus_handle(shown.focus.clone())
            .close_on_backdrop_press(false)
            .close_on_escape(false)
            .backdrop(div().size_full().occlude())
            .popup(popup);
        Some(
            div()
                .id(("approval", Rc::as_ptr(req) as usize))
                .absolute()
                .inset_0()
                .occlude()
                .rounded_tl(inner.top_left)
                .rounded_tr(inner.top_right)
                .rounded_bl(inner.bottom_left)
                .rounded_br(inner.bottom_right)
                .bg(palette.scrim_light.opacity(progress))
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(dialog)
                .into_any_element(),
        )
    }

    fn details_card(
        req: &ConnectionRequest,
        device_name: &str,
        locale: Locale,
        palette: ThemePalette,
    ) -> Div {
        ui_grouped_card(palette)
            .child(ui_kv_row(
                locale.text("approval.name"),
                device_name.to_owned(),
                false,
                palette,
            ))
            .child(ui_kv_row(
                locale.text("approval.device_type"),
                crate::state::DeviceKind::from(req.device_type.as_str()).label(locale),
                false,
                palette,
            ))
            .child(ui_kv_row(
                locale.text("approval.connection"),
                if req.connect_type == "usb" {
                    "USB"
                } else {
                    "Wi-Fi"
                },
                false,
                palette,
            ))
            .child(ui_kv_row(
                locale.text("approval.address"),
                req.device_lan_address
                    .as_deref()
                    .unwrap_or(&req.device_address)
                    .to_owned(),
                false,
                palette,
            ))
            .child(ui_kv_row(
                locale.text("approval.connection_id"),
                req.connection_id.clone(),
                true,
                palette,
            ))
    }

    fn respond(
        view: &mut RootView,
        request: &Rc<ConnectionRequest>,
        decision: Decision,
        cx: &mut Context<RootView>,
    ) {
        if !view.state.begin_approval_response(request) {
            return;
        }
        if matches!(decision, Decision::Dismiss) {
            view.state.finish_approval(request);
        }
        cx.notify();
        let request = request.clone();
        cx.spawn(async move |this, app| {
            let client = DaemonClient::new();
            let result = match decision {
                Decision::Accept => {
                    client
                        .accept_connection(&request.device_address, &request.connection_id)
                        .await
                }
                Decision::Reject | Decision::Dismiss => {
                    client
                        .reject_connection(&request.device_address, &request.connection_id)
                        .await
                }
            };
            if matches!(decision, Decision::Dismiss) {
                return;
            }
            let _ = this.update(app, |view, cx| {
                if !view.state.finish_approval(&request) {
                    return;
                }
                match result {
                    Ok(true) if matches!(decision, Decision::Accept) => {
                        view.state.set_toast("approval.allowed")
                    }
                    Ok(true) => view.state.set_toast("approval.rejected"),
                    Ok(false) => view.state.set_toast("device.request_expired"),
                    Err(error) => view
                        .state
                        .set_toast(diagnostic::message(diagnostic::context(
                            "approval.failed",
                            error,
                        ))),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
