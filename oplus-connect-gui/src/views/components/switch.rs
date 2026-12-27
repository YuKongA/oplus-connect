use super::*;
use crate::app::settings::{SettingsAction, SettingsPanel};

fn blend_srgb(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let a: Rgba = from.into();
    let b: Rgba = to.into();
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
    .into()
}

pub fn ui_switch_track(visual: crate::state::SwitchVisual, palette: ThemePalette) -> Div {
    const TRACK_W: f32 = 40.0;
    const TRACK_H: f32 = 22.0;
    const THUMB_BASE: f32 = 16.0;
    const THUMB_START: f32 = 3.0;
    const THUMB_TRAVEL: f32 = TRACK_W - THUMB_BASE - THUMB_START * 2.0;

    let thumb_size = (THUMB_BASE * visual.scale).clamp(12.0, TRACK_H - 1.5);
    let thumb_left = THUMB_START + visual.position * THUMB_TRAVEL - (thumb_size - THUMB_BASE) * 0.5;
    let thumb_top = (TRACK_H - thumb_size) * 0.5;
    let track_bg = blend_srgb(palette.switch_off_bg, palette.accent_solid, visual.color_t);

    div()
        .relative()
        .w(px(TRACK_W))
        .h(px(TRACK_H))
        .flex_shrink_0()
        .rounded_full()
        .overflow_hidden()
        .bg(track_bg)
        .child(
            div()
                .absolute()
                .left(px(thumb_left))
                .top(px(thumb_top))
                .size(px(thumb_size))
                .rounded_full()
                .bg(white())
                .shadow(vec![BoxShadow {
                    color: palette.shadow_sm,
                    blur_radius: px(2.0),
                    spread_radius: px(0.0),
                    offset: point(px(0.0), px(1.0)),
                    inset: false,
                }]),
        )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ui_switch_row(
    id: &'static str,
    title: impl Into<SharedString>,
    subtitle: Option<&'static str>,
    checked: bool,
    visual: crate::state::SwitchVisual,
    last: bool,
    palette: ThemePalette,
    cx: &Context<SettingsPanel>,
    action: SettingsAction,
) -> Stateful<Div> {
    let title = title.into();
    div()
        .id(id)
        .control(title.clone(), true, palette)
        .role(Role::Switch)
        .aria_toggled(if checked {
            Toggled::True
        } else {
            Toggled::False
        })
        .w_full()
        .py(px(10.0))
        .min_h(px(46.0))
        .when(!last, |row| {
            row.border_b_1().border_color(palette.surface_hover)
        })
        .cursor_pointer()
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            this.update_switches(cx, |s| {
                s.set_hovered(id, checked, *hovered, std::time::Instant::now())
            });
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.update_switches(cx, |s| {
                    s.set_pressed(id, checked, true, std::time::Instant::now())
                });
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.update_switches(cx, |s| {
                    s.set_pressed(id, checked, false, std::time::Instant::now())
                });
            }),
        )
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(action)))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(FONT_BODY_LG))
                        .text_color(palette.text_primary)
                        .child(title),
                )
                .when_some(subtitle, |el, sub| {
                    el.child(
                        div()
                            .text_size(px(FONT_CAPTION))
                            .text_color(palette.text_secondary)
                            .child(sub),
                    )
                }),
        )
        .child(ui_switch_track(visual, palette))
}
