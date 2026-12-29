use super::*;
use crate::file_clipboard::StagedImages;
use crate::views::components::{
    ControlExt, DIALOG_INSET_PX, DIALOG_WIDTH_PX, RADIUS_CONTROL, RADIUS_DIALOG, UiButtonSize,
    UiButtonVariant, dialog_bg, dialog_title, ui_button, ui_icon_button,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Dialog, DialogPopup};
use gpui_kit::component::{WindowExt, window_paddings};
use gpui_kit::prelude::FluentBuilder;

type SendAction = Box<dyn FnOnce(&mut RootView, String, &mut Context<RootView>)>;
const PREVIEWS_PER_PAGE: usize = 4;

enum RecipientAction {
    Files(SendAction),
    Reading {
        _task: Task<()>,
    },
    Review {
        images: Entity<ClipboardReview>,
        page: usize,
    },
}

struct ClipboardReview {
    previews: Vec<std::sync::Arc<RenderImage>>,
    files: Option<(Vec<std::path::PathBuf>, tempfile::TempDir)>,
}

impl ClipboardReview {
    fn new(staged: StagedImages, cx: &mut Context<Self>) -> Self {
        // Release after the window update, including on Escape, approval or tray
        // close. The accepted transfer takes ownership of the directory instead.
        cx.on_release(|review, app| {
            for image in review.previews.drain(..) {
                app.drop_image(image, None);
            }
            if let Some(files) = review.files.take() {
                app.background_executor()
                    .spawn(async move { drop(files) })
                    .detach();
            }
        })
        .detach();
        Self {
            previews: staged.previews,
            files: Some((staged.paths, staged.directory)),
        }
    }
}

/// Freeze row identities while the picker is open: discovery and reconnects
/// must not move a different device under the pointer or keyboard focus.
pub(super) struct RecipientPicker {
    pub(super) window: AnyWindowHandle,
    pub(super) focus: FocusHandle,
    restore: Option<WeakFocusHandle>,
    targets: Vec<(String, SharedString)>,
    action: RecipientAction,
}

impl RootView {
    pub(crate) fn workspace_interactive(&self) -> bool {
        !self.state.settings_open
            && self.state.connection_request.is_none()
            && self.recipient.is_none()
    }

    pub(super) fn choose_recipient(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        send: impl FnOnce(&mut Self, String, &mut Context<Self>) + 'static,
    ) {
        let Some(first) = self.first_recipient(window, cx) else {
            return;
        };
        if self
            .state
            .known_devices
            .iter()
            .filter(|d| d.is_connected)
            .nth(1)
            .is_none()
        {
            send(self, first.device_id.clone(), cx);
            return;
        }
        let focus = cx.focus_handle();
        self.show_picker(window, cx, focus, RecipientAction::Files(Box::new(send)));
    }

    fn first_recipient(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<&DeviceInfo> {
        if !self.workspace_interactive() || window.has_active_dialog(cx) {
            return None;
        }
        let first = self.state.ready_recipients().next();
        if first.is_none() {
            self.toast(cx, "file_share.not_ready");
        }
        first
    }

    /// Wayland may deliver its first selection after the initial click. The
    /// click authorizes a read, never a send, even with only one recipient.
    pub(super) fn review_clipboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        prepare: impl FnOnce(&mut Context<Self>) -> Task<Result<StagedImages, Message>>,
    ) {
        if self.first_recipient(window, cx).is_none() {
            return;
        }
        let focus = cx.focus_handle();
        let request = focus.clone();
        let handle = window.window_handle();
        let prepared = prepare(cx);
        let task = cx.spawn(async move |this, app| {
            let result = prepared.await;
            let _ = handle.update(app, |_, window, cx| {
                let _ = this.update(cx, |view, cx| {
                    let Some(picker) = view.recipient.as_mut().filter(|p| p.focus == request)
                    else {
                        return;
                    };
                    match result {
                        Ok(staged) => {
                            picker.action = RecipientAction::Review {
                                images: cx.new(|cx| ClipboardReview::new(staged, cx)),
                                page: 0,
                            };
                            cx.notify();
                        }
                        Err(message) => {
                            view.finish_recipient(None, window, cx);
                            view.toast(cx, message);
                        }
                    }
                });
            });
        });
        self.show_picker(window, cx, focus, RecipientAction::Reading { _task: task });
    }

    #[cfg(test)]
    pub(super) fn review_clipboard_images(
        &mut self,
        images: Vec<Vec<u8>>,
        stage_root: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use oplus_connect_daemon::file_share::send::MAX_CLIPBOARD_BYTES;
        self.review_clipboard(window, cx, |_| {
            let staged = file_clipboard::stage_images_in(stage_root, images, MAX_CLIPBOARD_BYTES)
                .unwrap()
                .unwrap();
            Task::ready(Ok(staged))
        });
    }

    fn show_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        focus: FocusHandle,
        action: RecipientAction,
    ) {
        let targets = self
            .state
            .ready_recipients()
            .map(|d| {
                let address = d.ip_address.as_deref().unwrap_or(&d.device_id);
                let label = if d.device_name.is_empty() {
                    address.into()
                } else {
                    format!("{} · {address}", d.device_name).into()
                };
                (d.device_id.clone(), label)
            })
            .collect();
        let restore = window.focused(cx).map(|f| f.downgrade());
        focus.focus(window, cx);
        self.recipient = Some(RecipientPicker {
            window: window.window_handle(),
            focus,
            restore,
            targets,
            action,
        });
        cx.notify();
    }

    /// Approval has priority. Cancel the pending action (including any clipboard
    /// read) before the dialog records its keyboard return target.
    pub(super) fn prepare_approval(&mut self, cx: &mut Context<Self>) {
        if let Some(picker) = self.recipient.take() {
            let focus = picker
                .restore
                .and_then(|f| f.upgrade())
                .unwrap_or_else(|| self.focus_handle.clone());
            let _ = picker
                .window
                .update(cx, |_, window, cx| focus.focus(window, cx));
        }
        if let Some(settings) = &self.settings_window {
            settings.dismiss_language_menu(cx);
        }
    }

    pub(super) fn finish_recipient(
        &mut self,
        selection: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if selection.is_some() && !self.recipient.as_ref().is_some_and(|p| p.ready(cx)) {
            return;
        }
        let Some(picker) = self.recipient.take() else {
            return;
        };
        if let Some(focus) = picker.restore.and_then(|f| f.upgrade()) {
            focus.focus(window, cx);
        } else {
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
        let Some(index) = selection else { return };
        let (id, _) = picker
            .targets
            .into_iter()
            .nth(index)
            .expect("only rendered rows can be selected");
        if self.state.connection_request.is_some() || !self.state.can_send_to(&id) {
            self.toast(cx, "file_share.not_ready");
            return;
        }
        match picker.action {
            RecipientAction::Files(send) => send(self, id, cx),
            RecipientAction::Review { images, .. } => {
                let (paths, directory) =
                    images.update(cx, |review, _| review.files.take().unwrap());
                self.submit_transfer(id, paths, Some(directory), cx);
            }
            RecipientAction::Reading { .. } => {}
        }
    }
}

impl RecipientPicker {
    // A batch may include more than the first four previews. Do not expose
    // recipient actions until the last page, and don't let Back skip ahead.
    pub(super) fn ready(&self, cx: &App) -> bool {
        match &self.action {
            RecipientAction::Files(_) => true,
            RecipientAction::Reading { .. } => false,
            RecipientAction::Review { images, page } => {
                (*page + 1) * PREVIEWS_PER_PAGE >= images.read(cx).previews.len()
            }
        }
    }

    pub(super) fn render(
        &self,
        palette: theme::ThemePalette,
        window: &Window,
        cx: &mut Context<RootView>,
    ) -> AnyElement {
        let locale = Locale::current(cx);
        let (title, preview) = match &self.action {
            RecipientAction::Files(_) => ("file_share.choose_recipient", None),
            RecipientAction::Reading { .. } => ("file_share.reading_clipboard", None),
            RecipientAction::Review { images, page } => {
                let preview = self.render_preview(images, *page, palette, cx);
                ("file_share.confirm_clipboard", Some(preview))
            }
        };
        let title = locale.text(title);
        let choose = |index| {
            let focus = self.focus.clone();
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                if this.recipient.as_ref().is_some_and(|p| p.focus == focus) {
                    this.finish_recipient(index, window, cx);
                }
            })
        };
        let targets = if self.ready(cx) {
            &self.targets[..]
        } else {
            &[]
        };
        let rows = targets.iter().enumerate().map(|(index, (_, label))| {
            div()
                .id(("recipient", index))
                .control(label.clone(), true, palette)
                .w_full()
                .flex_shrink_0()
                .px(px(12.))
                .py(px(10.))
                .rounded(px(RADIUS_CONTROL))
                .bg(palette.subtle_btn_bg)
                .hover(move |s| s.bg(palette.subtle_btn_hover))
                .text_color(palette.text_primary)
                .text_size(px(14.))
                .cursor_pointer()
                .on_click(choose(Some(index)))
                .child(div().truncate().child(label.clone()))
        });
        let popup = DialogPopup::new()
            .w(px(DIALOG_WIDTH_PX))
            .max_w_full()
            .rounded(px(RADIUS_DIALOG))
            .bg(dialog_bg(palette))
            .child(
                div()
                    .p(px(DIALOG_INSET_PX))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(dialog_title(title, palette))
                    .children(preview)
                    .when(!targets.is_empty(), |body| {
                        body.child(
                            div()
                                .id("recipient-list")
                                .max_h(px(
                                    if matches!(self.action, RecipientAction::Review { .. }) {
                                        120.
                                    } else {
                                        300.
                                    },
                                ))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .children(rows),
                        )
                    })
                    .child(
                        div().flex().justify_end().child(
                            ui_button(
                                "recipient-cancel",
                                locale.text("view.cancel"),
                                UiButtonVariant::Subtle,
                                UiButtonSize::Md,
                                false,
                                palette,
                            )
                            .on_click(choose(None)),
                        ),
                    ),
            );
        let pads = window_paddings(window);
        let size = window.viewport_size();
        let dialog = Dialog::new(cx)
            .top(pads.top)
            .left(pads.left)
            .w(size.width - pads.left - pads.right)
            .h(size.height - pads.top - pads.bottom)
            .accessibility_label(title)
            .focus_handle(self.focus.clone())
            // Enter belongs to a focused row, never the first unselected device.
            .close_on_escape(false)
            .close_on_backdrop_press(false)
            .backdrop(div().size_full().occlude())
            .popup(popup);
        let inner = crate::views::components::inner_window_radii(window, cx);
        div()
            .id(&self.focus)
            .absolute()
            .inset_0()
            .rounded_tl(inner.top_left)
            .rounded_tr(inner.top_right)
            .rounded_bl(inner.bottom_left)
            .rounded_br(inner.bottom_right)
            .occlude()
            .bg(palette.scrim_light)
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(dialog)
            .into_any_element()
    }

    fn render_preview(
        &self,
        images: &Entity<ClipboardReview>,
        page: usize,
        palette: theme::ThemePalette,
        cx: &mut Context<RootView>,
    ) -> Div {
        let locale = Locale::current(cx);
        let previews = &images.read(cx).previews;
        let count = previews.len();
        let first = page * PREVIEWS_PER_PAGE;
        let end = (first + PREVIEWS_PER_PAGE).min(count);
        let height = px(if count == 1 { 180. } else { 86. });
        let rows = previews[first..end].chunks(2).map(|row| {
            div()
                .flex()
                .h(height)
                .flex_shrink_0()
                .gap(px(8.))
                .children(row.iter().map(|image| {
                    // Img otherwise uses its aspect ratio to derive a taller layout
                    // from the width of a one-item row, covering the recipient list.
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(height)
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .bg(palette.subtle_btn_bg)
                        .rounded(px(RADIUS_CONTROL))
                        .child(
                            img(ImageSource::Render(image.clone()))
                                .w_full()
                                .h(height)
                                .max_h(height)
                                .object_fit(ObjectFit::Contain),
                        )
                }))
        });
        let grid = div().flex().flex_col().gap(px(8.)).children(rows);
        if count <= PREVIEWS_PER_PAGE {
            return grid;
        }
        let turn = |to: Option<usize>| {
            let focus = self.focus.clone();
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                if let Some(to) = to
                    && let Some(picker) = &mut this.recipient
                    && picker.focus == focus
                    && let RecipientAction::Review { page: current, .. } = &mut picker.action
                    && *current == page
                {
                    *current = to;
                    if to == 0 || (to + 1) * PREVIEWS_PER_PAGE >= count {
                        focus.focus(window, cx);
                    }
                    cx.notify();
                }
            })
        };
        let range = if first + 1 == end {
            format!("{end} / {count}")
        } else {
            format!("{}–{end} / {count}", first + 1)
        };
        grid.child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .text_size(px(13.))
                .text_color(palette.text_secondary)
                .child(
                    ui_icon_button(
                        "clipboard-previous",
                        IconName::ChevronLeft,
                        palette.text_secondary,
                        locale.text("file_share.previous_images"),
                        page == 0,
                        palette,
                    )
                    .on_click(turn(page.checked_sub(1))),
                )
                .child(range)
                .child(
                    ui_icon_button(
                        "clipboard-next",
                        IconName::ChevronRight,
                        palette.text_secondary,
                        locale.text("file_share.next_images"),
                        end == count,
                        palette,
                    )
                    .on_click(turn((end < count).then_some(page + 1))),
                ),
        )
    }
}
