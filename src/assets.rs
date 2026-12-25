use anyhow::Context as _;
use gpui::{
    App, Asset, AssetSource, DevicePixels, Font, FontFallbacks, ImageCacheError, RenderImage,
    SharedString, Size, SvgSize, font,
};
use std::{borrow::Cow, sync::Arc};
pub struct Assets;
impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            "sort" => Some(Cow::Borrowed(include_bytes!("../assets/icons/sort.svg"))),
            "error" => Some(Cow::Borrowed(include_bytes!("../assets/icons/error.svg"))),
            "error-filled" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/error-filled.svg"
            ))),
            "chart-up" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/chart-up.svg"
            ))),
            "chart-down" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/chart-down.svg"
            ))),
            "chart-same" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/chart-same.svg"
            ))),
            "comment-expand" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/comment-expand.svg"
            ))),
            "comment-collapse" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/comment-collapse.svg"
            ))),
            "play" => Some(Cow::Borrowed(include_bytes!("../assets/icons/play.svg"))),
            "pause" => Some(Cow::Borrowed(include_bytes!("../assets/icons/pause.svg"))),
            "next" => Some(Cow::Borrowed(include_bytes!("../assets/icons/next.svg"))),
            "previous" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/previous.svg"
            ))),
            "explore" => Some(Cow::Borrowed(include_bytes!("../assets/icons/explore.svg"))),
            "search" => Some(Cow::Borrowed(include_bytes!("../assets/icons/search.svg"))),
            "search-empty" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/search-empty.svg"
            ))),
            "bookmark" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/bookmark.svg"
            ))),
            "bookmark-filled" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/bookmark-filled.svg"
            ))),
            "history" => Some(Cow::Borrowed(include_bytes!("../assets/icons/history.svg"))),
            "sign-in" => Some(Cow::Borrowed(include_bytes!("../assets/icons/sign-in.svg"))),
            "check" => Some(Cow::Borrowed(include_bytes!("../assets/icons/check.svg"))),
            "expand-more" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/expand-more.svg"
            ))),
            "player-controls" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/player-controls.svg"
            ))),
            "volume" => Some(Cow::Borrowed(include_bytes!("../assets/icons/volume.svg"))),
            "mute" => Some(Cow::Borrowed(include_bytes!("../assets/icons/mute.svg"))),
            "plus" => Some(Cow::Borrowed(include_bytes!("../assets/icons/plus.svg"))),
            "add-circle" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/add-circle.svg"
            ))),
            "search-clear" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/search-clear.svg"
            ))),
            "search-save" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/search-save.svg"
            ))),
            "close" => Some(Cow::Borrowed(include_bytes!("../assets/icons/close.svg"))),
            "back" => Some(Cow::Borrowed(include_bytes!("../assets/icons/back.svg"))),
            "arrow-back" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/arrow-back.svg"
            ))),
            "forward" => Some(Cow::Borrowed(include_bytes!("../assets/icons/forward.svg"))),
            "shuffle" => Some(Cow::Borrowed(include_bytes!("../assets/icons/shuffle.svg"))),
            "shuffle-on" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/shuffle-on.svg"
            ))),
            "captions" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/captions.svg"
            ))),
            "captions-on" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/captions-on.svg"
            ))),
            "repeat" => Some(Cow::Borrowed(include_bytes!("../assets/icons/repeat.svg"))),
            "repeat-on" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/repeat-on.svg"
            ))),
            "repeat-one" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/repeat-one.svg"
            ))),
            "music" => Some(Cow::Borrowed(include_bytes!("../assets/icons/music.svg"))),
            "explicit" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/explicit.svg"
            ))),
            "home-filled" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/home-filled.svg"
            ))),
            "explore-filled" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/explore-filled.svg"
            ))),
            "new-releases" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/new-releases.svg"
            ))),
            "trending-up" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/trending-up.svg"
            ))),
            "mood" => Some(Cow::Borrowed(include_bytes!("../assets/icons/mood.svg"))),
            "podcasts" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/podcasts.svg"
            ))),
            "mix" => Some(Cow::Borrowed(include_bytes!("../assets/icons/mix.svg"))),
            "home-outlined" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/home-outlined.svg"
            ))),
            "explore-outlined" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/explore-outlined.svg"
            ))),
            "settings" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/settings.svg"
            ))),
            "fullscreen" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/fullscreen.svg"
            ))),
            "mini-player" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/mini-player.svg"
            ))),
            "exit-fullscreen" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/exit-fullscreen.svg"
            ))),
            "info" => Some(Cow::Borrowed(include_bytes!("../assets/icons/info.svg"))),
            "help" => Some(Cow::Borrowed(include_bytes!("../assets/icons/help.svg"))),
            "premium" => Some(Cow::Borrowed(include_bytes!("../assets/icons/premium.svg"))),
            "policy" => Some(Cow::Borrowed(include_bytes!("../assets/icons/policy.svg"))),
            "feedback" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/feedback.svg"
            ))),
            "menu" => Some(Cow::Borrowed(include_bytes!("../assets/icons/menu.svg"))),
            "more" => Some(Cow::Borrowed(include_bytes!("../assets/icons/more.svg"))),
            "thumb-up" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/thumb-up.svg"
            ))),
            "thumb-up-filled" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/thumb-up-filled.svg"
            ))),
            "thumb-down" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/thumb-down.svg"
            ))),
            "playlist-add-check" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/playlist-add-check.svg"
            ))),
            "badge-artist" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/badge-artist.svg"
            ))),
            "badge-verified" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/badge-verified.svg"
            ))),
            "comment-pin" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/comment-pin.svg"
            ))),
            "playlist-pin" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/playlist-pin.svg"
            ))),
            "description" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/description.svg"
            ))),
            "logout" => Some(Cow::Borrowed(include_bytes!("../assets/icons/logout.svg"))),
            "switch-account" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/switch-account.svg"
            ))),
            "drag-handle" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/drag-handle.svg"
            ))),
            "collapse" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/collapse.svg"
            ))),
            "thumb-down-filled" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/thumb-down-filled.svg"
            ))),
            "menu-mix" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-mix.svg"
            ))),
            "menu-play-next" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-play-next.svg"
            ))),
            "menu-add-queue" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-add-queue.svg"
            ))),
            "menu-library" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-library.svg"
            ))),
            "menu-like" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-like.svg"
            ))),
            "menu-save-playlist" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-save-playlist.svg"
            ))),
            "menu-remove" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-remove.svg"
            ))),
            "menu-album" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-album.svg"
            ))),
            "menu-artist" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-artist.svg"
            ))),
            "menu-credits" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-credits.svg"
            ))),
            "menu-share" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-share.svg"
            ))),
            "menu-eye" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-eye.svg"
            ))),
            "menu-eye-off" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-eye-off.svg"
            ))),
            "menu-not-interested" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-not-interested.svg"
            ))),
            "menu-sleep" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-sleep.svg"
            ))),
            "menu-report" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-report.svg"
            ))),
            "menu-stats" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-stats.svg"
            ))),
            "menu-delete" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-delete.svg"
            ))),
            "menu-up" => Some(Cow::Borrowed(include_bytes!("../assets/icons/menu-up.svg"))),
            "menu-down" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/menu-down.svg"
            ))),
            "share-whatsapp" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/share-whatsapp.svg"
            ))),
            "share-facebook" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/share-facebook.svg"
            ))),
            "share-x" => Some(Cow::Borrowed(include_bytes!("../assets/icons/share-x.svg"))),
            "share-messages" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/share-messages.svg"
            ))),
            "share-email" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/share-email.svg"
            ))),
            "share-reddit" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/share-reddit.svg"
            ))),
            "share-pinterest" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/share-pinterest.svg"
            ))),
            "share-linkedin" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/share-linkedin.svg"
            ))),
            "logo" => Some(Cow::Borrowed(include_bytes!("../assets/icons/logo.svg"))),
            _ => None,
        })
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
