use super::*;

// ── Window drag & floating window controls ──────────────────────────────────

pub trait WindowDragExt: Sized {
    fn window_drag_area(self) -> Self;
}

impl<T: InteractiveElement> WindowDragExt for T {
    fn window_drag_area(self) -> Self {
        #[cfg(target_os = "windows")]
        let element = self.window_control_area(WindowControlArea::Drag);

        #[cfg(not(target_os = "windows"))]
        let element = self
            .on_mouse_down(MouseButton::Left, |event, window, cx| {
                cx.stop_propagation();
                if event.click_count == 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            })
            .on_mouse_down(MouseButton::Right, |event, window, cx| {
                cx.stop_propagation();
                window.show_window_menu(event.position);
            });

        element
    }
}

#[cfg(target_os = "macos")]
pub fn ui_window_controls(
    _id_prefix: &'static str,
    _palette: ThemePalette,
    _window: &Window,
    _locale: crate::i18n::Locale,
) -> Div {
    div()
}

#[cfg(not(target_os = "macos"))]
pub fn ui_window_controls(
    id_prefix: &'static str,
    palette: ThemePalette,
    window: &Window,
    locale: crate::i18n::Locale,
) -> Div {
    let hover = palette.win_ctrl_hover;
    let fg = palette.text_secondary;
    let max_icon = if window.is_maximized() {
        IconName::WindowRestore
    } else {
        IconName::WindowMaximize
    };
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(4.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id((id_prefix, 1usize))
                .control(locale.text("window.minimize"), true, palette)
                .size(px(28.0))
                .rounded(px(RADIUS_CONTROL))
                .bg(palette.win_ctrl_bg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .flex()
                .items_center()
                .justify_center()
                .on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.minimize_window();
                })
                .child(
                    Icon::new(IconName::WindowMinimize)
                        .size(px(14.0))
                        .mt(px(0.5))
                        .text_color(fg),
                ),
        )
        .child(
            div()
                .id((id_prefix, 2usize))
                .control(
                    locale.text(if window.is_maximized() {
                        "window.restore"
                    } else {
                        "window.maximize"
                    }),
                    true,
                    palette,
                )
                .size(px(28.0))
                .rounded(px(RADIUS_CONTROL))
                .bg(palette.win_ctrl_bg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .flex()
                .items_center()
                .justify_center()
                .on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.zoom_window();
                })
                .child(Icon::new(max_icon).size(px(14.0)).text_color(fg)),
        )
        .child(
            div()
                .id((id_prefix, 3usize))
                .control(locale.text("window.close"), true, palette)
                .size(px(28.0))
                .rounded(px(RADIUS_CONTROL))
                .bg(palette.win_ctrl_bg)
                .cursor_pointer()
                .hover(move |s| s.bg(palette.danger_bg))
                .flex()
                .items_center()
                .justify_center()
                .on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.remove_window();
                })
                .child(
                    Icon::new(IconName::WindowClose)
                        .size(px(14.0))
                        .text_color(fg),
                ),
        )
}

#[cfg(target_os = "macos")]
pub fn ui_floating_window_controls(
    id_prefix: &'static str,
    _palette: ThemePalette,
    _window: &Window,
    _locale: crate::i18n::Locale,
) -> Stateful<Div> {
    div().id((id_prefix, 0usize))
}

#[cfg(not(target_os = "macos"))]
pub fn ui_floating_window_controls(
    id_prefix: &'static str,
    palette: ThemePalette,
    window: &Window,
    locale: crate::i18n::Locale,
) -> Stateful<Div> {
    div()
        .id((id_prefix, 0usize))
        .absolute()
        .top_0()
        .right(px(10.0))
        .h(px(PAGE_HEADER_HEIGHT_PX))
        .flex()
        .items_center()
        .child(ui_window_controls(id_prefix, palette, window, locale))
}

/// Corner radii for content surfaces sitting inside `WindowBorder`'s 1px frame.
pub fn inner_window_radii(window: &Window, cx: &App) -> Corners<Pixels> {
    let outer = gpui_kit::component::window_corner_radii(window, cx);
    let inset = |r: Pixels| if r > px(1.0) { r - px(1.0) } else { px(0.0) };
    Corners {
        top_left: inset(outer.top_left),
        top_right: inset(outer.top_right),
        bottom_left: inset(outer.bottom_left),
        bottom_right: inset(outer.bottom_right),
    }
}

/// Visible window content size after subtracting client-decoration shadow paddings.
pub fn window_content_size(window: &Window) -> Size<Pixels> {
    let pads = gpui_kit::component::window_paddings(window);
    window.viewport_size() - size(pads.left + pads.right, pads.top + pads.bottom)
}

/// Applies `inner_window_radii` consistently so full-bleed surfaces and modal
/// scrims stay clipped inside rounded client-decorated window frames.
pub trait WindowCornersExt: Styled + Sized {
    fn rounded_window_corners(self, corners: Corners<Pixels>) -> Self {
        self.rounded_tl(corners.top_left)
            .rounded_tr(corners.top_right)
            .rounded_bl(corners.bottom_left)
            .rounded_br(corners.bottom_right)
    }

    fn rounded_window_left(self, corners: Corners<Pixels>) -> Self {
        self.rounded_tl(corners.top_left)
            .rounded_bl(corners.bottom_left)
    }

    fn rounded_window_right(self, corners: Corners<Pixels>) -> Self {
        self.rounded_tr(corners.top_right)
            .rounded_br(corners.bottom_right)
    }
}

impl<T: Styled> WindowCornersExt for T {}
