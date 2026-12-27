//! Shared visual tokens, page chrome, and clean UI primitives modeled on a
//! modern native desktop design language (floating cards over soft neutral
//! canvases, capsule segmented controls, and crisp typographic hierarchy).

use crate::theme::ThemePalette;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

/// A focused GPUI Div already synthesizes a single click on Enter/Space.
/// gpui-kit Root handles Tab/Shift-Tab, including nested focus traps.
pub(crate) trait ControlExt {
    fn control(self, label: impl Into<SharedString>, enabled: bool, palette: ThemePalette) -> Self;
}

impl ControlExt for Stateful<Div> {
    fn control(self, label: impl Into<SharedString>, enabled: bool, palette: ThemePalette) -> Self {
        self.role(Role::Button)
            .aria_label(label)
            .when(!enabled, |el| {
                el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .when(enabled, |el| {
                el.focusable()
                    .tab_index(0)
                    .focus_visible(move |s| s.border_2().border_color(palette.accent).visible())
            })
    }
}

// ── Layout & geometry tokens ────────────────────────────────────────────────

pub const SIDEBAR_WIDTH_PX: f32 = 174.0;
pub const SIDEBAR_PADDING_X_PX: f32 = 10.0;
pub const SIDEBAR_ITEM_HEIGHT_PX: f32 = 36.0;
pub const PAGE_HEADER_HEIGHT_PX: f32 = if cfg!(target_os = "macos") {
    56.0
} else {
    48.0
};
pub const PAGE_CONTROL_HEIGHT_PX: f32 = 34.0;
pub(crate) const ICON_BUTTON_SIZE_PX: f32 = 28.0;
pub(crate) const DIALOG_HEADER_HEIGHT_PX: f32 = 56.0;
pub(crate) const DIALOG_INSET_PX: f32 = 20.0;
pub(crate) const DIALOG_WIDTH_PX: f32 = 420.0;

/// Safe inset at the right end of page headers so non-macOS floating window
/// controls never overlap page actions.
pub const WIN_CONTROLS_SAFE_RIGHT_PX: f32 = if cfg!(target_os = "macos") {
    16.0
} else {
    116.0
};

/// Single-side padding inside a 28px icon button holding a 16px glyph, used to
/// optically align endpoint icons with the page margin.
#[cfg(target_os = "macos")]
const ICON_BUTTON_OPTICAL_INSET_PX: f32 = 6.0;

// ── Typography scale ────────────────────────────────────────────────────────

pub const FONT_XS: f32 = 11.0;
pub const FONT_CAPTION_COMPACT: f32 = 11.5;
pub const FONT_CAPTION: f32 = 12.0;
pub const FONT_BODY_SM: f32 = 12.5;
pub const FONT_BODY_COMPACT: f32 = 13.0;
pub const FONT_MD: f32 = 13.5;
pub const FONT_BODY_LG: f32 = 14.0;
pub const FONT_LG: f32 = 14.5;
pub const FONT_TITLE: f32 = 15.0;
pub const FONT_PAGE_TITLE: f32 = 19.0;

// ── Corner radius scale ─────────────────────────────────────────────────────

pub const RADIUS_SM: f32 = 6.0;
pub const RADIUS_CONTROL: f32 = 7.0;
pub const RADIUS_MD: f32 = 8.0;
pub const RADIUS_CARD_SM: f32 = 10.0;
pub const RADIUS_CARD: f32 = 12.0;
pub const RADIUS_CARD_LG: f32 = 14.0;
pub const RADIUS_DIALOG: f32 = 16.0;

// ── Record row geometry ─────────────────────────────────────────────────────

pub const RECORD_HEIGHT_PX: f32 = 64.0;
pub const RECORD_ICON_PX: f32 = 36.0;
pub const RECORD_SIDE_PADDING_PX: f32 = 16.0;
pub const RECORD_CONTENT_GAP_PX: f32 = 12.0;
pub const RECORD_TITLE_OFFSET_PX: f32 =
    RECORD_SIDE_PADDING_PX + RECORD_ICON_PX + RECORD_CONTENT_GAP_PX;

mod window;
pub use window::*;

// ── PageLayout ──────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub struct PageLayout {
    pub inset: Pixels,
    pub title_inset: Pixels,
    pub content_width: f32,
    pub top_right: Pixels,
    pub bottom_right: Pixels,
}

impl PageLayout {
    pub fn new(window_width: f32) -> Self {
        let inset = if window_width < 880.0 { 18.0 } else { 24.0 };
        Self {
            inset: px(inset),
            title_inset: px(inset),
            content_width: (window_width - SIDEBAR_WIDTH_PX - 2.0 - 2.0 * inset).max(0.0),
            top_right: px(0.0),
            bottom_right: px(0.0),
        }
    }

    /// Aligns page title & leading filter text with the inner left edge of
    /// record cards (`inset + 16px`), subtracting client-side shadow insets and
    /// capturing the right-edge corner radii for GPUI background clipping.
    pub fn for_records(window: &Window, cx: &App) -> Self {
        let paddings = gpui_kit::component::window_paddings(window);
        let visible_width = f32::from(window.bounds().size.width - paddings.left - paddings.right);
        let layout = Self::new(visible_width);
        let corners = inner_window_radii(window, cx);
        Self {
            title_inset: layout.inset + px(RECORD_SIDE_PADDING_PX),
            top_right: corners.top_right,
            bottom_right: corners.bottom_right,
            ..layout
        }
    }

    pub fn page(self, title: impl Into<SharedString>, palette: ThemePalette, tools: Div) -> Div {
        div()
            .relative()
            .size_full()
            .rounded_tr(self.top_right)
            .rounded_br(self.bottom_right)
            .bg(palette.bg_canvas)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                self.bar()
                    .child(self.title(title, palette).flex_shrink_0())
                    .child(tools.flex_1().min_w_0().flex().items_center().gap(px(12.0))),
            )
    }

    pub fn bar(self) -> Div {
        div()
            .w_full()
            .h(px(PAGE_HEADER_HEIGHT_PX))
            .flex_shrink_0()
            .pl(self.title_inset)
            .pr(self.inset.max(px(WIN_CONTROLS_SAFE_RIGHT_PX)))
            .flex()
            .items_center()
            .gap(px(8.0))
            .window_drag_area()
    }

    pub fn title(self, text: impl Into<SharedString>, palette: ThemePalette) -> Div {
        div()
            .truncate()
            .text_size(px(FONT_PAGE_TITLE))
            .line_height(px(28.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.text_primary)
            .child(text.into())
    }

    pub fn actions() -> Div {
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }

    pub fn trailing_icon<T: Styled>(button: T) -> T {
        #[cfg(target_os = "macos")]
        {
            button.mr(px(-ICON_BUTTON_OPTICAL_INSET_PX))
        }
        #[cfg(not(target_os = "macos"))]
        {
            button
        }
    }

    pub fn body() -> Div {
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
    }

    pub fn empty_state(
        icon: IconName,
        title: impl Into<SharedString>,
        hint: impl Into<SharedString>,
        palette: ThemePalette,
    ) -> Div {
        let hint = hint.into();
        record_surface(palette)
            .px(px(24.0))
            .py(px(40.0))
            .flex()
            .flex_col()
            .items_center()
            .text_center()
            .gap(px(4.0))
            .child(
                Icon::new(icon)
                    .size(px(32.0))
                    .mb(px(4.0))
                    .text_color(palette.text_muted),
            )
            .child(record_title(palette).max_w_full().child(title.into()))
            .when(!hint.is_empty(), |col| {
                col.child(record_meta(palette).max_w_full().child(hint))
            })
    }
}

mod buttons;
pub use buttons::*;

// ── Cards, rows, switches, progress ─────────────────────────────────────────

pub(crate) fn dialog_bg(palette: ThemePalette) -> Hsla {
    if palette.is_dark {
        palette.bg_canvas
    } else {
        palette.card_bg
    }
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

pub fn ui_grouped_card(palette: ThemePalette) -> Div {
    div()
        .w_full()
        .px(px(16.0))
        .rounded(px(RADIUS_CARD))
        .bg(if palette.is_dark {
            palette.card_bg
        } else {
            palette.elevated_bg
        })
        .flex()
        .flex_col()
}

pub fn ui_section_label(title: impl Into<SharedString>, palette: ThemePalette) -> Div {
    div()
        .px(px(16.0))
        .mb(px(6.0))
        .whitespace_nowrap()
        .text_size(px(FONT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.text_secondary)
        .child(title.into())
}

mod switch;
pub use switch::*;

pub fn ui_control_row(
    title: impl Into<SharedString>,
    subtitle: Option<&'static str>,
    last: bool,
    palette: ThemePalette,
    control: impl IntoElement,
) -> Div {
    div()
        .w_full()
        .py(px(10.0))
        .min_h(px(48.0))
        .when(!last, |row| {
            row.border_b_1().border_color(palette.surface_hover)
        })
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
                        .child(title.into()),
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
        .child(control)
}

pub fn ui_kv_row(
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    last: bool,
    palette: ThemePalette,
) -> Div {
    div()
        .w_full()
        .py(px(9.0))
        .min_h(px(38.0))
        .when(!last, |row| {
            row.border_b_1().border_color(palette.surface_hover)
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_size(px(FONT_MD))
                .text_color(palette.text_secondary)
                .child(label.into()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .justify_end()
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(px(FONT_BODY_COMPACT))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(value.into()),
                ),
        )
}

pub fn ui_progress_bar(ratio: f32, palette: ThemePalette) -> Div {
    let clamped = ratio.clamp(0.01, 1.0);
    div()
        .w_full()
        .h(px(4.0))
        .rounded_full()
        .bg(palette.progress_track_bg)
        .overflow_hidden()
        .child(
            div()
                .w(relative(clamped))
                .h_full()
                .rounded_full()
                .bg(palette.accent_solid),
        )
}

pub fn ui_danger_pill(label: impl Into<SharedString>, palette: ThemePalette) -> Div {
    div()
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(2.0))
        .rounded_full()
        .bg(palette.danger_bg)
        .text_size(px(FONT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.danger)
        .child(label.into())
}

mod records;
pub use records::*;

mod popover;
pub use popover::*;

// ── Floating feedback toast pill ────────────────────────────────────────────

pub fn render_feedback_toast(
    msg: SharedString,
    progress: f32,
    palette: ThemePalette,
) -> Stateful<Div> {
    div()
        .id("workspace-feedback-toast")
        .absolute()
        .bottom(px(14.0 + 8.0 * progress))
        .left_0()
        .right_0()
        .px(px(24.0))
        .opacity(progress)
        .flex()
        .justify_center()
        .child(
            div()
                .max_w(px(540.0))
                .px(px(16.0))
                .py(px(8.0))
                .rounded_full()
                .bg(palette.toast_bg)
                .shadow(vec![BoxShadow {
                    color: palette.shadow_lg.opacity(progress),
                    blur_radius: px(14.0),
                    spread_radius: px(0.0),
                    offset: point(px(0.0), px(4.0)),
                    inset: false,
                }])
                .truncate()
                .text_size(px(FONT_BODY_COMPACT))
                .font_weight(FontWeight::MEDIUM)
                .text_color(white())
                .child(msg),
        )
}

#[cfg(test)]
mod control_tests {
    use super::{ControlExt, ThemePalette};
    use gpui_kit::{
        Context, Element, InteractiveElement, IntoElement, ParentElement, Render,
        StatefulInteractiveElement, Styled, TestAppContext, Window, div, px,
    };
    use std::{cell::RefCell, rc::Rc};

    // GPUI's debug JSON omits the disabled bit. Inspect the actual AccessKit
    // node after the same metadata and prepaint hooks used by GPUI.
    #[derive(Default)]
    struct Probe {
        observed: Rc<RefCell<Vec<(String, bool)>>>,
    }

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let palette =
                ThemePalette::resolve(crate::theme::ThemeMode::Light, window.appearance());
            self.observed.borrow_mut().clear();
            div().children(
                [("Unavailable", false), ("Send", true)].map(|(name, enabled)| {
                    let mut button = div().id(name).control(name, enabled, palette);
                    let observed = self.observed.clone();
                    StatefulInteractiveElement::a11y_synthetic_children(
                        div()
                            .id(name)
                            .role(button.a11y_role().unwrap())
                            .size(px(40.)),
                        move |tree| {
                            button.write_a11y_info(tree.parent_node());
                            Element::a11y_synthetic_children(&mut button, &mut None, tree);
                            let node = tree.parent_node();
                            observed
                                .borrow_mut()
                                .push((node.label().unwrap().to_owned(), node.is_disabled()));
                        },
                    )
                }),
            )
        }
    }

    #[test]
    fn unavailable_actions_keep_their_name_and_announce_disabled() {
        let mut app = TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, _| Probe::default());
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(
                *view.read(cx).observed.borrow(),
                [("Unavailable".to_owned(), true), ("Send".to_owned(), false)]
            );
        });
    }
}
