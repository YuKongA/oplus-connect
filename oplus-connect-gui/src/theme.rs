use gpui_kit::component::{Theme as KitTheme, ThemeMode as KitThemeMode};
use gpui_kit::{App, Hsla, Window, WindowAppearance, rgb, rgba, transparent_black};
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

pub struct Theme;

impl Theme {
    pub fn init(cx: &mut App) {
        Self::install_ui_font(cx);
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

    fn apply_window_chrome(is_dark: bool, cx: &mut App) {
        let palette = ThemePalette::for_dark(is_dark);
        let theme = KitTheme::global_mut(cx);
        theme.window_radius = gpui_kit::px(12.0);
        theme.colors.window_border = palette.border;
    }

    /// Prefer one family covering Latin and CJK so fallback metrics cannot
    /// shift baselines inside a centred line box.
    fn install_ui_font(cx: &mut App) {
        const PREFERRED: [&str; 7] = [
            "MiSans VF",
            "MiSans",
            "OPPO Sans",
            "HarmonyOS Sans SC",
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "Microsoft YaHei UI",
        ];
        let available = cx.text_system().all_font_names();
        let Some(family) = PREFERRED
            .iter()
            .find(|family| available.iter().any(|name| name == *family))
        else {
            return;
        };
        KitTheme::global_mut(cx).font_family = (*family).into();
    }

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
}
