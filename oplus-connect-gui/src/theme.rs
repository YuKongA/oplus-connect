use crate::i18n::Locale;
use gpui_kit::component::{Theme as KitTheme, ThemeMode as KitThemeMode};
use gpui_kit::{App, Hsla, Styled, Window, WindowAppearance, rgb, rgba, transparent_black};
#[cfg(target_os = "linux")]
use gpui_kit::{FontFallbacks, Global, SharedString};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// User-selectable appearance mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "light")]
    Light,
    #[serde(rename = "dark")]
    Dark,
}

impl ThemeMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label_key(self) -> &'static str {
        match self {
            Self::System => "settings.theme.system",
            Self::Light => "settings.theme.light",
            Self::Dark => "settings.theme.dark",
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }

    fn from_u8(val: u8) -> Self {
        match val {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }
}

static CURRENT_THEME_MODE: AtomicU8 = AtomicU8::new(0);
static LAST_RESOLVED_DARK: AtomicBool = AtomicBool::new(false);

/// Semantic color palette inspired by modern native desktop hierarchy
/// (clean white sidebar & floating cards over subtle neutral canvas, paired
/// with vibrant blue primary accents and soft neutral selection states).
#[derive(Clone, Copy, Debug)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub bg_sidebar: Hsla,
    pub bg_canvas: Hsla,
    pub list_canvas: Hsla,
    pub list_control: Hsla,
    pub card_bg: Hsla,
    pub elevated_bg: Hsla,
    pub input_bg: Hsla,
    pub surface_hover: Hsla,
    pub surface_subtle: Hsla,
    pub selection_overlay: Hsla,
    pub drop_tint: Hsla,
    pub drop_label: Hsla,
    pub border: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub device_connection: Hsla,
    pub accent: Hsla,
    pub accent_solid: Hsla,
    pub accent_hover: Hsla,
    pub accent_bg: Hsla,
    pub subtle_btn_bg: Hsla,
    pub subtle_btn_hover: Hsla,
    pub win_ctrl_bg: Hsla,
    pub win_ctrl_hover: Hsla,
    pub switch_off_bg: Hsla,
    pub connected: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub danger_bg: Hsla,
    pub sidebar_item_hover_bg: Hsla,
    pub sidebar_item_fg: Hsla,
    pub sidebar_item_icon_fg: Hsla,
    pub progress_track_bg: Hsla,
    pub segmented_active_bg: Hsla,
    pub scrim_light: Hsla,
    pub toast_bg: Hsla,
    pub favorite_star: Hsla,
    pub shadow_sm: Hsla,
    pub shadow_md: Hsla,
    pub shadow_lg: Hsla,
}

impl ThemePalette {
    pub fn resolve(mode: ThemeMode, appearance: WindowAppearance) -> Self {
        let is_dark = match mode {
            ThemeMode::System => matches!(
                appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
        };
        Self::for_dark(is_dark)
    }

    pub fn for_dark(is_dark: bool) -> Self {
        if is_dark {
            Self {
                is_dark: true,
                bg_sidebar: rgb(0x232327).into(),
                bg_canvas: rgb(0x1B1B1E).into(),
                list_canvas: rgb(0x1B1B1E).into(),
                list_control: rgb(0x313136).into(),
                card_bg: rgb(0x28282B).into(),
                elevated_bg: rgb(0x2C2C30).into(),
                input_bg: rgb(0x28282C).into(),
                surface_hover: rgba(0xFFFFFF0D).into(),
                surface_subtle: rgba(0xFFFFFF0A).into(),
                selection_overlay: rgba(0xFFFFFF1A).into(),
                drop_tint: rgb(0xFF6900).into(),
                drop_label: rgb(0xFFC693).into(),
                border: rgba(0xFFFFFF0D).into(),
                text_primary: rgb(0xF6F6F7).into(),
                text_secondary: rgb(0xA0A0A8).into(),
                text_muted: rgb(0x76767E).into(),
                device_connection: rgb(0xABABB3).into(),
                accent: rgb(0x4C8DFF).into(),
                accent_solid: rgb(0x3478F6).into(),
                accent_hover: rgb(0x2868E6).into(),
                accent_bg: rgba(0x3478F628).into(),
                subtle_btn_bg: rgba(0xFFFFFF12).into(),
                subtle_btn_hover: rgba(0xFFFFFF1E).into(),
                win_ctrl_bg: transparent_black(),
                win_ctrl_hover: rgba(0xFFFFFF18).into(),
                switch_off_bg: rgb(0x48484E).into(),
                connected: rgb(0x33D17A).into(),
                warning: rgb(0xFFB340).into(),
                danger: rgb(0xF05252).into(),
                danger_bg: rgba(0xE01B2428).into(),
                sidebar_item_hover_bg: rgba(0xFFFFFF0C).into(),
                sidebar_item_fg: rgb(0xB0B0B4).into(),
                sidebar_item_icon_fg: rgb(0xB0B0B4).into(),
                progress_track_bg: rgba(0xFFFFFF18).into(),
                segmented_active_bg: rgba(0xFFFFFF1E).into(),
                scrim_light: rgba(0x00000048).into(),
                toast_bg: rgba(0x26262AE8).into(),
                favorite_star: rgb(0xF59E0B).into(),
                shadow_sm: rgba(0x0000001A).into(),
                shadow_md: rgba(0x0000002A).into(),
                shadow_lg: rgba(0x00000038).into(),
            }
        } else {
            Self {
                is_dark: false,
                bg_sidebar: rgb(0xFFFFFF).into(),
                bg_canvas: rgb(0xFAFAFA).into(),
                list_canvas: rgb(0xF4F5F7).into(),
                list_control: rgb(0xE9EAEE).into(),
                card_bg: rgb(0xF4F4F5).into(),
                elevated_bg: rgb(0xFFFFFF).into(),
                input_bg: rgb(0xEFEFF1).into(),
                surface_hover: rgba(0x00000009).into(),
                surface_subtle: rgba(0x00000006).into(),
                selection_overlay: rgba(0x18181C14).into(),
                drop_tint: rgb(0xFF6900).into(),
                drop_label: rgb(0xA43A00).into(),
                border: rgb(0xE5E5E8).into(),
                text_primary: rgb(0x202022).into(),
                text_secondary: rgb(0x5E5E64).into(),
                text_muted: rgb(0x8A8A92).into(),
                device_connection: rgb(0x77787B).into(),
                accent: rgb(0x3478F6).into(),
                accent_solid: rgb(0x3478F6).into(),
                accent_hover: rgb(0x2868E6).into(),
                accent_bg: rgb(0xEBF2FF).into(),
                subtle_btn_bg: rgba(0x00000008).into(),
                subtle_btn_hover: rgba(0x00000012).into(),
                win_ctrl_bg: transparent_black(),
                win_ctrl_hover: rgba(0x00000010).into(),
                switch_off_bg: rgb(0xDCDCE0).into(),
                connected: rgb(0x1C7D4D).into(),
                warning: rgb(0xD97706).into(),
                danger: rgb(0xC82838).into(),
                danger_bg: rgb(0xF6E4E7).into(),
                sidebar_item_hover_bg: rgb(0xF4F4F5).into(),
                sidebar_item_fg: rgb(0x303136).into(),
                sidebar_item_icon_fg: rgb(0x58585A).into(),
                progress_track_bg: rgba(0x00000012).into(),
                segmented_active_bg: rgb(0xFFFFFF).into(),
                scrim_light: rgba(0x00000038).into(),
                toast_bg: rgba(0x1D1D20E6).into(),
                favorite_star: rgb(0xF59E0B).into(),
                shadow_sm: rgba(0x00000014).into(),
                shadow_md: rgba(0x00000024).into(),
                shadow_lg: rgba(0x00000030).into(),
            }
        }
    }

    pub fn sidebar_surface(self) -> Hsla {
        if self.is_dark {
            self.bg_sidebar
        } else {
            self.elevated_bg
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct UiFont {
    family: Option<SharedString>,
    fallbacks: Option<FontFallbacks>,
}

#[cfg(target_os = "linux")]
impl Global for UiFont {}

#[cfg(target_os = "linux")]
mod linux_fontconfig {
    use super::FontFallbacks;
    use crate::i18n::Locale;
    use gpui_kit::{App, SharedString, TextSystem, font};
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::sync::Arc;

    const MAX_UI_FONTS: usize = 8;

    /// Last-resort CJK-capable families used only if fontconfig yields no
    /// loadable font (for example in a stripped container without fonts.conf).
    const FALLBACK_PREFERRED: [&str; 8] = [
        "MiSans VF",
        "MiSans",
        "OPPO Sans",
        "HarmonyOS Sans SC",
        "Noto Sans CJK SC",
        "Source Han Sans CN",
        "Source Han Sans SC",
        "Microsoft YaHei UI",
    ];

    type EntryCallback = unsafe extern "C" fn(
        rank: usize,
        family: *const c_char,
        has_han: c_int,
        user_data: *mut c_void,
    );

    unsafe extern "C" {
        fn oplus_fc_query_sans_serif(
            lang: *const c_char,
            callback: EntryCallback,
            user_data: *mut c_void,
        ) -> c_int;

        #[cfg(test)]
        fn oplus_fc_query_sans_serif_with_config_file(
            config_path: *const c_char,
            lang: *const c_char,
            callback: EntryCallback,
            user_data: *mut c_void,
        ) -> c_int;
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct FontconfigCandidate {
        pub(super) families: Vec<String>,
        pub(super) has_han: bool,
    }

    struct Collector {
        entries: Vec<(usize, FontconfigCandidate)>,
    }

    unsafe extern "C" fn collect_entry(
        rank: usize,
        family: *const c_char,
        has_han: c_int,
        user_data: *mut c_void,
    ) {
        if family.is_null() || user_data.is_null() {
            return;
        }
        let Ok(name) = unsafe { CStr::from_ptr(family) }.to_str() else {
            return;
        };
        if name.is_empty() {
            return;
        }
        let collector = unsafe { &mut *(user_data as *mut Collector) };
        if let Some((_, candidate)) = collector.entries.last_mut().filter(|(r, _)| *r == rank) {
            if !candidate.families.iter().any(|existing| existing == name) {
                candidate.families.push(name.to_owned());
            }
            candidate.has_han |= has_han != 0;
        } else {
            collector.entries.push((
                rank,
                FontconfigCandidate {
                    families: vec![name.to_owned()],
                    has_han: has_han != 0,
                },
            ));
        }
    }

    pub(super) fn fontconfig_lang_for_locale(locale: Locale) -> Option<&'static str> {
        match locale {
            // Pass zh-cn explicitly when the UI is in Simplified Chinese so
            // fontconfig language rules (e.g. Noto Sans CJK SC / Source Han
            // Sans CN) apply even when the host shell uses LANG=en_US.UTF-8.
            Locale::SimplifiedChinese => Some("zh-cn"),
            // Let FcDefaultSubstitute pick up the user's system locale so CJK
            // notifications/filenames still follow their system fontconfig.
            Locale::English => None,
        }
    }

    fn query_system_sans_serif(lang: Option<&str>) -> Vec<FontconfigCandidate> {
        let lang_c = lang.and_then(|l| CString::new(l).ok());
        let lang_ptr = lang_c.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        let mut collector = Collector {
            entries: Vec::new(),
        };
        let status = unsafe {
            oplus_fc_query_sans_serif(
                lang_ptr,
                collect_entry,
                (&mut collector as *mut Collector).cast::<c_void>(),
            )
        };
        if status != 0 {
            return Vec::new();
        }
        collector.entries.into_iter().map(|(_, c)| c).collect()
    }

    #[cfg(test)]
    pub(super) fn query_sans_serif_with_config_file(
        config_path: &std::path::Path,
        lang: Option<&str>,
    ) -> Vec<FontconfigCandidate> {
        use std::os::unix::ffi::OsStrExt as _;
        let Ok(path_c) = CString::new(config_path.as_os_str().as_bytes()) else {
            return Vec::new();
        };
        let lang_c = lang.and_then(|l| CString::new(l).ok());
        let lang_ptr = lang_c.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        let mut collector = Collector {
            entries: Vec::new(),
        };
        let status = unsafe {
            oplus_fc_query_sans_serif_with_config_file(
                path_c.as_ptr(),
                lang_ptr,
                collect_entry,
                (&mut collector as *mut Collector).cast::<c_void>(),
            )
        };
        if status != 0 {
            return Vec::new();
        }
        collector.entries.into_iter().map(|(_, c)| c).collect()
    }

    fn is_directly_loadable(text_system: &Arc<TextSystem>, family: &str) -> bool {
        let font_id = text_system.resolve_font(&font(family));
        text_system
            .get_font_for_id(font_id)
            .is_some_and(|resolved| resolved.family.as_ref() == family)
    }

    pub(super) fn select_font_stack(
        candidates: &[FontconfigCandidate],
        available_sorted: &[String],
        mut is_loadable: impl FnMut(&str) -> bool,
    ) -> Option<(SharedString, Option<FontFallbacks>)> {
        let mut selected: Vec<String> = Vec::new();
        let mut has_han_selected = false;

        for candidate in candidates {
            if selected.len() >= MAX_UI_FONTS && has_han_selected {
                break;
            }
            if selected.len() >= MAX_UI_FONTS && !candidate.has_han {
                continue;
            }

            let Some(name) = candidate
                .families
                .iter()
                .find(|alias| available_sorted.binary_search(alias).is_ok())
            else {
                continue;
            };

            if selected.iter().any(|existing| existing == name) {
                has_han_selected |= candidate.has_han;
                continue;
            }

            if !is_loadable(name) {
                continue;
            }

            selected.push(name.clone());
            has_han_selected |= candidate.has_han;
        }

        if selected.is_empty() {
            let fallback = FALLBACK_PREFERRED.iter().find(|family| {
                available_sorted
                    .binary_search_by(|name| name.as_str().cmp(**family))
                    .is_ok()
                    && is_loadable(family)
            })?;
            return Some(((*fallback).into(), None));
        }

        let primary = selected.remove(0).into();
        let fallbacks = (!selected.is_empty()).then(|| FontFallbacks::from_fonts(selected));
        Some((primary, fallbacks))
    }

    pub(super) fn resolve_ui_font(
        locale: Locale,
        cx: &App,
    ) -> Option<(SharedString, Option<FontFallbacks>)> {
        let lang = fontconfig_lang_for_locale(locale);
        let candidates = query_system_sans_serif(lang);
        let text_system = cx.text_system();
        let mut available = text_system.all_font_names();
        available.sort_unstable();
        available.dedup();
        select_font_stack(&candidates, &available, |family| {
            is_directly_loadable(text_system, family)
        })
    }
}

pub struct Theme;

impl Theme {
    pub fn init(cx: &mut App) {
        let locale = cx
            .try_global::<crate::i18n::Language>()
            .map(|_| Locale::current(cx))
            .unwrap_or_default();
        Self::install_ui_font(locale, cx, false);
        let saved = crate::persisted::load_theme_mode();
        CURRENT_THEME_MODE.store(saved.to_u8(), Ordering::Release);
        let initial_dark = matches!(saved, ThemeMode::Dark);
        LAST_RESOLVED_DARK.store(initial_dark, Ordering::Release);
        KitTheme::change(
            if initial_dark {
                KitThemeMode::Dark
            } else {
                KitThemeMode::Light
            },
            None,
            cx,
        );
        Self::apply_window_chrome(initial_dark, cx);
    }

    /// Re-resolves the UI font stack when the active locale changes.
    pub fn sync_ui_font(locale: Locale, cx: &mut App) {
        Self::install_ui_font(locale, cx, true);
    }

    /// Applies the resolved UI font family and fallback chain to a root
    /// container or floating overlay (such as the cast window or a tooltip).
    #[cfg(target_os = "linux")]
    pub fn apply_ui_font<E: Styled>(mut element: E, cx: &App) -> E {
        if let Some(ui_font) = cx.try_global::<UiFont>() {
            if let Some(family) = &ui_font.family {
                element = element.font_family(family.clone());
            }
            if let Some(fallbacks) = &ui_font.fallbacks {
                element.text_style().font_fallbacks = Some(fallbacks.clone());
            }
        }
        element
    }

    #[cfg(not(target_os = "linux"))]
    pub fn apply_ui_font<E: Styled>(element: E, _cx: &App) -> E {
        element
    }

    fn apply_window_chrome(is_dark: bool, cx: &mut App) {
        let palette = ThemePalette::for_dark(is_dark);
        let theme = KitTheme::global_mut(cx);
        theme.window_radius = gpui_kit::px(12.0);
        theme.colors.window_border = palette.border;
    }

    /// Resolves the UI font stack from Linux fontconfig (primary + ordered
    /// fallbacks) so user `<alias>`/`<prefer>`/`lang` rules govern both Latin
    /// and CJK rendering instead of falling back to arbitrary `fontdb` order.
    #[cfg(target_os = "linux")]
    fn install_ui_font(locale: Locale, cx: &mut App, notify_kit_theme: bool) {
        let next = match linux_fontconfig::resolve_ui_font(locale, cx) {
            Some((family, fallbacks)) => {
                tracing::debug!(
                    ?locale,
                    primary = %family,
                    fallbacks = ?fallbacks.as_ref().map(|f| f.fallback_list()),
                    "Resolved Linux UI font stack"
                );
                UiFont {
                    family: Some(family),
                    fallbacks,
                }
            }
            None => UiFont::default(),
        };

        let previous = cx.try_global::<UiFont>().cloned();
        if previous.as_ref() == Some(&next) {
            return;
        }

        if let Some(family) = next.family.clone() {
            if notify_kit_theme {
                KitTheme::update(cx, |theme| {
                    theme.font_family = family;
                });
            } else {
                KitTheme::global_mut(cx).font_family = family;
            }
        }
        cx.set_global(next);
    }

    #[cfg(not(target_os = "linux"))]
    fn install_ui_font(_locale: Locale, _cx: &mut App, _notify_kit_theme: bool) {}

    pub fn mode() -> ThemeMode {
        ThemeMode::from_u8(CURRENT_THEME_MODE.load(Ordering::Acquire))
    }

    pub fn set_mode(mode: ThemeMode, window: &Window, cx: &mut App) {
        CURRENT_THEME_MODE.store(mode.to_u8(), Ordering::Release);
        let palette = ThemePalette::resolve(mode, window.appearance());
        Self::sync_kit_theme(palette.is_dark, cx);
        cx.refresh_windows();
    }

    pub fn palette(window: &Window) -> ThemePalette {
        ThemePalette::resolve(Self::mode(), window.appearance())
    }

    /// Synchronizes gpui-kit's internal theme mode whenever the effective light/dark
    /// state changes (including OS appearance changes in System mode).
    pub fn sync_for_window(window: &Window, cx: &mut App) -> ThemePalette {
        let palette = Self::palette(window);
        Self::sync_kit_theme(palette.is_dark, cx);
        palette
    }

    fn sync_kit_theme(is_dark: bool, cx: &mut App) {
        let previous = LAST_RESOLVED_DARK.swap(is_dark, Ordering::AcqRel);
        if previous != is_dark {
            KitTheme::change(
                if is_dark {
                    KitThemeMode::Dark
                } else {
                    KitThemeMode::Light
                },
                None,
                cx,
            );
            Self::apply_window_chrome(is_dark, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_resolves_system_light_and_dark_modes() {
        let light = ThemePalette::resolve(ThemeMode::System, WindowAppearance::Light);
        assert!(!light.is_dark);
        let dark = ThemePalette::resolve(ThemeMode::System, WindowAppearance::Dark);
        assert!(dark.is_dark);
        let forced_dark = ThemePalette::resolve(ThemeMode::Dark, WindowAppearance::Light);
        assert!(forced_dark.is_dark);
        let forced_light = ThemePalette::resolve(ThemeMode::Light, WindowAppearance::Dark);
        assert!(!forced_light.is_dark);
    }

    #[test]
    fn selection_overlay_is_neutral_and_translucent() {
        for dark in [false, true] {
            let p = ThemePalette::for_dark(dark);
            assert!(p.selection_overlay.a > 0.0 && p.selection_overlay.a < 1.0);
            let blended = p.sidebar_surface().blend(p.selection_overlay);
            assert!(blended.s < 0.1);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fontconfig_stack_preserves_order_resolves_aliases_and_keeps_han_fallback() {
        use linux_fontconfig::{FontconfigCandidate, select_font_stack};

        let candidates = vec![
            FontconfigCandidate {
                families: vec!["Inter".into()],
                has_han: false,
            },
            FontconfigCandidate {
                families: vec!["Missing Font".into()],
                has_han: false,
            },
            FontconfigCandidate {
                families: vec!["思源黑体 CN".into(), "Source Han Sans CN".into()],
                has_han: true,
            },
            // Duplicate of the resolved family should be skipped.
            FontconfigCandidate {
                families: vec!["Source Han Sans CN".into()],
                has_han: true,
            },
            FontconfigCandidate {
                families: vec!["Noto Sans CJK SC".into()],
                has_han: true,
            },
        ];
        let mut available = vec![
            "Inter".to_owned(),
            "Noto Sans CJK SC".to_owned(),
            "Source Han Sans CN".to_owned(),
        ];
        available.sort_unstable();

        let (primary, fallbacks) = select_font_stack(&candidates, &available, |name| {
            available.binary_search_by(|f| f.as_str().cmp(name)).is_ok()
        })
        .expect("should resolve font stack");

        assert_eq!(primary.as_ref(), "Inter");
        let fallbacks = fallbacks.expect("should preserve fallback chain");
        assert_eq!(
            fallbacks.fallback_list(),
            &["Source Han Sans CN", "Noto Sans CJK SC"]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fontconfig_stack_scans_past_cap_to_include_first_han_font() {
        use linux_fontconfig::{FontconfigCandidate, select_font_stack};

        let mut candidates: Vec<FontconfigCandidate> = (0..10)
            .map(|idx| FontconfigCandidate {
                families: vec![format!("Latin {idx:02}")],
                has_han: false,
            })
            .collect();
        candidates.push(FontconfigCandidate {
            families: vec!["Sarasa UI SC".into()],
            has_han: true,
        });
        candidates.push(FontconfigCandidate {
            families: vec!["Sarasa UI HC".into()],
            has_han: true,
        });

        let mut available: Vec<String> = candidates
            .iter()
            .flat_map(|c| c.families.iter().cloned())
            .collect();
        available.sort_unstable();

        let (primary, fallbacks) = select_font_stack(&candidates, &available, |_| true)
            .expect("should resolve font stack");
        assert_eq!(primary.as_ref(), "Latin 00");
        let list = fallbacks.expect("should include fallbacks");
        assert!(list.fallback_list().iter().any(|f| f == "Sarasa UI SC"));
        assert!(!list.fallback_list().iter().any(|f| f == "Sarasa UI HC"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fontconfig_stack_falls_back_to_preferred_when_fontconfig_is_empty() {
        use linux_fontconfig::select_font_stack;

        let mut available = vec!["Source Han Sans CN".to_owned(), "DejaVu Sans".to_owned()];
        available.sort_unstable();

        let (primary, fallbacks) =
            select_font_stack(&[], &available, |_| true).expect("should use fallback list");
        assert_eq!(primary.as_ref(), "Source Han Sans CN");
        assert!(fallbacks.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fontconfig_query_honors_custom_config_and_locale() {
        use linux_fontconfig::{fontconfig_lang_for_locale, query_sans_serif_with_config_file};

        assert_eq!(
            fontconfig_lang_for_locale(Locale::SimplifiedChinese),
            Some("zh-cn")
        );
        assert_eq!(fontconfig_lang_for_locale(Locale::English), None);

        // Verify live libfontconfig respects an explicit <match> binding="strong"
        // preference when those fonts exist on the host.
        let system_candidates = query_sans_serif_with_config_file(
            std::path::Path::new("/etc/fonts/fonts.conf"),
            Some("zh-cn"),
        );
        let Some(first_candidate) = system_candidates.first() else {
            return;
        };
        let Some(second_family) = system_candidates
            .iter()
            .skip(1)
            .find_map(|c| {
                c.families
                    .iter()
                    .find(|f| !first_candidate.families.iter().any(|first| first == *f))
            })
            .cloned()
        else {
            return;
        };

        let temp_dir = std::env::temp_dir().join(format!(
            "oplus-connect-fc-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp fontconfig dir");
        let conf_path = temp_dir.join("fonts.conf");
        let escaped = second_family
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let xml = format!(
            r#"<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
<fontconfig>
  <include ignore_missing="yes">/etc/fonts/fonts.conf</include>
  <match target="pattern">
    <test name="family"><string>sans-serif</string></test>
    <edit name="family" mode="prepend_first" binding="strong">
      <string>{escaped}</string>
    </edit>
  </match>
</fontconfig>
"#
        );
        std::fs::write(&conf_path, xml).expect("write temp fonts.conf");

        let custom = query_sans_serif_with_config_file(&conf_path, Some("zh-cn"));
        let _ = std::fs::remove_dir_all(&temp_dir);

        let first = custom
            .first()
            .expect("custom fontconfig should resolve at least one font");
        assert!(
            first.families.iter().any(|f| f == &second_family),
            "expected custom fontconfig primary {second_family:?}, got {:?}",
            first.families
        );
    }
}
