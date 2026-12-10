use crate::RootView;
use crate::i18n::Locale;
use crate::state::AppState;
use crate::theme::Theme;
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants};
use gpui_kit::component::input::Input;
use gpui_kit::component::select::Select;
use gpui_kit::component::switch::Switch;
use gpui_kit::*;

pub struct SettingsView;

impl SettingsView {
    pub fn render(
        state: &AppState,
        controls: crate::views::SettingsControls<'_>,
        _window: &mut Window,
        cx: &mut Context<RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let crate::views::SettingsControls {
            codec,
            kms_direction,
            language,
            expand_cast_fps,
            expand_cast_bitrate,
            adaptive,
            validation,
        } = controls;
        div()
            .id("settings-view-scroll")
            .flex_1()
            .h_full()
            .overflow_y_scroll()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .text_color(Theme::text_primary())
                    .child(locale.text("settings.title")),
            )
            .child(
                GroupBox::new()
                    .id("settings-options")
                    .outline()
                    .title(locale.text("settings.options"))
                    .child(Self::control_row(
                        locale.text("settings.language.title"),
                        locale.text("settings.language.description"),
                        div().w(px(160.0)).child(
                            Select::new(language)
                                .accessibility_label(locale.text("settings.language.title"))
                                .w_full()
                                .menu_width(px(160.0))
                                .menu_max_h(rems(9.0)),
                        ),
                    ))
                    .child(Self::switch_row(
                        locale.text("settings.dark_mode"),
                        locale.text("settings.dark_mode_description"),
                        Switch::new("toggle-dark-mode")
                            .checked(Theme::is_dark())
                            .accessibility_label(locale.text("settings.dark_mode"))
                            .on_change(cx.listener(|this, next, _, cx| {
                                Theme::set_dark(*next, cx);
                                this.state.set_toast(if *next {
                                    "settings.dark_mode"
                                } else {
                                    "settings.light_mode"
                                });
                                cx.notify();
                            })),
                    )),
            )
            .child(
                GroupBox::new()
                    .id("settings-cast")
                    .outline()
                    .title(locale.text("settings.cast.title"))
                    .child(Self::switch_row(
                        locale.text("settings.cast.input"),
                        locale.text("settings.cast.input_description"),
                        Switch::new("toggle-cast-input")
                            .checked(state.cast_input)
                            .accessibility_label(locale.text("settings.cast.input_accessible"))
                            .on_change(cx.listener(|this, next, _, cx| {
                                this.set_cast_input(*next, cx);
                                this.state.set_toast(if *next {
                                    "settings.feedback.input_on"
                                } else {
                                    "settings.feedback.input_off"
                                });
                                cx.notify();
                            })),
                    ))
                    .child(Self::switch_row(
                        locale.text("settings.cast.audio"),
                        locale.text("settings.cast.audio_description"),
                        Switch::new("toggle-cast-audio")
                            .checked(state.cast_audio)
                            .accessibility_label(locale.text("settings.cast.audio_accessible"))
                            .on_change(cx.listener(|this, next, _, cx| {
                                this.set_cast_audio(*next);
                                this.state.set_toast(if *next {
                                    "settings.feedback.audio_on"
                                } else {
                                    "settings.feedback.audio_off"
                                });
                                cx.notify();
                            })),
                    ))
                    .child(Self::control_row(
                        locale.text("settings.cast.codec"),
                        locale.text("settings.cast.codec_description"),
                        // Fixed trigger width so this row lines up with the
                        // switch column; the popup matches it exactly.
                        div().w(px(160.0)).child(
                            Select::new(codec)
                                .accessibility_label(locale.text("settings.cast.codec"))
                                .w_full()
                                .menu_width(px(160.0))
                                .menu_max_h(rems(9.0)),
                        ),
                    )),
            )
            .child(
                GroupBox::new()
                    .id("settings-expand-cast")
                    .outline()
                    .title(locale.text("settings.tablet.title"))
                    .child(Self::control_row(
                        locale.text("settings.tablet.fps"),
                        locale.text("settings.tablet.fps_description"),
                        div().w(px(160.0)).child(Input::new(expand_cast_fps)),
                    ))
                    .child(Self::control_row(
                        locale.text("settings.tablet.bitrate"),
                        locale.text("settings.tablet.bitrate_description"),
                        div().w(px(160.0)).child(Input::new(expand_cast_bitrate)),
                    ))
                    .child(Self::switch_row(
                        locale.text("settings.tablet.adaptive"),
                        locale.text("settings.tablet.adaptive_description"),
                        Switch::new("toggle-expand-cast-adaptive")
                            .checked(adaptive)
                            .accessibility_label(locale.text("settings.tablet.adaptive"))
                            .on_change(cx.listener(|this, next, _, cx| {
                                this.update_expand_cast_adaptive(*next, cx);
                            })),
                    ))
                    .children(validation.into_iter().flatten().map(|message| {
                        div()
                            .w_full()
                            .text_xs()
                            .text_color(Theme::text_secondary())
                            .child(locale.text(message))
                    }))
                    .children(state.expand_cast_settings_feedback.as_ref().map(|message| {
                        div()
                            .w_full()
                            .text_xs()
                            .text_color(Theme::text_secondary())
                            .child(message.render(locale))
                    })),
            )
            .child(
                GroupBox::new()
                    .id("settings-kms")
                    .outline()
                    .title(locale.text("settings.direction.group"))
                    .child(Self::control_row(
                        locale.text("settings.direction.title"),
                        locale.text("settings.direction.description"),
                        div().w(px(160.0)).child(
                            Select::new(kms_direction)
                                .accessibility_label(locale.text("settings.direction.title"))
                                .w_full()
                                .menu_width(px(160.0))
                                .menu_max_h(rems(9.0)),
                        ),
                    )),
            )
            .child(
                GroupBox::new()
                    .id("settings-about")
                    .outline()
                    .title(locale.text("settings.about.title"))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(Theme::text_primary())
                                            .child(locale.text("app.title")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(Theme::text_muted())
                                            .child(crate::APP_VERSION),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(Theme::text_secondary())
                                    .child(locale.text("settings.about.description")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(Theme::text_muted())
                                    .child(locale.text("settings.about.affiliation")),
                            ),
                    ),
            )
    }

    fn switch_row(title: &'static str, desc: &'static str, control: Switch) -> impl IntoElement {
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Theme::text_primary())
                            .child(title),
                    )
                    .child(div().text_xs().text_color(Theme::text_muted()).child(desc)),
            )
            .child(control.color(Theme::primary()))
    }

    fn control_row(
        title: &'static str,
        desc: &'static str,
        control: impl IntoElement,
    ) -> impl IntoElement {
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Theme::text_primary())
                            .child(title),
                    )
                    .child(div().text_xs().text_color(Theme::text_muted()).child(desc)),
            )
            .child(control)
    }
}
