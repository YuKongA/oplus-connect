use super::*;
use gpui_kit::base::{Dialog, DialogPopup};

/// Background fill shared by modal dialog cards.
pub(crate) fn dialog_bg(palette: ThemePalette) -> Hsla {
    if palette.is_dark {
        palette.bg_canvas
    } else {
        palette.card_bg
    }
}

/// Elevation shadow shared by modal dialog cards.
pub(crate) fn dialog_shadow(palette: ThemePalette, opacity: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: palette.shadow_lg.opacity(opacity),
        blur_radius: px(24.0),
        spread_radius: px(0.0),
        offset: point(px(0.0), px(8.0)),
        inset: false,
    }]
}

/// Shared elevated dialog surface styling: rounded corners, modal background,
/// and elevation shadow.
pub(crate) fn dialog_surface<T: Styled>(el: T, palette: ThemePalette, shadow_opacity: f32) -> T {
    el.rounded(px(RADIUS_DIALOG))
        .bg(dialog_bg(palette))
        .shadow(dialog_shadow(palette, shadow_opacity))
}

pub(crate) fn dialog_title(title: &'static str, palette: ThemePalette) -> Div {
    div()
        .min_w_0()
        .text_size(px(17.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text_primary)
        .child(title)
}

/// Inset the circular hit area equally on the top and the trailing edge.
/// Body content keeps its own alignment, independent of the icon's padding.
pub(crate) fn dialog_header(
    title: &'static str,
    close_id: &'static str,
    disabled: bool,
    locale: crate::i18n::Locale,
    palette: ThemePalette,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let inset = (DIALOG_HEADER_HEIGHT_PX - ICON_BUTTON_SIZE_PX) / 2.;
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(12.))
        .pl(px(DIALOG_INSET_PX))
        .pr(px(inset))
        .py(px(inset))
        .child(dialog_title(title, palette).flex_1())
        .child(
            ui_icon_button(
                close_id,
                IconName::X,
                palette.text_secondary,
                locale.text("approval.close"),
                disabled,
                palette,
            )
            .when(!disabled, |button| button.on_click(on_close))
            .test_support(),
        )
}

/// Full-window dimming backdrop aligned to `WindowBorder`'s inner corner radii.
pub(crate) fn modal_scrim(palette: ThemePalette, opacity: f32, window: &Window, cx: &App) -> Div {
    div()
        .absolute()
        .inset_0()
        .rounded_window_corners(inner_window_radii(window, cx))
        .bg(palette.scrim_light.opacity(opacity))
}

/// Full-window `gpui_kit::base::Dialog` host constrained inside client
/// decoration shadow paddings, with Escape and backdrop-press dismissal
/// disabled so each caller explicitly owns its keyboard and close policy.
pub(crate) fn modal_dialog(
    title: &'static str,
    focus: FocusHandle,
    popup: DialogPopup,
    window: &Window,
    cx: &mut App,
) -> Dialog {
    let pads = gpui_kit::component::window_paddings(window);
    let view_size = window_content_size(window);
    Dialog::new(cx)
        .top(pads.top)
        .left(pads.left)
        .w(view_size.width)
        .h(view_size.height)
        .accessibility_label(title)
        .focus_handle(focus)
        .close_on_escape(false)
        .close_on_backdrop_press(false)
        .backdrop(div().size_full().occlude())
        .popup(popup)
}
