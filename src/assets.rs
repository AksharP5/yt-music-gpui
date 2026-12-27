use anyhow::Context as _;
use gpui::{
    App, Asset, AssetSource, DevicePixels, Font, FontFallbacks, ImageCacheError, RenderImage,
    SharedString, Size, SvgSize, font,
};
use std::{borrow::Cow, sync::Arc};

macro_rules! icons {
    ($($name:literal)*) => {
        &[$(($name, include_bytes!(concat!("../assets/icons/", $name, ".svg")))),*]
    };
}

const ICONS: &[(&str, &[u8])] = icons!(
    "add-circle"
    "arrow-back"
    "back"
    "badge-artist"
    "badge-verified"
    "bookmark"
    "bookmark-filled"
    "captions"
    "captions-on"
    "chart-down"
    "chart-same"
    "chart-up"
    "check"
    "close"
    "collapse"
    "comment-pin"
    "description"
    "drag-handle"
    "error"
    "error-filled"
    "exit-fullscreen"
    "exit-mini-player"
    "expand-less"
    "expand-more"
    "explicit"
    "explore-filled"
    "explore-outlined"
    "feedback"
    "forward"
    "fullscreen"
    "help"
    "history"
    "home-filled"
    "home-outlined"
    "info"
    "logo"
    "logout"
    "menu"
    "menu-add-queue"
    "menu-album"
    "menu-artist"
    "menu-credits"
    "menu-delete"
    "menu-down"
    "menu-eye"
    "menu-eye-off"
    "menu-not-interested"
    "menu-play-next"
    "menu-remove"
    "menu-report"
    "menu-share"
    "menu-sleep"
    "menu-stats"
    "menu-up"
    "mini-player"
    "mix"
    "mood"
    "more"
    "music"
    "mute"
    "new-releases"
    "next"
    "pause"
    "play"
    "player-controls"
    "playlist-add-check"
    "playlist-pin"
    "plus"
    "podcasts"
    "policy"
    "premium"
    "previous"
    "repeat"
    "repeat-on"
    "repeat-one"
    "save-playlist"
    "search"
    "settings"
    "share-email"
    "share-facebook"
    "share-linkedin"
    "share-messages"
    "share-pinterest"
    "share-reddit"
    "share-whatsapp"
    "share-x"
    "shuffle"
    "shuffle-on"
    "sign-in"
    "sort"
    "switch-account"
    "thumb-down"
    "thumb-down-filled"
    "thumb-up"
    "thumb-up-filled"
    "trending-up"
    "volume"
);

pub struct Assets;
impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }
    fn list(&self, _: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// An embedded SVG in its own colors, rasterized at device resolution to avoid resampling
/// thin shapes.
pub struct Picture;

impl Asset for Picture {
    type Source = (&'static str, Size<DevicePixels>);
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    fn load(
        (name, size): Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let renderer = cx.svg_renderer();
        async move {
            let bytes = Assets
                .load(name)?
                .with_context(|| format!("no picture named {name}"))?;
            let svg = renderer.parse_svg(&bytes)?;
            renderer
                .render_parsed(&svg, SvgSize::ExactSize(size))
                .map_err(Into::into)
        }
    }
}

/// Roboto's weights as separate faces: GPUI draws a variable font only at its
/// default weight. Roboto Mono is loaded lazily when the keyboard shortcut sheet opens.
pub const FONTS: [&[u8]; 3] = [
    include_bytes!("../assets/fonts/Roboto-Regular.ttf"),
    include_bytes!("../assets/fonts/Roboto-Medium.ttf"),
    include_bytes!("../assets/fonts/Roboto-Bold.ttf"),
];

const ROBOTO_MONO_BOLD: &[u8] = include_bytes!("../assets/fonts/RobotoMono-Bold.ttf");

pub fn load_fonts(cx: &App) -> anyhow::Result<()> {
    cx.text_system()
        .add_fonts(FONTS.iter().map(|font| Cow::Borrowed(*font)).collect())?;
    #[cfg(target_os = "linux")]
    warm_fonts(cx);
    Ok(())
}

/// Text in a weight not used before opens every installed font to find its match. Doing that
/// here keeps it off the main thread, one weight at a time so drawn text never waits for all.
#[cfg(target_os = "linux")]
fn warm_fonts(cx: &App) {
    use gpui::FontWeight;

    let text = cx.text_system().clone();
    cx.background_executor()
        .spawn(async move {
            for weight in [FontWeight::NORMAL, FontWeight::MEDIUM, FontWeight::BOLD] {
                text.prewarm_fonts(&[Font { weight, ..roboto() }]);
            }
        })
        .detach();
}

pub fn ensure_mono_font(cx: &App) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static LOADED: AtomicBool = AtomicBool::new(false);
    if !LOADED.swap(true, Ordering::AcqRel)
        && let Err(error) = cx
            .text_system()
            .add_fonts(vec![Cow::Borrowed(ROBOTO_MONO_BOLD)])
    {
        LOADED.store(false, Ordering::Release);
        eprintln!("Could not load Roboto Mono font: {error:#}");
    }
}

/// Roboto, falling back to the Noto Sans CJK face Chrome on Linux picks for the
/// UI language. Text measured to match drawn text must use this same font.
pub fn roboto() -> Font {
    Font {
        fallbacks: cjk_fallbacks(),
        ..font("Roboto")
    }
}

/// Debian and Ubuntu ship Noto Sans CJK without Roboto Medium's weight, so
/// cosmic-text's script fallback skips it and shapes CJK text with every
/// installed font in turn, taking up to 20 ms per title. Naming the family
/// makes it the first font tried.
#[cfg(target_os = "linux")]
fn cjk_fallbacks() -> Option<FontFallbacks> {
    static FALLBACKS: std::sync::LazyLock<FontFallbacks> = std::sync::LazyLock::new(|| {
        FontFallbacks::from_fonts(vec![noto_sans_cjk(|name| std::env::var(name).ok()).into()])
    });
    Some(FALLBACKS.clone())
}

#[cfg(not(target_os = "linux"))]
fn cjk_fallbacks() -> Option<FontFallbacks> {
    None
}

/// The Han variant for the UI language, read from the variables gettext uses,
/// in its order. Languages without their own variant get Japanese, as Chrome does.
#[cfg(target_os = "linux")]
fn noto_sans_cjk(var: impl Fn(&str) -> Option<String>) -> &'static str {
    let locale = ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(var)
        .find_map(|value| {
            let first = value.split(':').next().unwrap_or_default();
            (!first.is_empty()).then(|| first.to_owned())
        })
        .unwrap_or_default();
    let mut parts = locale.split(['_', '-', '.', '@']);
    match (parts.next(), parts.next()) {
        (Some("ko"), _) => "Noto Sans CJK KR",
        (Some("zh"), Some("TW")) => "Noto Sans CJK TC",
        (Some("zh"), Some("HK" | "MO")) => "Noto Sans CJK HK",
        (Some("zh"), _) => "Noto Sans CJK SC",
        _ => "Noto Sans CJK JP",
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::noto_sans_cjk;

    fn pick(vars: &[(&str, &str)]) -> &'static str {
        noto_sans_cjk(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn cjk_family_follows_the_ui_language() {
        for (lang, family) in [
            ("ja_JP.UTF-8", "Noto Sans CJK JP"),
            ("ko_KR.UTF-8", "Noto Sans CJK KR"),
            ("zh_TW.UTF-8", "Noto Sans CJK TC"),
            ("zh_HK.UTF-8", "Noto Sans CJK HK"),
            ("zh_MO", "Noto Sans CJK HK"),
            ("zh_CN.UTF-8", "Noto Sans CJK SC"),
            ("zh_SG", "Noto Sans CJK SC"),
            ("zh", "Noto Sans CJK SC"),
            ("en_US.UTF-8", "Noto Sans CJK JP"),
            ("C.UTF-8", "Noto Sans CJK JP"),
        ] {
            assert_eq!(pick(&[("LANG", lang)]), family, "LANG={lang}");
        }
        assert_eq!(pick(&[]), "Noto Sans CJK JP");
    }

    #[test]
    fn first_set_locale_variable_wins() {
        assert_eq!(
            pick(&[("LANGUAGE", "zh_TW:ja"), ("LC_ALL", "ko_KR.UTF-8")]),
            "Noto Sans CJK TC"
        );
        assert_eq!(
            pick(&[
                ("LANGUAGE", ""),
                ("LC_MESSAGES", "ko_KR.UTF-8"),
                ("LANG", "zh_CN.UTF-8"),
            ]),
            "Noto Sans CJK KR"
        );
        assert_eq!(
            pick(&[("LC_ALL", "zh_HK.UTF-8"), ("LC_MESSAGES", "ja_JP.UTF-8")]),
            "Noto Sans CJK HK"
        );
    }
}
