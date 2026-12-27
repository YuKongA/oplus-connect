use std::{
    borrow::Cow,
    sync::{Arc, mpsc},
};

use gpui_kit::{App, Global, SharedString};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum LanguagePreference {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    SimplifiedChinese,
}

impl LanguagePreference {
    fn resolve(self, system: impl FnOnce() -> Locale) -> Locale {
        match self {
            Self::System => system(),
            Self::English => Locale::English,
            Self::SimplifiedChinese => Locale::SimplifiedChinese,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Locale {
    #[default]
    English,
    SimplifiedChinese,
}

impl Locale {
    fn system() -> Self {
        Self::negotiate(sys_locale::get_locales())
    }

    fn negotiate(locales: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        locales
            .into_iter()
            .find_map(|tag| Self::from_tag(tag.as_ref()))
            .unwrap_or_default()
    }

    fn from_tag(tag: &str) -> Option<Self> {
        let mut subtags = tag.split('-');
        let language = subtags.next()?;
        if language.eq_ignore_ascii_case("en") {
            return Some(Self::English);
        }
        if !language.eq_ignore_ascii_case("zh") {
            return None;
        }
        match subtags.next() {
            Some(script) if script.len() == 4 => script
                .eq_ignore_ascii_case("Hans")
                .then_some(Self::SimplifiedChinese),
            Some(region)
                if ["HK", "MO", "TW"]
                    .iter()
                    .any(|r| r.eq_ignore_ascii_case(region)) =>
            {
                None
            }
            _ => Some(Self::SimplifiedChinese),
        }
    }

    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::SimplifiedChinese => "zh-CN",
        }
    }

    pub(crate) fn current(cx: &App) -> Self {
        cx.global::<Language>().locale
    }

    pub fn text(self, key: &'static str) -> &'static str {
        match crate::_rust_i18n_try_translate(self.code(), key) {
            Some(Cow::Borrowed(text)) => text,
            _ => key,
        }
    }
}

macro_rules! tr {
    ($locale:expr, $key:expr $(, $name:ident = $value:expr)* $(,)?) => {
        rust_i18n::t!($key, locale = ($locale).code() $(, $name = $value)*).into_owned()
    };
}
pub(crate) use tr;

/// A message that can be rendered again after a language change.
#[derive(Clone, Debug, Default)]
pub enum Message {
    #[default]
    Empty,
    Key(&'static str),
    WithDetail {
        key: &'static str,
        detail: String,
    },
    Resolution {
        width: u32,
        height: u32,
    },
    Diagnostic(Arc<anyhow::Error>),
    Raw(SharedString),
}

impl From<&'static str> for Message {
    fn from(key: &'static str) -> Self {
        Self::Key(key)
    }
}

impl From<String> for Message {
    fn from(text: String) -> Self {
        Self::Raw(text.into())
    }
}

impl Message {
    pub(crate) fn with_detail(key: &'static str, detail: impl Into<String>) -> Self {
        Self::WithDetail {
            key,
            detail: detail.into(),
        }
    }

    pub(crate) fn render(&self, locale: Locale) -> SharedString {
        match self {
            Self::Empty => SharedString::default(),
            Self::Key(key) => SharedString::new_static(locale.text(key)),
            Self::WithDetail { key, detail } => tr!(locale, key, detail = detail).into(),
            Self::Resolution { width, height } => tr!(
                locale,
                "session.cast.displaying",
                width = width,
                height = height
            )
            .into(),
            Self::Diagnostic(error) => crate::diagnostic::render(error, locale).into(),
            Self::Raw(text) => text.clone(),
        }
    }
}

pub(crate) struct Language {
    preference: LanguagePreference,
    locale: Locale,
    tray: mpsc::Sender<Locale>,
}

impl Global for Language {}

impl Language {
    pub(crate) fn preference(cx: &App) -> LanguagePreference {
        cx.global::<Self>().preference
    }

    pub(crate) fn apply(preference: LanguagePreference, cx: &mut App) {
        let locale = preference.resolve(Locale::system);
        let language = cx.global_mut::<Self>();
        language.preference = preference;
        if language.locale != locale {
            language.locale = locale;
            let _ = language.tray.send(locale);
            gpui_kit::component::set_locale(locale.code());
            crate::theme::Theme::sync_ui_font(locale, cx);
            cx.refresh_windows();
        }
    }
}

pub fn init(cx: &mut App) -> (Locale, mpsc::Receiver<Locale>) {
    init_with_preference(
        crate::persisted::Store::user().load_language_preference(),
        cx,
    )
}

pub(crate) fn init_with_preference(
    preference: LanguagePreference,
    cx: &mut App,
) -> (Locale, mpsc::Receiver<Locale>) {
    let locale = preference.resolve(Locale::system);
    let (tray, updates) = mpsc::channel();
    gpui_kit::component::set_locale(locale.code());
    cx.set_global(Language {
        preference,
        locale,
        tray,
    });
    (locale, updates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooses_the_first_supported_system_language() {
        assert_eq!(
            Locale::negotiate(["fr-FR", "zh-CN", "en-US"]),
            Locale::SimplifiedChinese
        );
        assert_eq!(Locale::negotiate(["en-GB", "zh-CN"]), Locale::English);
        assert_eq!(Locale::negotiate(["fr-FR", "ja-JP"]), Locale::English);
        assert_eq!(Locale::negotiate([] as [&str; 0]), Locale::English);
    }

    #[test]
    fn matches_simplified_chinese_tags_and_preserves_script_preferences() {
        for tag in ["zh", "zh-cn", "zh-Hans-SG", "zh-SG", "zh-Hans-TW"] {
            assert_eq!(
                Locale::from_tag(tag),
                Some(Locale::SimplifiedChinese),
                "{tag}"
            );
        }
        for tag in ["zh-TW", "zh-HK", "zh-MO", "zh-Hant-CN", "zh-Latn"] {
            assert_eq!(Locale::from_tag(tag), None, "{tag}");
        }
    }

    #[test]
    fn only_system_preference_consults_the_system_language() {
        assert_eq!(
            LanguagePreference::default().resolve(|| Locale::SimplifiedChinese),
            Locale::SimplifiedChinese
        );
        assert_eq!(
            LanguagePreference::English.resolve(|| unreachable!()),
            Locale::English
        );
        assert_eq!(
            LanguagePreference::SimplifiedChinese.resolve(|| unreachable!()),
            Locale::SimplifiedChinese
        );
    }

    #[test]
    fn localized_messages_keep_arguments_across_language_changes() {
        let message = Message::Resolution {
            width: 1920,
            height: 1080,
        };
        assert_eq!(
            message.render(Locale::English).as_str(),
            "Displaying · 1920 × 1080"
        );
        assert_eq!(
            message.render(Locale::SimplifiedChinese).as_str(),
            "正在显示 · 1920 × 1080"
        );
        assert_eq!(
            crate::_rust_i18n_try_translate("fr", "app.title").as_deref(),
            Some("OPLUS Connect")
        );
    }
}
