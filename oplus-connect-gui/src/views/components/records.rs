use super::*;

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

pub fn record_list(cx: &mut Context<crate::RootView>) -> Div {
    div().flex_1().min_h_0().w_full().on_key_down(cx.listener(
        |this, event: &KeyDownEvent, window, cx| {
            // Leave Tab traversal and Enter/Space clicks to GPUI, including
            // nested favorite/delete controls. Only handle list-specific keys.
            if this.state.history_key_down(event, window, cx) {
                this.flush_pending_notification_deletes(cx);
                cx.stop_propagation();
                cx.notify();
            }
        },
    ))
}

pub fn record_row(
    id: impl Into<ElementId>,
    focus: &FocusHandle,
    first: bool,
    palette: ThemePalette,
) -> Stateful<Div> {
    div()
        .id(id)
        .track_focus(focus)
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

/// Opacity preserves GPUI's tab registration; visibility:hidden skips paint
/// and makes a hover-only button impossible to reach with the keyboard.
fn record_action_button(
    id: impl Into<ElementId>,
    label: &'static str,
    palette: ThemePalette,
    group: &'static str,
    icon: IconName,
) -> Stateful<Div> {
    div()
        .id(id)
        .control(label, true, palette)
        .size(px(28.0))
        .flex_shrink_0()
        .rounded_full()
        .cursor_pointer()
        .opacity(0.)
        .text_color(palette.text_muted)
        .focus(|s| s.opacity(1.))
        .group_hover(group, |s| s.opacity(1.))
        .hover(move |s| s.bg(palette.danger_bg).text_color(palette.danger))
        .flex()
        .items_center()
        .justify_center()
        .child(Icon::new(icon).size(px(15.0)))
}

pub fn record_delete_button(
    id: impl Into<ElementId>,
    label: &'static str,
    palette: ThemePalette,
) -> Stateful<Div> {
    record_action_button(id, label, palette, "record-row", IconName::Trash)
}

pub fn record_block_button(
    id: impl Into<ElementId>,
    label: &'static str,
    palette: ThemePalette,
) -> Stateful<Div> {
    record_action_button(id, label, palette, "record-row", IconName::Ban)
}

pub fn record_remove_button(
    id: impl Into<ElementId>,
    label: &'static str,
    palette: ThemePalette,
) -> Stateful<Div> {
    record_action_button(id, label, palette, "blocked-app-row", IconName::X)
}

#[cfg(test)]
mod tests {
    use super::{ControlExt, ThemePalette, record_delete_button, record_row};
    use crate::state::AppState;
    use gpui_kit::{
        Context, IntoElement, KeyUpEvent, Keystroke, ListOffset, ParentElement, PlatformInput,
        Render, StatefulInteractiveElement, Styled, TestAppContext, Window, list, px,
    };

    struct History {
        state: AppState,
        copies: usize,
    }

    impl Render for History {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let palette = ThemePalette::for_dark(false);
            list(
                self.state.clipboard_list_state(window, cx),
                cx.processor(move |this, index, _, cx| {
                    let (record, focus) = this.state.clipboard_row(index);
                    let id = record.id.clone();
                    record_row(id.clone(), &focus, index == 0, palette)
                        .control("Copy", true, palette)
                        .on_click(cx.listener(|this, _, _, _| this.copies += 1))
                        .child(record_delete_button("delete", "Delete", palette).on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.delete_clipboard_record(&id);
                                cx.notify();
                            }),
                        ))
                        .into_any_element()
                }),
            )
            .w(px(240.))
            .h(px(128.))
        }
    }

    #[test]
    fn tab_reaches_delete_without_hover_and_keeps_its_target_outside_the_viewport() {
        let mut app = TestAppContext::single();
        let (view, cx) = app.add_window_view(|window, cx| {
            let mut state = AppState::new();
            for index in 0..12 {
                state.add_clipboard_record(&index.to_string(), true, None, None);
            }
            state.clipboard_list_state(window, cx);
            // Start below the test pointer at the window origin.
            state.clipboard_row(1).1.focus(window, cx);
            History { state, copies: 0 }
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
            let rows = view.update(cx, |this, cx| this.state.clipboard_list_state(window, cx));
            rows.scroll_to(ListOffset {
                item_ix: 8,
                offset_in_item: px(0.),
            });
            window.draw(cx).clear(cx);
            assert!(rows.logical_scroll_top().item_ix > 1);
            let keystroke = Keystroke::parse("enter").unwrap();
            window.dispatch_keystroke(keystroke.clone(), cx);
            window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
        });
        cx.update(|_, cx| {
            let history = view.read(cx);
            assert_eq!(history.copies, 0);
            assert_eq!(history.state.clipboard_history.len(), 11);
            assert_eq!(history.state.clipboard_history[0].content, "11");
            assert_eq!(history.state.clipboard_history[1].content, "9");
        });
    }
}
