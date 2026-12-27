use crate::i18n::{Locale, Message};
use crate::state::{TransitionSpeed, UiTransitions};
use crate::{theme::Theme, views::components::render_feedback_toast};
use gpui_kit::*;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Toast {
    message: Option<Message>,
    completions: std::collections::VecDeque<Message>,
    expiry: Option<Task<()>>,
    transition: UiTransitions,
}

impl Toast {
    // A single poll may recover several lost completion events. Don't replace
    // earlier results before GPUI has even drawn the first one.
    pub(super) fn show_completion(&mut self, message: Message, cx: &mut Context<Self>) {
        if self.expiry.is_some() {
            self.completions.push_back(message);
        } else {
            self.show(message, cx);
        }
    }

    pub(super) fn show(&mut self, message: Message, cx: &mut Context<Self>) {
        self.message = Some(message);
        self.transition
            .set_target("toast", true, TransitionSpeed::Popover, Instant::now());
        // Replacing the task cancels the previous deadline, even with no window mounted.
        let timer = cx.background_executor().timer(Duration::from_millis(2800));
        self.expiry = Some(cx.spawn(async move |this, app| {
            timer.await;
            let _ = this.update(app, |toast, cx| {
                toast.expiry = None;
                if let Some(next) = toast.completions.pop_front() {
                    toast.show(next, cx);
                    return;
                }
                toast.transition.set_target(
                    "toast",
                    false,
                    TransitionSpeed::Popover,
                    Instant::now(),
                );
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for Toast {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.transition.animate(Instant::now(), window, cx);
        let opacity = self.transition.progress("toast");
        if opacity == 0.0 && self.expiry.is_none() {
            self.message = None;
        }
        div()
            .absolute()
            .inset_0()
            .children(self.message.as_ref().filter(|_| opacity > 0.01).map(|msg| {
                let text = msg.render(Locale::current(cx));
                render_feedback_toast(text.clone(), opacity, Theme::palette(window, cx))
                    .role(Role::Status)
                    .aria_label(text)
            }))
    }
}
