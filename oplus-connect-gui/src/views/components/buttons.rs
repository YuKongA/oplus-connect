use super::*;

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
    let label = label.into();
    div()
        .id(id)
        .control(label.clone(), !disabled, palette)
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
        .child(label)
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
    let label = label.into();
    div()
        .id(id)
        .control(label.clone(), !disabled, palette)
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
        .child(label)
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
        .size(px(ICON_BUTTON_SIZE_PX))
        .rounded_full()
        .control(tip_for_aria, !disabled, palette)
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
                .control(opt.label.clone(), true, palette)
                .aria_toggled(if selected {
                    Toggled::True
                } else {
                    Toggled::False
                })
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
