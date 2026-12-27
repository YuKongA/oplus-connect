use super::*;

// ── Floating popover menu primitives ────────────────────────────────────────

pub fn ui_popover_backdrop(
    id: impl Into<ElementId>,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let close = std::rc::Rc::new(on_close);
    let close_right = std::rc::Rc::clone(&close);
    div()
        .id(id.into())
        .occlude()
        .absolute()
        .inset_0()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            close(window, cx);
        })
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            cx.stop_propagation();
            close_right(window, cx);
        })
        .on_scroll(|_, _, cx| cx.stop_propagation())
}

pub fn ui_popover_surface(id: impl Into<ElementId>, palette: ThemePalette) -> Stateful<Div> {
    div()
        .id(id.into())
        .occlude()
        .bg(palette.elevated_bg)
        .rounded(px(RADIUS_CARD_SM))
        .p(px(4.0))
        .gap(px(2.0))
        .shadow(vec![BoxShadow {
            color: palette.shadow_md,
            blur_radius: px(28.0),
            spread_radius: px(0.0),
            offset: point(px(0.0), px(8.0)),
            inset: false,
        }])
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .flex()
        .flex_col()
}

pub fn ui_popover_menu_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    palette: ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id.into())
        .control(label.clone(), true, palette)
        .aria_selected(active)
        .w_full()
        .flex_shrink_0()
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(RADIUS_SM))
        .bg(if active {
            palette.surface_hover
        } else {
            transparent_black()
        })
        .cursor_pointer()
        .hover(move |s| s.bg(palette.surface_hover))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(FONT_BODY_SM))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(palette.text_primary)
                .child(label),
        )
        .when(active, |row| {
            row.child(
                Icon::new(IconName::Check)
                    .size(px(13.0))
                    .flex_shrink_0()
                    .text_color(palette.accent),
            )
        })
}
