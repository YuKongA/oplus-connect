use crate::RootView;
use crate::i18n::{LanguagePreference, Locale};
use crate::kms_settings::ExitDirection;
use crate::state::{AppState, SettingsTab};
use crate::theme::{Theme, ThemeMode, ThemePalette};
use crate::views::components::{
    FONT_BODY_COMPACT, FONT_BODY_LG, FONT_BODY_SM, FONT_CAPTION, FONT_MD, PAGE_HEADER_HEIGHT_PX,
    RADIUS_CARD_SM, RADIUS_CONTROL, RADIUS_DIALOG, SegmentedOption, SegmentedSize, UiButtonSize,
    UiButtonVariant, WindowDragExt, ui_button, ui_control_row, ui_grouped_card, ui_icon_button,
    ui_kv_row, ui_popover_backdrop, ui_popover_menu_row, ui_popover_surface, ui_section_label,
    ui_segmented_control, ui_switch_row, ui_window_controls,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

const MODAL_HEADER_PX: f32 = 56.0;
const MODAL_INSET_PX: f32 = 20.0;

pub struct SettingsView;

impl SettingsView {
    pub fn render(
        state: &AppState,
        controls: crate::views::SettingsControls<'_>,
        progress: f32,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) -> impl IntoElement {
        let locale = Locale::current(cx);
        let active_tab = state.settings_tab;
        let interactive = state.settings_open;
        let panel = Self::render_panel(
            state,
            controls,
            active_tab,
            progress,
            interactive,
            locale,
            palette,
            cx,
        );

        let top_strip = {
            let strip = div()
                .id("settings-modal-top-strip")
                .w_full()
                .h(px(PAGE_HEADER_HEIGHT_PX))
                .flex_shrink_0()
                .pr(px(10.0))
                .flex()
                .items_center()
                .justify_end()
                .when(interactive, |el| {
                    el.on_mouse_down(MouseButton::Right, |e, window, cx| {
                        cx.stop_propagation();
                        window.show_window_menu(e.position);
                    })
                });
            #[cfg(target_os = "macos")]
            let strip = strip.pl(px(88.0));
            strip
                .child(div().flex_1().h_full().window_drag_area())
                .child(ui_window_controls("settings-win", palette, window))
        };

        let language_menu_open =
            interactive && state.language_menu_open && active_tab == SettingsTab::General;
        let inner = crate::views::components::inner_window_radii(window, cx);

        div()
            .id("settings-modal-backdrop")
            .when(interactive, |el| el.occlude())
            .absolute()
            .inset_0()
            .rounded_tl(inner.top_left)
            .rounded_tr(inner.top_right)
            .rounded_bl(inner.bottom_left)
            .rounded_br(inner.bottom_right)
            .bg(palette.scrim_light.opacity(progress))
            .flex()
            .flex_col()
            .when(interactive, |el| {
                el.on_scroll(|_, _, cx| cx.stop_propagation())
            })
            .child(top_strip)
            .child(
                div()
                    .id("settings-modal-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(16.0))
                    .pt(px(8.0))
                    .pb(px(32.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(interactive, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.close_settings(window, cx);
                            }),
                        )
                    })
                    .child(panel),
            )
            .when(language_menu_open, |root| {
                let weak = cx.entity().downgrade();
                root.child(deferred(ui_popover_backdrop(
                    "settings-lang-backdrop",
                    move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.state.language_menu_open = false;
                            cx.notify();
                        });
                    },
                )))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_panel(
        state: &AppState,
        controls: crate::views::SettingsControls<'_>,
        active_tab: SettingsTab,
        progress: f32,
        interactive: bool,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<RootView>,
    ) -> Stateful<Div> {
        let tab_title = match active_tab {
            SettingsTab::General => locale.text("settings.tab.general"),
            SettingsTab::Sharing => locale.text("settings.tab.sharing"),
            SettingsTab::About => locale.text("settings.about.title"),
        };

        let content: AnyElement = match active_tab {
            SettingsTab::General => {
                Self::render_general_tab(state, controls, locale, palette, cx).into_any_element()
            }
            SettingsTab::Sharing => {
                Self::render_sharing_tab(state, controls, locale, palette, cx).into_any_element()
            }
            SettingsTab::About => Self::render_about_tab(state, locale, palette).into_any_element(),
        };

        let header = div()
            .id("settings-panel-header")
            .flex_shrink_0()
            .px(px(MODAL_INSET_PX))
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(Self::heading(tab_title, palette).ml(px(16.0)).flex_1())
            .child(
                ui_icon_button(
                    "settings-modal-close",
                    IconName::X,
                    palette.text_secondary,
                    locale.text("approval.close"),
                    false,
                    palette,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_settings(window, cx);
                })),
            );

        div()
            .id("settings-modal-card")
            .when(interactive, |el| el.occlude())
            .mt(px((1.0 - progress) * 12.0))
            .opacity(progress)
            .w(px(664.0))
            .max_w_full()
            .h(px(472.0))
            .max_h_full()
            .rounded(px(RADIUS_DIALOG))
            .bg(if palette.is_dark {
                palette.bg_canvas
            } else {
                palette.card_bg
            })
            .shadow(vec![BoxShadow {
                color: palette.shadow_lg.opacity(progress),
                blur_radius: px(24.0),
                spread_radius: px(0.0),
                offset: point(px(0.0), px(6.0)),
                inset: false,
            }])
            .when(interactive, |el| {
                el.on_scroll(|_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            })
            .flex()
            .overflow_hidden()
            .child(Self::render_sidebar(active_tab, locale, palette, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(
                        div()
                            .id("settings-panel-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .px(px(MODAL_INSET_PX))
                            .pb(px(20.0))
                            .child(content),
                    ),
            )
    }

    fn heading(title: &'static str, palette: ThemePalette) -> Div {
        div()
            .h(px(MODAL_HEADER_PX))
            .flex_shrink_0()
            .flex()
            .items_center()
            .text_color(palette.text_primary)
            .text_size(px(17.0))
            .font_weight(FontWeight::SEMIBOLD)
            .child(title)
    }

    fn render_sidebar(
        active: SettingsTab,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<RootView>,
    ) -> Div {
        div()
            .w(px(152.0))
            .flex_shrink_0()
            .h_full()
            .rounded_l(px(RADIUS_DIALOG))
            .bg(palette.sidebar_surface())
            .px(px(10.0))
            .flex()
            .flex_col()
            .child(Self::heading(locale.text("settings.title"), palette).pl(px(12.0)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(Self::nav_item(
                        "settings-nav-general",
                        SettingsTab::General,
                        locale.text("settings.tab.general"),
                        active == SettingsTab::General,
                        palette,
                        cx,
                    ))
                    .child(Self::nav_item(
                        "settings-nav-sharing",
                        SettingsTab::Sharing,
                        locale.text("settings.tab.sharing"),
                        active == SettingsTab::Sharing,
                        palette,
                        cx,
                    ))
                    .child(
                        div()
                            .mx(px(12.0))
                            .my(px(6.0))
                            .h(px(1.0))
                            .bg(palette.surface_hover),
                    )
                    .child(Self::nav_item(
                        "settings-nav-about",
                        SettingsTab::About,
                        locale.text("settings.about.title"),
                        active == SettingsTab::About,
                        palette,
                        cx,
                    )),
            )
    }

    fn nav_item(
        id: &'static str,
        tab: SettingsTab,
        label: &'static str,
        selected: bool,
        palette: ThemePalette,
        cx: &mut Context<RootView>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .h(px(38.0))
            .rounded(px(RADIUS_CARD_SM))
            .px(px(12.0))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_size(px(FONT_MD))
            .text_color(palette.sidebar_item_fg)
            .when(selected, |item| {
                item.bg(palette.selection_overlay)
                    .text_color(palette.text_primary)
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .when(!selected, |item| {
                item.hover(move |s| s.bg(palette.sidebar_item_hover_bg))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.state.settings_tab != tab {
                    this.state.settings_tab = tab;
                    this.state.language_menu_open = false;
                    cx.notify();
                }
            }))
            .child(label)
    }

    fn render_general_tab(
        state: &AppState,
        controls: crate::views::SettingsControls<'_>,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<RootView>,
    ) -> impl IntoElement {
        let current_mode = Theme::mode();
        let theme_options = ThemeMode::ALL
            .into_iter()
            .enumerate()
            .map(|(idx, mode)| SegmentedOption {
                id: ("settings-theme-seg", idx).into(),
                label: locale.text(mode.label_key()).into(),
                selected: current_mode == mode,
                on_click: Box::new(cx.listener(move |this, _, window, cx| {
                    this.state.language_menu_open = false;
                    this.set_theme_mode(mode, window, cx);
                })),
            })
            .collect();

        let lang_options: [(LanguagePreference, &'static str); 3] = [
            (LanguagePreference::System, "settings.language.system"),
            (LanguagePreference::English, "settings.language.english"),
            (
                LanguagePreference::SimplifiedChinese,
                "settings.language.simplified_chinese",
            ),
        ];
        let current_lang = controls.language;
        let current_lang_label = lang_options
            .iter()
            .find(|(pref, _)| *pref == current_lang)
            .map(|(_, key)| locale.text(key))
            .unwrap_or_else(|| locale.text("settings.language.system"));
        let open = state.language_menu_open;
        let lang_t = state.ui_transitions.progress("popover:settings-lang");

        let language_dropdown = div()
            .relative()
            .child(
                div()
                    .id("settings-lang-trigger")
                    .h(px(30.0))
                    .px(px(8.0))
                    .rounded(px(RADIUS_CONTROL))
                    .when(open, |el| el.bg(palette.surface_hover))
                    .cursor_pointer()
                    .hover(move |s| s.bg(palette.surface_hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.language_menu_open = !this.state.language_menu_open;
                        cx.notify();
                    }))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(FONT_BODY_SM))
                            .text_color(palette.text_secondary)
                            .child(current_lang_label),
                    )
                    .child(
                        Icon::new(if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(13.0))
                        .text_color(palette.text_secondary),
                    ),
            )
            .when(lang_t > 0.01, |el| {
                let mut menu = ui_popover_surface("settings-lang-menu", palette)
                    .absolute()
                    .top(px(30.0 + 6.0 * lang_t))
                    .right_0()
                    .w(px(148.0))
                    .opacity(lang_t);
                for (idx, (pref, key)) in lang_options.into_iter().enumerate() {
                    menu = menu.child(ui_popover_menu_row(
                        ("settings-lang-opt", idx),
                        locale.text(key),
                        current_lang == pref,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if !this.state.language_menu_open {
                                return;
                            }
                            this.state.language_menu_open = false;
                            this.set_language_preference(pref, cx);
                            cx.notify();
                        }),
                    ));
                }
                el.child(deferred(menu).with_priority(1))
            });

        div().w_full().flex().flex_col().gap(px(14.0)).child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .child(ui_section_label(locale.text("settings.options"), palette))
                .child(
                    ui_grouped_card(palette)
                        .child(ui_control_row(
                            locale.text("settings.theme.title"),
                            None,
                            false,
                            palette,
                            ui_segmented_control(SegmentedSize::Md, palette, theme_options),
                        ))
                        .child(ui_control_row(
                            locale.text("settings.language.title"),
                            Some(locale.text("settings.language.description")),
                            true,
                            palette,
                            language_dropdown,
                        )),
                ),
        )
    }

    fn render_sharing_tab(
        state: &AppState,
        controls: crate::views::SettingsControls<'_>,
        locale: Locale,
        palette: ThemePalette,
        cx: &mut Context<RootView>,
    ) -> impl IntoElement {
        let codec_options = [false, true]
            .into_iter()
            .enumerate()
            .map(|(idx, h265)| SegmentedOption {
                id: ("settings-codec-seg", idx).into(),
                label: if h265 { "H.265" } else { "H.264" }.into(),
                selected: state.cast_h265 == h265,
                on_click: Box::new(cx.listener(move |this, _, _, cx| {
                    if this.state.cast_h265 != h265 {
                        this.set_cast_h265(h265);
                        cx.notify();
                    }
                })),
            })
            .collect();

        let direction_options = [ExitDirection::Left, ExitDirection::Right]
            .into_iter()
            .enumerate()
            .map(|(idx, dir)| SegmentedOption {
                id: ("settings-dir-seg", idx).into(),
                label: locale.text(dir.label_key()).into(),
                selected: controls.kms_direction == dir,
                on_click: Box::new(cx.listener(move |this, _, _, cx| {
                    this.set_kms_direction(dir, cx);
                })),
            })
            .collect();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(ui_section_label(
                        locale.text("settings.cast.title"),
                        palette,
                    ))
                    .child(
                        ui_grouped_card(palette)
                            .child(ui_switch_row(
                                "toggle-cast-input",
                                locale.text("settings.cast.input"),
                                Some(locale.text("settings.cast.input_description")),
                                state.cast_input,
                                state
                                    .switch_springs
                                    .visual("toggle-cast-input", state.cast_input),
                                false,
                                palette,
                                cx,
                                |this, _, _, cx| {
                                    let next = !this.state.cast_input;
                                    this.set_cast_input(next, cx);
                                    this.state.set_toast(if next {
                                        "settings.feedback.input_on"
                                    } else {
                                        "settings.feedback.input_off"
                                    });
                                    cx.notify();
                                },
                            ))
                            .child(ui_switch_row(
                                "toggle-cast-audio",
                                locale.text("settings.cast.audio"),
                                Some(locale.text("settings.cast.audio_description")),
                                state.cast_audio,
                                state
                                    .switch_springs
                                    .visual("toggle-cast-audio", state.cast_audio),
                                false,
                                palette,
                                cx,
                                |this, _, _, cx| {
                                    let next = !this.state.cast_audio;
                                    this.set_cast_audio(next);
                                    this.state.set_toast(if next {
                                        "settings.feedback.audio_on"
                                    } else {
                                        "settings.feedback.audio_off"
                                    });
                                    cx.notify();
                                },
                            ))
                            .child(ui_control_row(
                                locale.text("settings.cast.codec"),
                                Some(locale.text("settings.cast.codec_description")),
                                true,
                                palette,
                                ui_segmented_control(SegmentedSize::Md, palette, codec_options),
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(ui_section_label(
                        locale.text("settings.tablet.title"),
                        palette,
                    ))
                    .child(
                        ui_grouped_card(palette)
                            .child(ui_control_row(
                                locale.text("settings.tablet.fps"),
                                Some(locale.text("settings.tablet.fps_description")),
                                false,
                                palette,
                                div()
                                    .flex_shrink_0()
                                    .w(px(88.0))
                                    .h(px(30.0))
                                    .px(px(4.0))
                                    .rounded(px(RADIUS_CONTROL))
                                    .bg(palette.input_bg)
                                    .flex()
                                    .items_center()
                                    .child(
                                        Input::new(controls.expand_cast_fps)
                                            .appearance(false)
                                            .w_full()
                                            .text_size(px(FONT_BODY_SM))
                                            .text_right(),
                                    ),
                            ))
                            .child(ui_control_row(
                                locale.text("settings.tablet.bitrate"),
                                Some(locale.text("settings.tablet.bitrate_description")),
                                false,
                                palette,
                                div()
                                    .flex_shrink_0()
                                    .w(px(88.0))
                                    .h(px(30.0))
                                    .px(px(4.0))
                                    .rounded(px(RADIUS_CONTROL))
                                    .bg(palette.input_bg)
                                    .flex()
                                    .items_center()
                                    .child(
                                        Input::new(controls.expand_cast_bitrate)
                                            .appearance(false)
                                            .w_full()
                                            .text_size(px(FONT_BODY_SM))
                                            .text_right(),
                                    ),
                            ))
                            .child(ui_switch_row(
                                "toggle-expand-cast-adaptive",
                                locale.text("settings.tablet.adaptive"),
                                Some(locale.text("settings.tablet.adaptive_description")),
                                controls.adaptive,
                                state
                                    .switch_springs
                                    .visual("toggle-expand-cast-adaptive", controls.adaptive),
                                true,
                                palette,
                                cx,
                                |this, _, _, cx| {
                                    let current = this
                                        .settings_writer
                                        .desired_tablet(this.state.expand_cast_settings)
                                        .adaptive_bitrate;
                                    this.update_expand_cast_adaptive(!current, cx);
                                },
                            ))
                            .children(controls.validation.into_iter().flatten().map(|message| {
                                div()
                                    .w_full()
                                    .pb(px(8.0))
                                    .text_size(px(FONT_CAPTION))
                                    .text_color(palette.danger)
                                    .child(locale.text(message))
                            }))
                            .children(state.expand_cast_settings_feedback.as_ref().map(
                                |message| {
                                    div()
                                        .w_full()
                                        .pb(px(8.0))
                                        .text_size(px(FONT_CAPTION))
                                        .text_color(palette.warning)
                                        .child(message.render(locale))
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(ui_section_label(
                        locale.text("settings.direction.group"),
                        palette,
                    ))
                    .child(ui_grouped_card(palette).child(ui_control_row(
                        locale.text("settings.direction.title"),
                        Some(locale.text("settings.direction.description")),
                        true,
                        palette,
                        ui_segmented_control(SegmentedSize::Md, palette, direction_options),
                    ))),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(ui_section_label(
                        locale.text("settings.file_share.title"),
                        palette,
                    ))
                    .child(
                        ui_grouped_card(palette).child(
                            div()
                                .w_full()
                                .py(px(10.0))
                                .min_h(px(48.0))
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
                                                .child(
                                                    locale.text("settings.file_share.download_dir"),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(FONT_CAPTION))
                                                .text_color(palette.text_secondary)
                                                .child(
                                                    controls
                                                        .download_dir_setting
                                                        .or(state.download_dir.as_deref())
                                                        .unwrap_or_else(|| {
                                                            locale.text(
                                                                "settings.file_share.default_path",
                                                            )
                                                        })
                                                        .to_owned(),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            ui_button(
                                                "settings-download-dir-choose",
                                                locale.text("settings.file_share.choose"),
                                                UiButtonVariant::Subtle,
                                                UiButtonSize::Sm,
                                                false,
                                                palette,
                                            )
                                            .on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.pick_download_dir(cx);
                                                }),
                                            ),
                                        )
                                        .when(controls.download_dir_setting.is_some(), |el| {
                                            el.child(
                                                ui_button(
                                                    "settings-download-dir-reset",
                                                    locale.text("settings.file_share.reset"),
                                                    UiButtonVariant::Subtle,
                                                    UiButtonSize::Sm,
                                                    false,
                                                    palette,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.reset_download_dir(cx);
                                                })),
                                            )
                                        }),
                                ),
                        ),
                    ),
            )
    }

    fn render_about_tab(
        state: &AppState,
        locale: Locale,
        palette: ThemePalette,
    ) -> impl IntoElement {
        let daemon_status = if state.daemon_running {
            locale.text("sidebar.daemon_running")
        } else if state.daemon_starting {
            locale.text("sidebar.daemon_starting")
        } else {
            locale.text("sidebar.daemon_stopped")
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                ui_grouped_card(palette)
                    .py(px(20.0))
                    .items_center()
                    .text_center()
                    .gap(px(8.0))
                    .child(img("logo.png").size(px(52.0)).rounded(px(14.0)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(locale.text("app.title")),
                            )
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(palette.subtle_btn_bg)
                                    .text_size(px(FONT_CAPTION))
                                    .text_color(palette.text_secondary)
                                    .child(crate::APP_VERSION),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(FONT_BODY_COMPACT))
                            .text_color(palette.text_secondary)
                            .child(locale.text("settings.about.description")),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(FONT_CAPTION))
                            .text_color(palette.text_muted)
                            .child(locale.text("settings.about.affiliation")),
                    ),
            )
            .child(
                ui_grouped_card(palette)
                    .child(ui_kv_row(
                        locale.text("sidebar.daemon"),
                        daemon_status,
                        false,
                        palette,
                    ))
                    .child(ui_kv_row(
                        locale.text("devices.title"),
                        state
                            .known_devices
                            .iter()
                            .filter(|d| d.is_connected)
                            .count()
                            .to_string(),
                        true,
                        palette,
                    )),
            )
    }
}
