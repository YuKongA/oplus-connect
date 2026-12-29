use crate::client::DaemonClient;
use crate::diagnostic;
use crate::expand_cast_session::{ExpandCastPhase, ExpandCastViewState};
use crate::i18n::{Locale, tr};
use crate::kms_session::{KmsPhase, KmsViewState};
use crate::state::*;
use crate::theme::ThemePalette;
use crate::views::components::{
    ControlExt, DIALOG_INSET_PX, DIALOG_WIDTH_PX, FONT_CAPTION, FONT_CAPTION_COMPACT, FONT_LG,
    FONT_TITLE, FONT_XS, PageLayout, RADIUS_CARD_SM, RADIUS_DIALOG, UiButtonSize, UiButtonVariant,
    WindowCornersExt, dialog_bg, ui_button, ui_icon_button,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

const PAGE_SIZE: usize = 4;
const NODE_WIDTH: f32 = 224.0;
const PEER_INSET: f32 = 0.19;
const TOOLBAR_PADDING: f32 = 6.0;
const HOST_DIAMETER: f32 = 152.0;
const SCAN_FAB_HOVER_KEY: &str = "hover:scan-fab";

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

fn lerp_shadow(from: Hsla, to: Hsla, t: f32) -> Hsla {
    Hsla {
        a: lerp(from.a, to.a, t),
        ..from
    }
}

pub struct DeviceDetailView;

impl DeviceDetailView {
    pub fn render(
        state: &AppState,
        kms: &KmsViewState,
        expand_cast: &ExpandCastViewState,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<crate::RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let layout = PageLayout::for_records(window, cx);
        let hub_devices = state.hub_devices();
        let empty = hub_devices.is_empty();
        let selected_idx = state.selected_hub_index();

        let pager =
            selected_idx.and_then(|idx| Self::render_pager(hub_devices, idx, locale, palette, cx));

        let tools = div().when_some(pager, |row, pager| {
            row.child(PageLayout::actions().ml_auto().child(pager))
        });

        let page = layout
            .page(locale.text("devices.title"), palette, tools)
            .when(!empty, |p| p.bg(transparent_black()))
            .child(
                PageLayout::body()
                    .px(layout.inset)
                    .pb(layout.inset)
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(Self::render_hub(
                        state,
                        hub_devices,
                        kms,
                        expand_cast,
                        selected_idx,
                        layout.content_width,
                        locale,
                        palette,
                        cx,
                    ))
                    .when(empty, |col| {
                        col.child(
                            div()
                                .w_full()
                                .max_w(px(440.0))
                                .py(px(14.0))
                                .px(px(20.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .text_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(FONT_TITLE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .child(locale.text("devices.empty")),
                                )
                                .child(
                                    div()
                                        .text_size(px(FONT_CAPTION))
                                        .text_color(palette.text_muted)
                                        .child(locale.text("devices.empty_hint")),
                                ),
                        )
                    }),
            );

        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded_window_right(layout.corners)
            .bg(palette.bg_canvas)
            .when(!empty, |root| {
                // `ambient_glow.svg` keeps a 320x240 intrinsic size so GPUI 0.3.0's
                // 2x SVG rasterizer (640x480) exceeds the 512px dedicated-texture
                // threshold and avoids shared-atlas bilinear edge bleed.
                root.child(
                    img("devices/ambient_glow.svg")
                        .absolute()
                        .inset_0()
                        .size_full()
                        .rounded_window_right(layout.corners)
                        .object_fit(ObjectFit::Fill)
                        .when(palette.is_dark, |sky| sky.opacity(0.45)),
                )
            })
            .child(page)
            .child(Self::render_scan_fab(state, locale, palette, cx))
    }

    fn render_scan_fab(
        state: &AppState,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> Stateful<Div> {
        let refreshing = state.discovery_refreshing;
        let hover_t = state.ui_transitions.progress(SCAN_FAB_HOVER_KEY);
        let label = SharedString::from(locale.text(if refreshing {
            "devices.scanning"
        } else {
            "devices.scan"
        }));
        let icon_color = if refreshing {
            palette.accent
        } else {
            palette.text_secondary
        };

        div()
            .id("devices-scan-fab")
            .control(label.clone(), !refreshing, palette)
            .occlude()
            .absolute()
            .right(px(20.0))
            .bottom(px(20.0))
            .size(px(40.0))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.elevated_bg.opacity(lerp(0.95, 1.0, hover_t)))
            .shadow(vec![
                BoxShadow {
                    color: lerp_shadow(palette.shadow_sm, palette.shadow_md, hover_t * 0.5),
                    blur_radius: px(lerp(4.0, 6.0, hover_t)),
                    spread_radius: px(0.0),
                    offset: point(px(0.0), px(lerp(1.0, 2.0, hover_t))),
                    inset: false,
                },
                BoxShadow {
                    color: lerp_shadow(palette.shadow_md, palette.shadow_lg, hover_t),
                    blur_radius: px(lerp(16.0, 22.0, hover_t)),
                    spread_radius: px(lerp(-2.0, -1.0, hover_t)),
                    offset: point(px(0.0), px(lerp(6.0, 9.0, hover_t))),
                    inset: false,
                },
                BoxShadow {
                    color: palette.accent.opacity(if refreshing { 0.18 } else { 0.0 }),
                    blur_radius: px(14.0),
                    spread_radius: px(0.0),
                    offset: point(px(0.0), px(0.0)),
                    inset: false,
                },
            ])
            .tooltip(move |window, cx| {
                crate::theme::Theme::apply_ui_font(Tooltip::new(label.clone()), cx)
                    .build(window, cx)
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.state.ui_transitions.set_hovered(
                    SCAN_FAB_HOVER_KEY,
                    *hovered,
                    std::time::Instant::now(),
                ) {
                    cx.notify();
                }
            }))
            .when(refreshing, |el| el.opacity(0.75))
            .when(!refreshing, |el| {
                el.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                    this.trigger_device_discovery(cx);
                }))
            })
            .child(
                Icon::new(IconName::RefreshCw)
                    .size(px(17.0))
                    .text_color(icon_color),
            )
    }

    fn render_pager(
        devices: &[HubDevice],
        selected: usize,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> Option<Div> {
        let pages = devices.len().div_ceil(PAGE_SIZE);
        if pages < 2 {
            return None;
        }
        let current = selected / PAGE_SIZE;
        let prev_id = devices[((current + pages - 1) % pages) * PAGE_SIZE]
            .device
            .device_id
            .clone();
        let next_id = devices[((current + 1) % pages) * PAGE_SIZE]
            .device
            .device_id
            .clone();

        Some(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(FONT_CAPTION))
                .text_color(palette.text_secondary)
                .child(
                    ui_icon_button(
                        "devices-prev-page",
                        IconName::ChevronLeft,
                        palette.text_secondary,
                        locale.text("devices.prev_page"),
                        false,
                        palette,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.selected_device_id = Some(prev_id.clone());
                        this.state.device_actions_collapsed = false;
                        cx.notify();
                    })),
                )
                .child(format!("{} / {pages}", current + 1))
                .child(
                    ui_icon_button(
                        "devices-next-page",
                        IconName::ChevronRight,
                        palette.text_secondary,
                        locale.text("devices.next_page"),
                        false,
                        palette,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.selected_device_id = Some(next_id.clone());
                        this.state.device_actions_collapsed = false;
                        cx.notify();
                    })),
                ),
        )
    }

    fn peer_position(slot: usize, count: usize) -> (f32, f32, bool) {
        let (y, above) = match (count, slot) {
            (1, _) | (3, 1) => (0.40, false),
            (2, 0) => (0.34, false),
            (2, _) => (0.48, false),
            (_, 0 | 1) => (0.20, false),
            _ => (0.66, true),
        };
        let x = if slot.is_multiple_of(2) {
            PEER_INSET
        } else {
            1.0 - PEER_INSET
        };
        (x, y, above)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_hub(
        state: &AppState,
        hub_devices: &[HubDevice],
        kms: &KmsViewState,
        expand_cast: &ExpandCastViewState,
        selected_idx: Option<usize>,
        content_width: f32,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> Div {
        let start = selected_idx.map_or(0, |idx| idx / PAGE_SIZE * PAGE_SIZE);
        let page_devices = &hub_devices[start..(start + PAGE_SIZE).min(hub_devices.len())];
        let dense = page_devices.len() > 2;
        let diameter = if dense { 78.0 } else { 104.0 };
        let icon_size = diameter * 0.56;
        let toolbar_span = content_width * PEER_INSET * 2.0;

        div()
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .id("hub-collapse-backdrop")
                    .absolute()
                    .inset_0()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.state.device_actions_collapsed {
                            this.state.device_actions_collapsed = true;
                            cx.notify();
                        }
                    })),
            )
            .child(Self::render_host_node(locale, palette))
            .children(page_devices.iter().enumerate().map(|(slot, hub)| {
                let device = &hub.device;
                let idx = start + slot;
                let is_selected = selected_idx == Some(idx);
                let expanded = is_selected && !state.device_actions_collapsed;
                let (cx_rel, cy_rel, toolbar_above) = Self::peer_position(slot, page_devices.len());
                let click_id = device.device_id.clone();

                let upper_id = device.device_id.to_ascii_uppercase();
                let hover_key = format!("hover:orb-{upper_id}");
                let hover_t = state.ui_transitions.progress(&hover_key);
                let picture = Self::bubble(diameter, is_selected, hover_t, palette)
                    .id(SharedString::from(format!("hub-peer-{}", device.device_id)))
                    .control(device.device_name.clone(), true, palette)
                    .aria_expanded(expanded)
                    .occlude()
                    .cursor_pointer()
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if this.state.ui_transitions.set_hovered(
                            &hover_key,
                            *hovered,
                            std::time::Instant::now(),
                        ) {
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_selected {
                            this.state.device_actions_collapsed =
                                !this.state.device_actions_collapsed;
                        } else {
                            this.state.selected_device_id = Some(click_id.clone());
                            this.state.device_actions_collapsed = false;
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .when(!device.is_connected, |el| {
                                el.opacity(if hub.is_nearby { 0.85 } else { 0.45 })
                            })
                            .child(super::device_icon(
                                device.kind(),
                                px(icon_size),
                                palette.text_secondary,
                            )),
                    );

                let waiting = state
                    .connect_pending
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&device.device_id));

                let link = if device.connect_type == "usb" {
                    "USB"
                } else {
                    "Wi-Fi"
                };
                let status_label = if device.is_connected {
                    format!("{link} · {}", locale.text("device.connected"))
                } else if waiting {
                    locale.text("devices.connecting").to_owned()
                } else if hub.is_nearby {
                    locale.text("devices.nearby").to_owned()
                } else {
                    locale.text("devices.disconnected").to_owned()
                };
                let status_dot = if device.is_connected {
                    Some(palette.connected)
                } else if hub.is_nearby {
                    Some(palette.accent)
                } else {
                    None
                };
                let status_color = status_dot.unwrap_or(palette.text_secondary);

                let toolbar_key = format!("toolbar:{upper_id}");
                let toolbar_t = state.ui_transitions.progress(&toolbar_key);
                let toolbar = (toolbar_t > 0.01).then(|| {
                    Self::render_device_toolbar(
                        hub,
                        state,
                        kms,
                        expand_cast,
                        waiting,
                        expanded,
                        toolbar_span,
                        toolbar_t,
                        locale,
                        palette,
                        cx,
                    )
                });

                Self::positioned(cx_rel, cy_rel, NODE_WIDTH, diameter)
                    .child(picture)
                    .when(
                        state.cast.phase == CastPhase::Failed
                            && state.cast.device_id.eq_ignore_ascii_case(&device.device_id),
                        |node| {
                            let detail = state.cast.detail.render(locale);
                            let offset = (NODE_WIDTH - diameter) * 0.5 - 4.0;
                            node.child(
                                ui_icon_button(
                                    SharedString::from(format!(
                                        "hub-cast-error-{}",
                                        device.device_id
                                    )),
                                    IconName::TriangleAlert,
                                    palette.danger,
                                    locale.text("devices.cast_error_details"),
                                    false,
                                    palette,
                                )
                                .absolute()
                                .top(px(-4.0))
                                .right(px(offset))
                                .bg(palette.elevated_bg)
                                .aria_description(detail.clone())
                                .on_click(move |_, window, cx| {
                                    let detail = detail.clone();
                                    window.open_alert_dialog(cx, move |alert, window, cx| {
                                        let locale = Locale::current(cx);
                                        let palette = crate::theme::Theme::palette(window, cx);
                                        alert
                                            .centered()
                                            .width(px(DIALOG_WIDTH_PX))
                                            .p(px(DIALOG_INSET_PX))
                                            .rounded(px(RADIUS_DIALOG))
                                            .border_0()
                                            .bg(dialog_bg(palette))
                                            .title(locale.text("devices.cast_failed"))
                                            .description(detail.clone())
                                            .footer(
                                                div().flex().justify_end().child(
                                                    ui_button(
                                                        "cast-details-close",
                                                        locale.text("approval.close"),
                                                        UiButtonVariant::Subtle,
                                                        UiButtonSize::Md,
                                                        false,
                                                        palette,
                                                    )
                                                    .on_click(|_, window, cx| {
                                                        window.close_dialog(cx)
                                                    }),
                                                ),
                                            )
                                    });
                                }),
                            )
                        },
                    )
                    .child(
                        div()
                            .mt(px(if dense { 6.0 } else { 10.0 }))
                            .max_w_full()
                            .truncate()
                            .text_size(px(FONT_LG))
                            .line_height(px(21.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if device.is_connected || hub.is_nearby {
                                palette.text_primary
                            } else {
                                palette.text_secondary
                            })
                            .child(device.device_name.clone()),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .text_size(px(FONT_CAPTION))
                            .line_height(px(18.0))
                            .text_color(status_color)
                            .when_some(status_dot, |row, dot| {
                                row.child(
                                    div().size(px(6.0)).flex_shrink_0().rounded_full().bg(dot),
                                )
                            })
                            .child(div().truncate().child(status_label)),
                    )
                    .when_some(toolbar, |node, bar| {
                        // Center short rows. When the captions need more room, auto margins
                        // collapse and the row grows inward, never past the page edge.
                        node.child(
                            div()
                                .w(px(toolbar_span))
                                .flex()
                                .when(cx_rel > 0.5, |slot| slot.justify_end())
                                .when(toolbar_above, |slot| {
                                    slot.absolute().top(px(lerp(-64.0, -72.0, toolbar_t)))
                                })
                                .child(bar.mx_auto().when(toolbar_above, |b| b.mt(px(0.0)))),
                        )
                    })
            }))
    }

    fn positioned(cx_rel: f32, cy_rel: f32, width: f32, diameter: f32) -> Div {
        div()
            .absolute()
            .left(relative(cx_rel))
            .top(relative(cy_rel))
            .ml(px(-width * 0.5))
            .mt(px(-diameter * 0.5))
            .w(px(width))
            .flex()
            .flex_col()
            .items_center()
    }

    fn bubble_shadows(active: bool, hover_t: f32, palette: ThemePalette) -> Vec<BoxShadow> {
        let rim = white().opacity(if palette.is_dark { 0.16 } else { 0.88 });
        let glow_alpha = if active {
            lerp(0.22, 0.30, hover_t)
        } else {
            lerp(0.0, 0.14, hover_t)
        };
        vec![
            BoxShadow {
                color: rim.opacity(0.75),
                blur_radius: px(14.0),
                spread_radius: px(1.0),
                offset: point(px(0.0), px(-4.0)),
                inset: true,
            },
            BoxShadow {
                color: lerp_shadow(palette.shadow_sm, palette.shadow_md, hover_t),
                blur_radius: px(lerp(24.0, 29.0, hover_t)),
                spread_radius: px(-4.0),
                offset: point(px(0.0), px(lerp(9.0, 11.5, hover_t))),
                inset: false,
            },
            BoxShadow {
                color: palette.accent.opacity(glow_alpha),
                blur_radius: px(20.0),
                spread_radius: px(1.0),
                offset: point(px(0.0), px(0.0)),
                inset: false,
            },
        ]
    }

    fn bubble(diameter: f32, active: bool, hover_t: f32, palette: ThemePalette) -> Div {
        let base = palette.elevated_bg;
        div()
            .size(px(diameter))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(linear_gradient(
                145.0,
                linear_color_stop(base.opacity(0.96), 0.0),
                linear_color_stop(base.opacity(if active { 0.78 } else { 0.44 }), 0.85),
            ))
            .shadow(Self::bubble_shadows(active, hover_t, palette))
    }

    fn render_host_node(locale: Locale, palette: ThemePalette) -> Div {
        Self::positioned(0.5, 0.5, HOST_DIAMETER + 40.0, HOST_DIAMETER)
            .child(
                Self::bubble(HOST_DIAMETER, false, 0.0, palette)
                    .child(super::device_artwork("devices/pc.svg", px(78.0))),
            )
            .child(
                div()
                    .mt(px(12.0))
                    .w_full()
                    .text_center()
                    .truncate()
                    .text_color(palette.text_primary)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(FONT_TITLE))
                    .line_height(px(21.0))
                    .child(locale.text("clipboard.this_computer")),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_device_toolbar(
        hub: &HubDevice,
        state: &AppState,
        kms: &KmsViewState,
        expand_cast: &ExpandCastViewState,
        waiting: bool,
        interactive: bool,
        toolbar_span: f32,
        progress: f32,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<crate::RootView>,
    ) -> Div {
        let device = &hub.device;
        let kind = device.kind();
        let device_id = &device.device_id;
        let compact = device.is_connected && kind == DeviceKind::Tablet;
        let ext_active = expand_cast.device_id == device.device_id && expand_cast.active();
        let tile_width = if compact {
            let count = if cfg!(target_os = "linux") && !ext_active {
                5.0
            } else {
                4.0
            };
            ((toolbar_span - 2.0 * TOOLBAR_PADDING) / count).clamp(40.0, 54.0)
        } else {
            62.0
        };
        let busy = state.cast.active() || kms.active() || expand_cast.active();
        let busy_hint = || busy.then(|| SharedString::from(locale.text("devices.share_busy")));

        let make_tile = |id: String,
                         (caption, action): (&'static str, &'static str),
                         description: Option<SharedString>,
                         icon: IconName,
                         color: Hsla,
                         disabled: bool| {
            let action = locale.text(action);
            div()
                .id(SharedString::from(id))
                .control(action, interactive && !disabled, palette)
                .when_some(description.clone(), |tile, state| {
                    tile.aria_description(state)
                })
                .tooltip(move |window, cx| {
                    let text = match &description {
                        Some(state) => SharedString::from(format!("{action}\n{state}")),
                        None => action.into(),
                    };
                    crate::theme::Theme::apply_ui_font(Tooltip::new(text).max_w(px(360.0)), cx)
                        .build(window, cx)
                })
                .min_w(px(tile_width))
                .h(px(50.0))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(3.0))
                .px(px(if compact { 3.0 } else { 4.0 }))
                .rounded(px(RADIUS_CARD_SM))
                .when(disabled, |el| el.opacity(0.4))
                .when(interactive && !disabled, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(color.opacity(0.10)))
                })
                .child(Icon::new(icon).size(px(18.0)).text_color(color))
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_size(px(if compact {
                            FONT_XS
                        } else {
                            FONT_CAPTION_COMPACT
                        }))
                        .line_height(px(15.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color)
                        .child(locale.text(caption)),
                )
        };

        let mut items = Vec::new();
        if device.is_connected {
            // 1. Phone screen mirroring
            if kind == DeviceKind::Phone {
                let casting = state.cast.device_id == device.device_id && state.cast.active();
                let disabled = (busy && !casting) || state.cast.phase == CastPhase::Stopping;
                let label = if casting {
                    match state.cast.phase {
                        CastPhase::Stopping => ("devices.stopping", "devices.cast_stopping"),
                        CastPhase::Displaying => ("devices.cast_stop_short", "devices.cast_stop"),
                        CastPhase::Waiting | CastPhase::Negotiating => {
                            ("devices.waiting", "devices.cast_cancel")
                        }
                        _ => ("devices.starting", "devices.cast_cancel"),
                    }
                } else {
                    ("devices.cast_start_short", "devices.cast_start")
                };
                let cast_id = device_id.clone();
                let color = if casting {
                    palette.danger
                } else {
                    palette.accent
                };
                items.push(
                    make_tile(
                        format!("hub-cast-{device_id}"),
                        label,
                        casting
                            .then(|| state.cast.detail.render(locale))
                            .or_else(busy_hint),
                        IconName::Monitor,
                        color,
                        disabled,
                    )
                    .when(interactive && !disabled, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            if !casting {
                                this.start_cast(cast_id.clone(), cx);
                            } else if this.state.cast.device_id == cast_id {
                                this.stop_cast(cx);
                                cx.notify();
                            }
                        }))
                    })
                    .into_any_element(),
                );
            }

            // 2. Tablet keyboard & mouse sharing (KMS)
            if device.kms_capable() {
                let sharing = kms.device_id == device.device_id && kms.active();
                let disabled = (busy && !sharing) || kms.phase == KmsPhase::Stopping;
                let label = if sharing {
                    match kms.phase {
                        KmsPhase::Stopping => ("devices.stopping", "devices.input_share_stopping"),
                        KmsPhase::Armed | KmsPhase::Sharing => {
                            ("devices.input_share_stop_short", "devices.input_share_stop")
                        }
                        KmsPhase::Waiting => ("devices.waiting", "devices.input_share_cancel"),
                        _ => ("devices.starting", "devices.input_share_cancel"),
                    }
                } else {
                    ("devices.input_share_short", "devices.input_share")
                };
                let kms_id = device_id.clone();
                let color = if sharing {
                    palette.danger
                } else {
                    palette.accent
                };
                items.push(
                    make_tile(
                        format!("hub-kms-{device_id}"),
                        label,
                        sharing
                            .then(|| kms.detail.render(locale))
                            .or_else(busy_hint),
                        IconName::Keyboard,
                        color,
                        disabled,
                    )
                    .when(interactive && !disabled, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            if !sharing {
                                this.start_kms(kms_id.clone(), cx);
                            } else if this.kms.device_id == kms_id {
                                this.stop_kms(cx);
                            }
                        }))
                    })
                    .into_any_element(),
                );
            }

            // 3. Tablet screen sharing (Extend / Mirror)
            if kind == DeviceKind::Tablet {
                if ext_active {
                    let disabled = expand_cast.phase == ExpandCastPhase::Stopping;
                    let cancel = match expand_cast.mode {
                        Some(1) => "devices.extend_cancel",
                        Some(2) => "devices.mirror_cancel",
                        _ => "devices.share_cancel",
                    };
                    let label = match expand_cast.phase {
                        ExpandCastPhase::Stopping => (
                            "devices.stopping",
                            match expand_cast.mode {
                                Some(1) => "devices.extend_stopping",
                                Some(2) => "devices.mirror_stopping",
                                _ => "devices.share_stopping",
                            },
                        ),
                        ExpandCastPhase::Streaming => match expand_cast.mode {
                            Some(1) => ("devices.extend_stop_short", "devices.extend_stop"),
                            Some(2) => ("devices.mirror_stop_short", "devices.mirror_stop"),
                            _ => ("devices.share_stop_short", "devices.share_stop"),
                        },
                        ExpandCastPhase::WaitingForTablet => ("devices.waiting", cancel),
                        _ => ("devices.starting", cancel),
                    };
                    items.push(
                        make_tile(
                            format!("hub-ext-stop-{device_id}"),
                            label,
                            Some(expand_cast.detail.render(locale)),
                            IconName::Monitor,
                            palette.danger,
                            disabled,
                        )
                        .when(interactive && !disabled, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| {
                                this.stop_expand_cast(cx);
                            }))
                        })
                        .into_any_element(),
                    );
                } else {
                    #[cfg(target_os = "linux")]
                    {
                        let ext_id = device_id.clone();
                        items.push(
                            make_tile(
                                format!("hub-ext-{device_id}"),
                                ("devices.extend_short", "devices.extend"),
                                busy_hint(),
                                IconName::Monitor,
                                palette.accent,
                                busy,
                            )
                            .when(interactive && !busy, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.start_expand_cast(ext_id.clone(), 1, cx);
                                }))
                            })
                            .into_any_element(),
                        );
                    }
                    let mirror_id = device_id.clone();
                    items.push(
                        make_tile(
                            format!("hub-mirror-{device_id}"),
                            ("devices.mirror_short", "devices.mirror"),
                            busy_hint(),
                            IconName::Monitor,
                            palette.accent,
                            busy,
                        )
                        .when(interactive && !busy, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.start_expand_cast(mirror_id.clone(), 2, cx);
                            }))
                        })
                        .into_any_element(),
                    );
                }
            }

            // 4. Send files directly to this device
            let send_ready = state.is_file_share_ready(&device.device_id);
            let send_id = device_id.clone();
            items.push(
                make_tile(
                    format!("hub-send-{device_id}"),
                    ("file_share.send_short", "file_share.send_files"),
                    (!send_ready).then(|| locale.text("file_share.not_ready").into()),
                    IconName::FileUp,
                    palette.text_secondary,
                    !send_ready,
                )
                .when(interactive && send_ready, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.pick_and_send_files(send_id.clone(), false, cx);
                    }))
                })
                .into_any_element(),
            );

            // 5. Disconnect
            let disconnect_id = device_id.clone();
            items.push(
                make_tile(
                    format!("hub-disconnect-{device_id}"),
                    ("devices.disconnect", "devices.disconnect_action"),
                    None,
                    IconName::X,
                    palette.text_secondary,
                    false,
                )
                .when(interactive, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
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
                                view.toast(
                                    cx,
                                    if result.is_ok() {
                                        "devices.disconnecting"
                                    } else {
                                        "devices.disconnect_failed"
                                    },
                                );
                                cx.notify();
                            });
                        })
                        .detach();
                    }))
                })
                .into_any_element(),
            );
        } else {
            // Offline device actions: Reconnect + Forget
            let address = device.reconnect_address();
            let (target, confirm) = match device.kind() {
                DeviceKind::Phone => ("devices.connect.phone", "devices.connect.confirm_phone"),
                DeviceKind::Tablet => ("devices.connect.tablet", "devices.connect.confirm_tablet"),
                DeviceKind::Unknown => ("devices.connect.device", "devices.connect.confirm_device"),
            };

            let connect_disabled = address.is_none() || state.connect_pending.is_some();
            let connect_label = if waiting {
                ("devices.connecting", "devices.connect.in_progress")
            } else {
                ("devices.connect.action", "devices.connect.full_action")
            };
            let description = if waiting {
                Some(locale.text(confirm).into())
            } else if address.is_none() {
                Some(
                    tr!(
                        locale,
                        "devices.connect.missing_address",
                        target = locale.text(target)
                    )
                    .into(),
                )
            } else {
                connect_disabled.then(|| locale.text("devices.connect.busy").into())
            };
            let click_id = device.device_id.clone();
            let address_owned = address.map(str::to_owned);
            let connect_port = hub.discovered_port;
            items.push(
                make_tile(
                    format!("hub-connect-{device_id}"),
                    connect_label,
                    description,
                    IconName::Wifi,
                    palette.accent,
                    connect_disabled,
                )
                .when(interactive && !connect_disabled, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        let Some(addr) = address_owned.clone() else {
                            return;
                        };
                        if this.state.connect_pending.is_some() {
                            return;
                        }
                        this.state.connect_pending = Some(click_id.clone());
                        this.toast(cx, confirm);
                        let device_id = click_id.clone();
                        cx.notify();
                        cx.spawn(async move |this, app| {
                            let result = DaemonClient::new()
                                .connect_device(&addr, &device_id, connect_port)
                                .await;
                            if let Err(error) = result {
                                let _ = this.update(app, |view, cx| {
                                    if view.state.take_pending_connect(&device_id) {
                                        view.toast(
                                            cx,
                                            diagnostic::message(diagnostic::context(
                                                "device.connection_failed",
                                                error,
                                            )),
                                        );
                                        cx.notify();
                                    }
                                });
                            }
                        })
                        .detach();
                    }))
                })
                .into_any_element(),
            );

            if hub.is_saved {
                let forget_id = device.device_id.clone();
                items.push(
                    make_tile(
                        format!("hub-forget-{device_id}"),
                        ("devices.forget", "devices.forget_action"),
                        None,
                        IconName::Trash,
                        palette.danger,
                        false,
                    )
                    .when(interactive, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.forget_device(forget_id.clone(), cx);
                        }))
                    })
                    .into_any_element(),
                );
            }
        }

        div()
            .when(interactive, |el| el.occlude())
            .flex_shrink_0()
            .mt(px(lerp(2.0, 10.0, progress)))
            .p(px(TOOLBAR_PADDING))
            .opacity(progress)
            .bg(palette.elevated_bg.opacity(0.96))
            .rounded(px(RADIUS_DIALOG))
            .shadow(vec![BoxShadow {
                color: palette.shadow_md.opacity(progress),
                blur_radius: px(18.0),
                spread_radius: px(-2.0),
                offset: point(px(0.0), px(6.0)),
                inset: false,
            }])
            .when(interactive, |el| {
                el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            })
            .flex()
            .items_center()
            .children(items)
    }
}
