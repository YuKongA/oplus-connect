//! Shared visual tokens, page chrome, and clean UI primitives modeled on a
//! modern native desktop design language (floating cards over soft neutral
//! canvases, capsule segmented controls, and crisp typographic hierarchy).

use crate::theme::ThemePalette;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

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
) -> Div {
    div()
}

#[cfg(not(target_os = "macos"))]
pub fn ui_window_controls(id_prefix: &'static str, palette: ThemePalette, window: &Window) -> Div {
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
) -> Stateful<Div> {
    div().id((id_prefix, 0usize))
}

#[cfg(not(target_os = "macos"))]
pub fn ui_floating_window_controls(
    id_prefix: &'static str,
    palette: ThemePalette,
    window: &Window,
) -> Stateful<Div> {
    div()
        .id((id_prefix, 0usize))
        .absolute()
        .top_0()
        .right(px(10.0))
        .h(px(PAGE_HEADER_HEIGHT_PX))
        .flex()
        .items_center()
        .child(ui_window_controls(id_prefix, palette, window))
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

// ── Buttons ─────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiButtonVariant {
    Primary,
    Subtle,
    DangerTint,
}

impl UiButtonVariant {
    fn colors(self, palette: ThemePalette) -> (Hsla, Hsla) {
        match self {
            Self::Primary => (palette.accent_solid, white()),
            Self::Subtle => (palette.subtle_btn_bg, palette.text_secondary),
            Self::DangerTint => (palette.danger_bg, palette.danger),
        }
    }

    fn apply_hover(self, style: StyleRefinement, palette: ThemePalette) -> StyleRefinement {
        match self {
            Self::Primary => style.bg(palette.accent_hover),
            Self::Subtle => style.bg(palette.subtle_btn_hover),
            Self::DangerTint => style.opacity(0.88),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiButtonSize {
    Sm,
    Md,
}

impl UiButtonSize {
    fn height_px(self) -> f32 {
        match self {
            Self::Sm => 28.0,
            Self::Md => 30.0,
        }
    }
}

pub fn ui_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    variant: UiButtonVariant,
    size: UiButtonSize,
    disabled: bool,
    palette: ThemePalette,
) -> Stateful<Div> {
    let (bg_col, fg_col) = variant.colors(palette);

    div()
        .id(id)
        .flex_shrink_0()
        .whitespace_nowrap()
        .h(px(size.height_px()))
        .px(px(12.0))
        .rounded(px(RADIUS_CONTROL))
        .bg(bg_col)
        .when(disabled, |el| el.opacity(0.45))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| variant.apply_hover(s, palette))
        })
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .text_size(px(FONT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg_col)
        .child(label.into())
}

pub fn ui_pill_button(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
    variant: UiButtonVariant,
    disabled: bool,
    palette: ThemePalette,
) -> Stateful<Div> {
    let (bg_col, fg_col) = variant.colors(palette);

    div()
        .id(id)
        .flex_shrink_0()
        .whitespace_nowrap()
        .h(px(30.0))
        .px(px(12.0))
        .rounded_full()
        .bg(bg_col)
        .when(disabled, |el| el.opacity(0.45))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| variant.apply_hover(s, palette))
        })
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.0))
        .text_size(px(FONT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg_col)
        .child(Icon::new(icon).size(px(14.0)).text_color(fg_col))
        .child(label.into())
}

/// Inline two-step clear-history action: renders a trailing circular trash icon
/// until armed, then expands into a danger-tinted confirmation pill.
pub fn ui_clear_history_button(
    id: impl Into<ElementId>,
    tooltip_label: &'static str,
    confirm_label: &'static str,
    confirming: bool,
    palette: ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    if confirming {
        ui_button(
            id,
            confirm_label,
            UiButtonVariant::DangerTint,
            UiButtonSize::Sm,
            false,
            palette,
        )
        .rounded_full()
        .on_click(on_click)
        .into_any_element()
    } else {
        PageLayout::trailing_icon(
            ui_icon_button(
                id,
                IconName::Trash,
                palette.text_secondary,
                tooltip_label,
                false,
                palette,
            )
            .on_click(on_click),
        )
        .into_any_element()
    }
}

pub fn ui_icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    tint: Hsla,
    tooltip_text: impl Into<SharedString>,
    disabled: bool,
    palette: ThemePalette,
) -> Stateful<Div> {
    let tip = tooltip_text.into();
    let tip_for_aria = tip.clone();
    div()
        .id(id)
        .flex_shrink_0()
        .size(px(28.0))
        .rounded_full()
        .aria_label(tip_for_aria)
        .flex()
        .items_center()
        .justify_center()
        .when(disabled, |el| el.opacity(0.4))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(palette.subtle_btn_hover))
                .tooltip(move |window, cx| {
                    crate::theme::Theme::apply_ui_font(Tooltip::new(tip.clone()), cx)
                        .build(window, cx)
                })
        })
        .child(Icon::new(icon).size(px(16.0)).text_color(tint))
}

// ── Segmented control ───────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentedSize {
    Md,
    PageInline,
}

pub type SegmentedClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub struct SegmentedOption {
    pub id: ElementId,
    pub label: SharedString,
    pub selected: bool,
    pub on_click: SegmentedClickHandler,
}

pub fn ui_segmented_control(
    size: SegmentedSize,
    palette: ThemePalette,
    options: Vec<SegmentedOption>,
) -> Div {
    let page = size == SegmentedSize::PageInline;
    let track_padding = if page { 3.0 } else { 2.5 };
    let (track_h, track_r, item_r, font) = match size {
        SegmentedSize::Md => (30.0, RADIUS_MD, RADIUS_SM, FONT_CAPTION),
        SegmentedSize::PageInline => {
            let radius = PAGE_CONTROL_HEIGHT_PX / 2.0;
            (
                PAGE_CONTROL_HEIGHT_PX,
                radius,
                radius - track_padding,
                FONT_BODY_COMPACT,
            )
        }
    };

    div()
        .h(px(track_h))
        .p(px(track_padding))
        .rounded(px(track_r))
        .bg(if page {
            palette.list_control
        } else {
            palette.subtle_btn_hover
        })
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(2.0))
        .children(options.into_iter().map(move |opt| {
            let selected = opt.selected;
            let on_click = opt.on_click;
            div()
                .id(opt.id)
                .h_full()
                .px(px(10.0))
                .rounded(px(item_r))
                .bg(if selected {
                    palette.segmented_active_bg
                } else {
                    transparent_black()
                })
                .when(selected && !palette.is_dark, |el| {
                    el.shadow(vec![BoxShadow {
                        color: palette.shadow_sm,
                        blur_radius: px(3.0),
                        spread_radius: px(0.0),
                        offset: point(px(0.0), px(1.0)),
                        inset: false,
                    }])
                })
                .cursor_pointer()
                .hover(move |s| {
                    if selected {
                        s
                    } else {
                        s.bg(palette.surface_hover).text_color(palette.text_primary)
                    }
                })
                .on_click(move |ev, window, cx| on_click(ev, window, cx))
                .flex()
                .items_center()
                .justify_center()
                .whitespace_nowrap()
                .text_size(px(font))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if selected {
                    palette.text_primary
                } else {
                    palette.text_secondary
                })
                .child(opt.label)
        }))
}

// ── Cards, rows, switches, progress ─────────────────────────────────────────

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
pub fn ui_switch_row(
    id: &'static str,
    title: impl Into<SharedString>,
    subtitle: Option<&'static str>,
    checked: bool,
    visual: crate::state::SwitchVisual,
    last: bool,
    palette: ThemePalette,
    cx: &mut Context<crate::RootView>,
    on_click: impl Fn(&mut crate::RootView, &ClickEvent, &mut Window, &mut Context<crate::RootView>)
    + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .py(px(10.0))
        .min_h(px(46.0))
        .when(!last, |row| {
            row.border_b_1().border_color(palette.surface_hover)
        })
        .cursor_pointer()
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if this.state.switch_springs.set_hovered(
                id,
                checked,
                *hovered,
                std::time::Instant::now(),
            ) {
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                if this.state.switch_springs.set_pressed(
                    id,
                    checked,
                    true,
                    std::time::Instant::now(),
                ) {
                    cx.notify();
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                if this.state.switch_springs.set_pressed(
                    id,
                    checked,
                    false,
                    std::time::Instant::now(),
                ) {
                    cx.notify();
                }
            }),
        )
        .on_click(cx.listener(move |this, event, window, cx| {
            this.state
                .switch_springs
                .set_pressed(id, checked, false, std::time::Instant::now());
            on_click(this, event, window, cx);
        }))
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
        .child(ui_switch_track(visual, palette))
}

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

// ── Record row primitives ───────────────────────────────────────────────────

pub fn record_surface(palette: ThemePalette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .rounded(px(RADIUS_CARD_LG))
        .bg(palette.elevated_bg)
}

pub fn record_panel_header(
    title: impl Into<SharedString>,
    count: usize,
    palette: ThemePalette,
    trailing: Option<AnyElement>,
) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .px(px(RECORD_SIDE_PADDING_PX))
        .pt(px(12.0))
        .pb(px(8.0))
        .child(
            div()
                .w_full()
                .h(px(PAGE_CONTROL_HEIGHT_PX))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(FONT_TITLE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(title.into()),
                        )
                        .when(count > 0, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(FONT_CAPTION))
                                    .text_color(palette.text_muted)
                                    .child(count.to_string()),
                            )
                        }),
                )
                .children(trailing),
        )
}

pub fn record_row_divider(palette: ThemePalette) -> Div {
    div()
        .absolute()
        .top_0()
        .left(px(RECORD_TITLE_OFFSET_PX))
        .right(px(20.0))
        .h(px(1.0))
        .bg(palette.border.opacity(0.5))
}

pub fn record_row(id: impl Into<ElementId>, first: bool, palette: ThemePalette) -> Stateful<Div> {
    div()
        .id(id)
        .group("record-row")
        .relative()
        .w_full()
        .min_w_0()
        .min_h(px(RECORD_HEIGHT_PX))
        .px(px(RECORD_SIDE_PADDING_PX))
        .flex()
        .items_center()
        .gap(px(RECORD_CONTENT_GAP_PX))
        .hover(move |s| s.bg(palette.surface_hover))
        .active(move |s| s.bg(palette.accent.opacity(0.08)))
        .when(!first, |row| row.child(record_row_divider(palette)))
}

pub fn record_text() -> Div {
    div().flex_1().min_w_0().flex().flex_col().gap(px(2.0))
}

pub fn record_title(palette: ThemePalette) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(px(FONT_BODY_LG))
        .line_height(px(20.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.text_primary)
}

pub fn record_meta(palette: ThemePalette) -> Div {
    div()
        .min_w_0()
        .text_size(px(FONT_CAPTION))
        .line_height(px(18.0))
        .text_color(palette.text_muted.blend(palette.text_primary.opacity(0.24)))
}

/// Hover-revealed delete action that always reserves its 28px width so sibling
/// actions and timestamps never shift horizontally.
pub fn record_delete_button(
    id: impl Into<ElementId>,
    label: &'static str,
    palette: ThemePalette,
) -> Stateful<Div> {
    div()
        .id(id)
        .aria_label(label)
        .size(px(28.0))
        .flex_shrink_0()
        .rounded_full()
        .cursor_pointer()
        .invisible()
        .text_color(palette.text_muted)
        .group_hover("record-row", |s| s.visible())
        .hover(move |s| s.bg(palette.danger_bg).text_color(palette.danger))
        .flex()
        .items_center()
        .justify_center()
        .child(Icon::new(IconName::Trash).size(px(15.0)))
}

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
    div()
        .id(id.into())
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
                .child(label.into()),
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
