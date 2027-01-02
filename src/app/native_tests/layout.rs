//! Input and geometry regressions for horizontally clipped controls and collection pages.
use super::keyboard::destination;
use super::navigation::check_cache_window;
use super::{
    NativeWindow,
    render::{capture, key},
};
use crate::app::{Music, Overlay, Playback, Route, sync::tests::page};
use crate::catalog::{BrowseChoice, BrowseLink, ShelfLayout};
use crate::library::Repeat;
use crate::theme::Theme;
use gpui::{
    App, AsyncApp, Bounds, FocusHandle, Global, MouseButton, Pixels, PlatformInput, Point,
    ScrollDelta, ScrollEvent, ScrollHandle, SharedString, TextLayout, TextRun, Window,
    WindowHandle, font, point, px, size,
};

#[derive(Default)]
struct CardSubtitles {
    last_focus: Vec<FocusHandle>,
    layouts: Vec<TextLayout>,
}
impl Global for CardSubtitles {}

/// The text of the last tooltip drawn, recorded only while a test asks.
#[derive(Default)]
struct ShownHint(Option<SharedString>);
impl Global for ShownHint {}

pub(in crate::app) fn observe_hint(text: &SharedString, cx: &mut App) {
    if cx.has_global::<ShownHint>() {
        cx.global_mut::<ShownHint>().0 = Some(text.clone());
    }
}

/// Where the last tooltip was placed and the control it describes.
#[derive(Default)]
pub(super) struct PlacedHint(pub(super) Option<(Bounds<Pixels>, Bounds<Pixels>)>);
impl Global for PlacedHint {}

pub(in crate::app) fn observe_hint_bounds(
    anchor: Bounds<Pixels>,
    hint: Bounds<Pixels>,
    cx: &mut App,
) {
    if cx.has_global::<PlacedHint>() {
        cx.global_mut::<PlacedHint>().0 = Some((anchor, hint));
    }
}

pub(in crate::app) fn observe_card_subtitle(
    handles: &[FocusHandle],
    layout: &TextLayout,
    cx: &mut App,
) {
    if cx.has_global::<CardSubtitles>() {
        let subtitles = cx.global_mut::<CardSubtitles>();
        subtitles.last_focus = handles.to_vec();
        subtitles.layouts.push(layout.clone());
    }
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn guest_settings_menu_follows_the_header_on_resize() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(850.), px(640.)));
            view.account = None;
            view.route = Route::Explore;
            cx.notify();
        });
        ui.frame().await;
        ui.click(point(px(686.), px(32.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, window, _| {
            assert!(matches!(view.overlay_kind(), Some(Overlay::Account)));
            window.resize(size(px(1600.), px(960.)));
        });
        ui.frame().await;
        ui.click(point(px(1200.), px(120.)), MouseButton::Left);
        ui.update(|view, _, _| assert!(matches!(view.overlay_kind(), Some(Overlay::Settings))));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn narrow_carousel_next_reveals_its_first_clipped_card() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(850.), px(800.)));
            view.account = None;
            view.route = Route::Explore;
            view.page = page(0, false);
            view.page.shelves = vec![super::performance::cards(12)];
            view.shelf_scroll.clear();
            view.rebuild_rows();
            cx.notify();
        });
        let next = point(px(770.), px(130.));
        ui.hover(next).await;
        ui.click(next, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.shelf_scroll[&0].offset().x,
                px(-650.),
                "Next must bring in the fourth card rather than jump past it"
            );
        });
        ui.click(point(px(718.), px(130.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| assert_eq!(view.shelf_scroll[&0].offset().x, px(0.)));
    })
}

#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn wide_carousel_cards_start_where_the_web_places_them() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(1920.), px(900.)));
            view.account = None;
            view.theme.raised = gpui::rgb(0x00ff00).into();
            view.route = Route::Explore;
            view.page = page(0, false);
            view.page.shelves = vec![super::performance::cards(12)];
            view.shelf_scroll.clear();
            view.rebuild_rows();
            cx.notify();
        });
        ui.hover(point(px(2.), px(2.))).await;
        for zoom in ["ctrl-0", "ctrl--"] {
            ui.key(zoom).await;
            ui.update(|_, win, _| win.resize(size(px(1920.), px(900.))));
            ui.frame().await;
            // Compare physical pixels so a one-pixel drift on the last card still fails.
            // The web fits six 224 2/3 px cards, 24 px apart, starting at x = 346.
            let (image, sample_x, expected) = ui.update(|_, window, _| {
                let device = |x| super::device_pixel(window, x);
                let starts: [u32; 6] = std::array::from_fn(|i| {
                    device(346.) + device(i as f32 * (224. + 2. / 3. + 24.))
                });
                (capture(window, "wide-carousel-cards"), device(400.), starts)
            });
            let green = |x: u32, y: u32| {
                let pixel = image.get_pixel(x, y);
                pixel[0] < 40 && pixel[1] > 240 && pixel[2] < 40
            };
            let y = (0..image.height())
                .find(|&y| green(sample_x, y))
                .expect("the first card's artwork should be drawn")
                + 60;
            let starts: Vec<_> = (1..image.width())
                .filter(|&x| green(x, y) && !green(x - 1, y))
                .collect();
            assert_eq!(starts, expected, "{zoom}");
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_and_enter_follow_each_linked_card_subtitle_run() -> anyhow::Result<()> {
    use crate::catalog::{Collection, CreditRun, Item};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let artist = BrowseLink::new("UCfixture-artist", "First Artist");
        let mut creator = BrowseLink::new("UCfixture-creator", "Second Artist");
        creator.params = Some("issued-creator-params".into());
        ui.update(|view, win, cx| {
            cx.set_global(CardSubtitles::default());
            view.route = Route::Home;
            view.page = page(1, false);
            let shelf = &mut view.page.shelves[0];
            shelf.layout = ShelfLayout::Cards;
            shelf.items = vec![Item::from(Collection {
                id: "MPREfixture".into(),
                title: "An album".into(),
                subtitle: "Album • First Artist and Second Artist".into(),
                thumbnail: None,
                details: crate::catalog::CollectionDetails {
                    subtitle_runs: vec![
                        CreditRun::Plain("Album • ".into()),
                        CreditRun::Link(artist),
                        CreditRun::Plain(" and ".into()),
                        CreditRun::Link(creator.clone()),
                    ],
                    ..Default::default()
                },
            })];
            view.rebuild_rows();
            win.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        let handles = ui.update(|_, _, cx| cx.global::<CardSubtitles>().last_focus.clone());
        assert_eq!(handles.len(), 2);
        let focused = |cx: &mut AsyncApp, index: usize| {
            window
                .update(cx, |_, win, _| handles[index].is_focused(win))
                .unwrap()
        };
        for _ in 0..32 {
            ui.key("tab").await;
            if focused(ui.cx, 0) {
                break;
            }
        }
        assert!(focused(ui.cx, 0), "Tab must reach the first subtitle link");
        ui.key("tab").await;
        assert!(focused(ui.cx, 1), "Tab must reach the second subtitle link");
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(matches!(destination(view), Route::Browse(link) if link == &creator));
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn pressing_a_name_under_a_card_loads_that_page_not_the_cards() -> anyhow::Result<()> {
    use super::navigation::take_page_request;
    use crate::app::{CatalogTarget, Query};
    use crate::catalog::{Collection, CollectionDetails, CreditRun, Item};

    check_cache_window(async move |mut ui| {
        ui.update(|view, _, cx| {
            cx.set_global(CardSubtitles::default());
            view.route = Route::Home;
            view.page = page(1, false);
            view.page.continuation = None;
            let shelf = &mut view.page.shelves[0];
            shelf.layout = ShelfLayout::Cards;
            shelf.items = vec![Item::from(Collection {
                id: "MPREfixture".into(),
                title: "An album".into(),
                subtitle: "Album • Artist".into(),
                thumbnail: None,
                details: CollectionDetails {
                    subtitle_runs: vec![
                        CreditRun::Plain("Album • ".into()),
                        CreditRun::Link(BrowseLink::new("UCfixture-artist", "Artist")),
                    ],
                    ..Default::default()
                },
            })];
            while view.catalog_requests.pending.try_recv().is_ok() {}
            view.catalog_requests.cancel(CatalogTarget::Page);
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        let name = ui.update(|_, _, cx| {
            let layout = cx.global::<CardSubtitles>().layouts.last().unwrap();
            let start = layout.text().find("Artist").unwrap();
            layout.position_for_index(start + 2).unwrap() + point(px(0.), px(8.))
        });

        ui.hover(name).await;
        ui.press(name).await;
        ui.update(|view, _, _| {
            let job = take_page_request(view);
            assert!(matches!(&job.query, Query::Browse(link) if link.id == "UCfixture-artist"));
        });
        ui.release(name);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(
                destination(view),
                Route::Browse(link) if link.id == "UCfixture-artist"
            ));
            assert!(
                std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                    .all(|job| job.query.target() != CatalogTarget::Page)
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn clamped_text_ends_after_whole_words() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        for (text, shown) in [
            (
                "Nat King Cole Trio, Bing Crosby",
                "Nat King Cole Trio, Bing Crosby",
            ),
            (
                "Nat King Cole Trio, Frank Sinatra, Pentatonix",
                "Nat King Cole Trio, Frank Sinatra,…",
            ),
            (
                "Bing Crosby, Frank Sinatra, Gene Autry, Elvis Presley",
                "Bing Crosby, Frank Sinatra, Gene Autr…",
            ),
            ("One\nTwo\nThree", "One\nTwo…"),
            // Hebrew breaks into lines in reading order.
            ("אחת שתיים שלוש", "אחת שתיים שלוש"),
            (
                "אחת שתיים שלוש ארבע חמש שש שבע שמונה תשע עשר",
                "אחת שתיים שלוש\nארבע חמש שש שב…",
            ),
        ] {
            let clamped = ui.update(|_, window, _| {
                let style = gpui::TextStyle {
                    font_family: "Roboto".into(),
                    font_size: px(16.).into(),
                    ..window.text_style()
                };
                crate::app::components::clamp_lines(
                    text.into(),
                    &style,
                    px(145.),
                    px(0.),
                    2,
                    window,
                )
                .text
            });
            assert_eq!(clamped, shown);
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn links_in_hebrew_text_stay_on_their_words() -> anyhow::Result<()> {
    use crate::app::right_to_left::{BrokenText, sized_style};

    check_cache_window(async |mut ui| {
        ui.update(|_, window, _| {
            let text = "אחת שתיים 1:23 ארבע חמש https://example.com/a שמונה תשע";
            let style = sized_style(14., window);
            let broken = BrokenText::new(text.into(), &style, px(170.), window);
            assert!(broken.rows() > 2);
            for link in ["1:23", "https://example.com/a", "שמונה"] {
                let start = text.find(link).unwrap();
                let range = broken.range(start..start + link.len());
                assert_eq!(broken.text.get(range), Some(link));
            }
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_card_subtitle_breaks_before_a_linked_name_not_inside_it() -> anyhow::Result<()> {
    use crate::catalog::{Collection, CollectionDetails, CreditRun, Item};

    let artist = |name: &str, explicit| {
        Item::from(Collection {
            id: "MPREfixture".into(),
            title: "An album".into(),
            subtitle: format!("Album • {name}"),
            thumbnail: None,
            details: CollectionDetails {
                subtitle_runs: vec![
                    CreditRun::Plain("Album • ".into()),
                    CreditRun::Link(BrowseLink::new("UCfixture-artist", name)),
                ],
                explicit,
                ..Default::default()
            },
        })
    };
    check_cache_window(async move |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(1440.), px(900.)));
            cx.set_global(CardSubtitles::default());
            view.route = Route::Home;
            view.page = page(1, false);
            let shelf = &mut view.page.shelves[0];
            shelf.layout = ShelfLayout::Cards;
            shelf.items = vec![
                artist("Al Bo", false),
                artist("Maestro - Blink", false),
                artist("The Longest Name Any Band Has Ever Had", false),
                artist("Mo Blinkersons", true),
            ];
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        let drawn = ui.update(|_, _, cx| {
            let layouts = &cx.global::<CardSubtitles>().layouts;
            layouts[layouts.len() - 4..]
                .iter()
                .map(|layout| {
                    let text = layout.wrapped_text();
                    let text = text.replace('\u{a0}', " ").replace('\u{feff}', "");
                    text.trim_end().to_owned()
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(drawn[0], "Album • Al Bo");
        assert_eq!(drawn[1], "Album • \nMaestro - Blink");
        assert!(
            drawn[2].starts_with("Album • \nThe Longest"),
            "a name wider than the card starts its own line: {:?}",
            drawn[2]
        );
        // After an explicit mark the web wraps a name like plain text.
        assert_eq!(
            drawn[3].trim_start_matches('\u{200a}'),
            "Album • Mo \nBlinkersons"
        );
    })
}

struct QueueError {
    message: gpui::TextLayout,
    retry: gpui::Bounds<Pixels>,
}
impl Global for QueueError {}

pub(in crate::app) fn observe_queue_error(row: gpui::Div, text: &gpui::StyledText) -> gpui::Div {
    let message = text.layout().clone();
    row.on_children_prepainted(move |children, _, cx| {
        cx.set_global(QueueError {
            message: message.clone(),
            retry: *children.last().unwrap(),
        });
    })
}

const QUEUE_ERROR: &str = "The continuation request for the remaining playlist tracks failed before the next page arrived";

pub(super) async fn retry_compact_queue(
    window: WindowHandle<Music>,
    cx: &mut AsyncApp,
    events: &async_channel::Receiver<crate::queue_source::Event>,
) {
    let mut ui = NativeWindow { window, cx };
    compact_retry_position(&mut ui, 960., 680.).await;
    compact_retry_position(&mut ui, 960., 281.).await;
    // Tab from the sole queue row's menu to Retry.
    let before = ui.update(|view, win, cx| {
        view.queue_focus.focus(1, win, cx);
        serde_json::to_value(&view.library.queue).unwrap()
    });
    key(ui.window, ui.cx, "tab").await;
    key(ui.window, ui.cx, "enter").await;
    ui.update(|view, _, _| assert!(view.queue_source.error().is_none(), "Enter must retry"));
    let failed = events.recv().await.unwrap();
    ui.update(|view, _, cx| {
        view.queue_source_result(failed, cx);
        assert!(view.queue_source.error().is_some());
        assert_eq!(
            serde_json::to_value(&view.library.queue).unwrap(),
            before,
            "the failed retry changed the loaded queue"
        );
    });
    compact_retry_position(&mut ui, 850., 560.).await;
    let retry = compact_retry_position(&mut ui, 493., 281.).await;
    ui.hover(retry).await;
    ui.cx
        .background_executor()
        .timer(std::time::Duration::from_millis(800))
        .await;
    ui.frame().await;
    let shown = ui.cx.update(|cx| cx.global::<ShownHint>().0.clone());
    assert_eq!(shown.as_deref(), Some(QUEUE_ERROR));
    ui.click(retry, MouseButton::Left);
}

async fn compact_retry_position(
    ui: &mut NativeWindow<'_>,
    width: f32,
    height: f32,
) -> Point<Pixels> {
    let requested = size(px(width), px(height));
    ui.update(|view, win, cx| {
        win.resize(requested);
        view.player_page.sheet_open = true;
        cx.set_global(ShownHint::default());
        cx.notify();
    });
    ui.frame().await;
    // In a stacked layout scroll the page down to the queue.
    ui.update(|view, _, cx| {
        let page = &view.player_page.page_scroll;
        page.set_offset(point(px(0.), -page.max_offset().y));
        cx.notify();
    });
    ui.frame().await;
    ui.update(|view, win, cx| {
        super::assert_viewport(win, requested);
        let QueueError { message, retry } = cx.remove_global::<QueueError>();
        let list = view.player_page.queue_bounds.get();
        let row = view.player_page.queue_row_height;
        assert!(
            row > px(0.) && win.pixel_snap(list.size.height) >= win.pixel_snap(row),
            "Retry hid the only queued song: {list:?}, row {row:?}"
        );
        let viewport = gpui::Bounds::new(point(px(0.), px(0.)), win.viewport_size());
        let pixels = |rect: Bounds<Pixels>| rect.to_device_pixels(win.scale_factor());
        assert_eq!(pixels(retry.intersect(&viewport)), pixels(retry));
        assert!(win.pixel_snap(retry.top()) >= win.pixel_snap(list.bottom()));
        if height == 281. {
            let label = message.bounds();
            assert_eq!(pixels(label.intersect(&retry)), pixels(label));

            capture(win, &format!("queue-retry-short-{width}"));
            return retry.center();
        }
        assert_eq!(message.text(), QUEUE_ERROR);
        let line = message.line_layout_for_index(0).unwrap();
        let bounds = message.bounds();
        assert!(line.font_size() >= px(14.));
        assert_eq!(
            line.wrap_boundaries.is_empty(),
            line.unwrapped_layout.width <= bounds.size.width,
            "wrap the summary when it exceeds the available width"
        );
        assert!(bounds.left() >= list.left() && bounds.top() >= list.bottom());
        let end = message.position_for_index(message.len()).unwrap();
        assert!(
            bounds.right() < retry.left()
                && end.x <= bounds.right()
                && end.y + message.line_height() <= bounds.bottom() + px(1.),
            "message clipped at {width}: {bounds:?}, Retry {retry:?}"
        );
        assert!(
            !retry.is_empty()
                && retry.center().y >= bounds.top()
                && retry.center().y <= bounds.bottom()
        );
        assert!(bounds.is_contained_within(&viewport));
        capture(win, &format!("queue-continuation-retry-{width}"));
        retry.center()
    })
}

/// The Settings section list and section, and the About update text and its action.
#[derive(Default)]
struct SettingsLayout {
    panes: Vec<Bounds<Pixels>>,
    update_row: Vec<Bounds<Pixels>>,
}
impl Global for SettingsLayout {}

pub(in crate::app) fn observe_settings_panes(panes: gpui::Div) -> gpui::Div {
    panes.on_children_prepainted(|children, _, cx| {
        if cx.has_global::<SettingsLayout>() {
            cx.global_mut::<SettingsLayout>().panes = children;
        }
    })
}

pub(in crate::app) fn observe_update_row(row: gpui::Div) -> gpui::Div {
    row.on_children_prepainted(|children, _, cx| {
        if cx.has_global::<SettingsLayout>() {
            cx.global_mut::<SettingsLayout>().update_row = children;
        }
    })
}

/// The bounds of the open dialog.
#[derive(Default)]
pub(super) struct DialogLayout(pub(super) Option<Bounds<Pixels>>);
impl Global for DialogLayout {}

pub(in crate::app) fn record_dialog(children: &[Bounds<Pixels>], cx: &mut App) {
    if cx.has_global::<DialogLayout>() {
        cx.global_mut::<DialogLayout>().0 = children.last().copied();
    }
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn dialogs_keep_clear_of_the_macos_window_buttons_only_where_they_would_meet() -> anyhow::Result<()>
{
    // Where AppKit draws the window buttons, measured on macOS: x 20 to 74, y 25 to 41.
    let buttons = Bounds::from_corners(point(px(20.), px(25.)), point(px(74.), px(41.)));
    // The header corner around them, which a dialog keeps clear of on macOS.
    let corner = Bounds::from_corners(point(px(0.), px(0.)), point(px(80.), px(48.)));
    let long = "A long description line.\n".repeat(80);
    check_cache_window(async move |mut ui| {
        ui.update(|_, _, cx| cx.set_global(DialogLayout::default()));
        let dialogs = [
            ("Settings", Overlay::Settings),
            ("Help", Overlay::Help),
            ("Sign in", Overlay::SignIn { error: None }),
            (
                "Description",
                Overlay::Description {
                    title: None,
                    text: long.clone(),
                    links: Vec::new(),
                },
            ),
            (
                "Delete playlist",
                Overlay::DeletePlaylist { id: "PL1".into() },
            ),
        ];
        let sizes = [
            (432., 480.),
            (432., 900.),
            (615., 480.),
            (616., 560.),
            (935., 600.),
            (936., 600.),
            (1100., 640.),
            (1320., 480.),
            (1320., 860.),
        ];
        for (width, height) in sizes {
            ui.update(|_, win, _| win.resize(size(px(width), px(height))));
            ui.frame().await;
            for (name, dialog) in &dialogs {
                let mut placed = [None; 2];
                for (slot, inset) in placed.iter_mut().zip([0., 72.]) {
                    ui.update(|view, win, cx| {
                        cx.global_mut::<DialogLayout>().0 = None;
                        view.window_buttons = inset;
                        view.open_overlay(dialog.clone(), win, cx);
                        cx.notify();
                    });
                    ui.frame().await;
                    ui.frame().await;
                    *slot = ui.update(|view, win, cx| {
                        view.close_overlay(win, cx);
                        cx.global::<DialogLayout>().0
                    });
                    ui.frame().await;
                }
                let case = format!("{name} at {width}x{height}");
                let [Some(plain), Some(mac)] = placed else {
                    panic!("{case} was not drawn: {placed:?}");
                };
                assert!(
                    !mac.intersects(&buttons),
                    "{case} meets the window buttons: {mac:?}"
                );
                if !plain.intersects(&corner) {
                    assert_eq!(mac, plain, "{case} moved though it was clear of them");
                }
            }
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn confirmation_dialogs_fit_narrow_windows() -> anyhow::Result<()> {
    let buttons = Bounds::from_corners(point(px(20.), px(25.)), point(px(74.), px(41.)));
    let mut podcast = super::account::track("EP1");
    podcast.details.episode = Some(Box::new(crate::catalog::EpisodeContext {
        chapters: (0..40)
            .map(|index| crate::catalog::Chapter {
                title: format!("Chapter {index}"),
                start_seconds: index * 60,
            })
            .collect(),
        ..Default::default()
    }));
    check_cache_window(async move |mut ui| {
        ui.update(|_, _, cx| cx.set_global(DialogLayout::default()));
        let dialogs = [
            ("Chapters", Overlay::Chapters(Box::new(podcast.clone()))),
            (
                "No keyring",
                Overlay::NoKeyring(super::account::session("synthetic")),
            ),
            (
                "Delete playlist",
                Overlay::DeletePlaylist { id: "PL1".into() },
            ),
            (
                "Unsubscribe",
                Overlay::Unsubscribe(crate::catalog::Collection {
                    id: "UC1".into(),
                    title: "An artist whose name runs over several lines ".repeat(6),
                    subtitle: String::new(),
                    thumbnail: None,
                    details: Default::default(),
                }),
            ),
        ];
        for (width, height) in [(360., 480.), (432., 480.), (534., 600.), (1320., 860.)] {
            ui.update(|_, win, _| win.resize(size(px(width), px(height))));
            ui.frame().await;
            for ((name, dialog), inset) in dialogs
                .iter()
                .flat_map(|dialog| [(dialog, 0.), (dialog, 72.)])
            {
                let case = format!("{name} at {width}x{height} with a {inset} pt button inset");
                ui.update(|view, win, cx| {
                    cx.global_mut::<DialogLayout>().0 = None;
                    view.window_buttons = inset;
                    view.open_overlay(dialog.clone(), win, cx);
                    cx.notify();
                });
                ui.frame().await;
                ui.frame().await;
                let placed = ui.update(|_, _, cx| cx.global::<DialogLayout>().0);
                let Some(placed) = placed else {
                    panic!("{case} was not drawn");
                };
                let widest = match dialog {
                    Overlay::DeletePlaylist { .. } | Overlay::Unsubscribe(_) => px(688.),
                    _ => px(480.),
                };
                if matches!(dialog, Overlay::Chapters(_)) {
                    ui.update(|view, win, cx| view.close_overlay(win, cx));
                } else if widest > px(480.) {
                    // Cancel is the first of its two buttons.
                    ui.key("tab").await;
                    ui.key("enter").await;
                } else {
                    // Its dismiss action is the last 48 px row above the dialog's 28 px padding.
                    ui.click(
                        point(placed.center().x, placed.bottom() - px(28. + 24.)),
                        MouseButton::Left,
                    );
                }
                ui.frame().await;
                ui.update(|view, _, _| {
                    assert!(view.overlay.is_none(), "{case}: Cancel did not close it")
                });
                let window = Bounds::new(point(px(0.), px(0.)), size(px(width), px(height)));
                assert!(
                    placed.is_contained_within(&window),
                    "{case} runs off the window: {placed:?}"
                );
                assert!(
                    inset == 0. || !placed.intersects(&buttons),
                    "{case} meets the window buttons: {placed:?}"
                );
                if matches!(dialog, Overlay::DeletePlaylist { .. }) {
                    assert!(placed.size.width < px(340.), "{case} is {placed:?}");
                } else if px(width) >= widest + px(80.) {
                    assert_eq!(placed.size.width, widest, "{case}");
                }
            }
        }
    })
}

/// Every control stays reachable in the smallest window, below a long description and an error.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn the_playlist_form_fits_narrow_windows() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            cx.set_global(DialogLayout::default());
            view.account = Some(super::account::connection(super::account::session("form")));
            view.route = Route::Browse(crate::catalog::BrowseLink::new("VLPL1", "Mix"));
            view.page.editable = true;
            view.page.privacy = Some("PRIVATE".into());
            view.page.description = "A line of the description\n".repeat(20);
        });
        for (width, height) in [(360., 480.), (432., 480.), (1320., 860.)] {
            ui.update(|_, win, _| win.resize(size(px(width), px(height))));
            ui.frame().await;
            for error in [None, Some("YouTube rejected the change. ".repeat(4))] {
                let case = format!("The form at {width}x{height}, error {error:?}");
                ui.update(|view, win, cx| {
                    view.playlist_form(true, Vec::new(), win, cx);
                    view.error = error;
                });
                ui.frame().await;
                // Save is the last stop, or Cancel while there is no title.
                ui.key("shift-tab").await;
                ui.frame().await;
                ui.frame().await;
                let placed = ui.update(|view, win, cx| {
                    let placed = cx.global_mut::<DialogLayout>().0.take();
                    super::render::capture(win, &format!("form-{width}-{}", view.error.is_some()));
                    view.close_overlay(win, cx);
                    placed
                });
                let Some(placed) = placed else {
                    panic!("{case} was not drawn");
                };
                let window = Bounds::new(point(px(0.), px(0.)), size(px(width), px(height)));
                assert!(
                    placed.is_contained_within(&window),
                    "{case} runs off the window: {placed:?}"
                );
                if width > 600. {
                    assert_eq!(placed.size.width, px(480.), "{case}");
                }
            }
        }
    })
}

#[derive(Default)]
struct HomeChips {
    scroll: ScrollHandle,
    handles: Vec<FocusHandle>,
}
impl Global for HomeChips {}

pub(in crate::app) fn observe_home_chips(
    scroll: &ScrollHandle,
    handles: &[FocusHandle],
    cx: &mut App,
) {
    if cx.has_global::<HomeChips>() {
        cx.set_global(HomeChips {
            scroll: scroll.clone(),
            handles: handles.to_vec(),
        });
    }
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn home_carousel_shows_the_expected_whole_covers_at_each_width() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        for (width, expected) in [
            (706., 3),
            (800., 3),
            (904., 4),
            (936., 3),
            (1000., 3),
            (1150., 5),
            (1200., 5),
            (1364., 6),
            (1400., 6),
            (1578., 6),
            (1600., 6),
        ] {
            ui.update(|view, win, cx| {
                win.resize(size(px(width), px(650.)));
                view.sidebar_collapsed = false;
                view.route = Route::Home;
                view.page = page(12, false);
                view.page.shelves[0].layout = ShelfLayout::Cards;
                view.rebuild_rows();
                cx.notify();
            });
            ui.frame().await;
            ui.update(|view, win, _| {
                let page = view.page_layout(win);
                let list = view.detail_list.state.viewport_bounds();
                let carousel = &view.shelf_scroll[&0];
                let clip = list.right().min(carousel.bounds().right());
                let edge = px(page.card_width());
                let stride = edge + px(page.card_gap());
                let row = carousel.bounds_for_item(0).unwrap();
                let first =
                    row.left() + (row.size.width - (stride * 12. - px(page.card_gap()))) / 2.;
                let title = list.left() + px(page.inset);
                assert!(
                    (first - title).abs() < px(1.),
                    "first cover under the title at {width} px"
                );
                let whole = (0..12)
                    .take_while(|i| first + stride * *i as f32 + edge <= clip + px(0.5))
                    .count();
                assert_eq!(whole, expected, "whole covers at {width} px");
            });
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn mouse_reaches_the_last_home_mood() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let labels = [
            "Podcasts",
            "Sleep",
            "Relax",
            "Energize",
            "Workout",
            "Romance",
            "Sad",
            "Commute",
            "Feel good",
            "Party",
            "Focus",
        ];
        ui.update(|view, win, cx| {
            win.resize(size(px(900.), px(800.)));
            view.sidebar_collapsed = true;
            view.route = Route::Home;
            view.page = page(1, false);
            view.page.chips = labels
                .iter()
                .map(|label| BrowseChoice {
                    target: BrowseLink::new(format!("VLtest{label}"), *label),
                    label: (*label).into(),
                    selected: false,
                })
                .collect();
            view.rebuild_rows();
            cx.set_global(HomeChips::default());
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        let last = labels.len() - 1;
        let strip = ui.update(|_, _, cx| {
            let scroll = &cx.global::<HomeChips>().scroll;
            let strip = scroll.bounds();
            assert!(scroll.bounds_for_item(last).unwrap().left() > strip.right());
            strip
        });
        // Like the web's, the row has no arrows; a sideways swipe over it scrolls it.
        ui.hover(strip.center()).await;
        ui.dispatch([PlatformInput::Scroll(ScrollEvent {
            position: strip.center(),
            delta: ScrollDelta::Pixels(point(px(-2000.), px(0.))),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        })]);
        ui.frame().await;
        let focus = ui.update(|_, _, cx| {
            let scroll = &cx.global::<HomeChips>().scroll;
            let chip = scroll.bounds_for_item(last).unwrap() + scroll.offset();
            assert!(scroll.bounds().contains(&chip.center()));
            chip.center()
        });
        ui.hover(focus).await;
        ui.click(focus, MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(matches!(destination(view), Route::Browse(link) if link.title == "Focus"));
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn home_chips_sit_where_the_web_puts_them_at_each_width() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        // Measured on music.youtube.com: the chips' top below the 64px header.
        for (width, gap) in [
            (500., 38.),
            (700., 38.),
            (900., 38.),
            (1200., 46.),
            (1800., 54.),
        ] {
            ui.update(|view, win, cx| {
                win.resize(size(px(width), px(800.)));
                view.route = Route::Home;
                view.page = page(1, false);
                view.page.chips = ["Podcasts", "Relax"]
                    .iter()
                    .map(|label| BrowseChoice {
                        target: BrowseLink::new(format!("VLtest{label}"), *label),
                        label: (*label).into(),
                        selected: false,
                    })
                    .collect();
                view.rebuild_rows();
                cx.set_global(HomeChips::default());
                cx.notify();
            });
            ui.frame().await;
            ui.frame().await;
            ui.update(|_, _, cx| {
                let chip = cx.global::<HomeChips>().scroll.bounds_for_item(0).unwrap();
                assert_eq!(chip.top(), px(64. + gap), "chip top at {width} px");
            });
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_reveals_the_entire_chip_and_its_ring_without_spending_layout_space_on_it()
-> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        for width in [480., 700., 960.] {
            ui.update(|view, win, cx| {
                win.resize(size(px(width), px(560.)));
                view.sidebar_collapsed = true;
                view.route = Route::Home;
                view.page = page(1, false);
                view.page.chips = (0..12)
                    .map(|i| {
                        let label =
                            format!("{} {i}", ["Rock", "Acoustic covers", "Live sets"][i % 3]);
                        BrowseChoice {
                            target: BrowseLink::new(format!("VLtest{i}"), label.clone()),
                            label,
                            selected: false,
                        }
                    })
                    .collect();
                view.rebuild_rows();
                cx.set_global(HomeChips::default());
                cx.notify();
            });
            ui.frame().await;
            let resting = ui.update(|_, win, cx| {
                let chips = cx.global::<HomeChips>();
                let first = chips.handles[0].clone();
                let bounds: Vec<_> = (0..chips.handles.len())
                    .map(|i| chips.scroll.bounds_for_item(i).unwrap())
                    .collect();
                win.focus(&first, cx);
                bounds
            });
            for (index, stroke) in (1..12)
                .map(|i| (i, "tab"))
                .chain((0..11).rev().map(|i| (i, "shift-tab")))
            {
                key(ui.window, ui.cx, stroke).await;
                ui.update(|view, win, cx| {
                    let chips = cx.global::<HomeChips>();
                    assert!(chips.handles[index].is_focused(win));
                    for (i, expected) in resting.iter().enumerate() {
                        assert_eq!(
                            &chips.scroll.bounds_for_item(i).unwrap(),
                            expected,
                            "focus moved chip {i}"
                        );
                    }
                    let strip = chips.scroll.bounds();
                    let chip = chips.scroll.bounds_for_item(index).unwrap() + chips.scroll.offset();
                    // The focus ring reaches 4px outside the chip; the strip must not clip it.
                    let ring = px(4.);
                    assert!(
                        chip.left() - ring >= strip.left() - px(0.5)
                            && chip.right() + ring <= strip.right() + px(0.5),
                        "chip {index} at {width}: the ring of {chip:?} is clipped by {strip:?}"
                    );
                    // The label and its two 12px insets use the entire chip width.
                    let label: SharedString = view.page.chips[index].label.clone().into();
                    let run = TextRun {
                        len: label.len(),
                        font: font("Roboto"),
                        ..Default::default()
                    };
                    let text = win.text_system().shape_line(label, px(14.), &[run], None);
                    assert!(
                        (chip.size.width - text.width.ceil() - px(24.)).abs() <= px(1.),
                        "ring consumed layout space on chip {index}: {:?} vs {:?}",
                        chip.size.width,
                        text.width
                    );
                });
                if width == 960. && index == 11 {
                    ui.update(|_, win, _| win.resize(size(px(436.), px(560.))));
                    ui.frame().await;
                    ui.update(|_, win, cx| {
                        let chips = cx.global::<HomeChips>();
                        assert!(chips.handles[index].is_focused(win));
                        let item =
                            chips.scroll.bounds_for_item(index).unwrap() + chips.scroll.offset();
                        assert!(
                            item.right() + px(4.) <= chips.scroll.bounds().right() + px(0.5),
                            "Tiling the window hid the focused chip"
                        );
                        win.resize(size(px(width), px(560.)));
                    });
                    ui.frame().await;
                }
            }
            key(ui.window, ui.cx, "enter").await;
            ui.update(|view, _, _| {
                assert!(matches!(destination(view), Route::Browse(link) if link.id == "VLtest0"))
            });
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn playlist_find_shows_the_field_and_first_match_at_fractional_scale() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let header = crate::catalog::parse_page(
            &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"Playlist"}
            }},"contents":[]}),
            "Playlist",
        )
        .unwrap()
        .header;
        for width in [900., 1200.] {
            ui.update(|view, win, cx| {
                win.resize(size(px(width), px(650.)));
                view.account = None;
                view.route = Route::Browse(BrowseLink::new("VLtest", "Playlist"));
                view.page = page(80, false);
                view.page.header = header.clone();
                view.rebuild_rows();
                cx.notify();
            });
            ui.frame().await;
            ui.update(|view, _, cx| {
                view.detail_list.state.scroll_to(gpui::ListOffset {
                    item_ix: 32,
                    offset_in_item: px(10.),
                });
                cx.notify();
            });
            ui.frame().await;
            ui.update(|view, win, cx| {
                assert!(view.detail_list.state.logical_scroll_top().item_ix >= 30);
                view.open_collection_menu(view.page_collection().unwrap(), win, cx);
            });
            ui.frame().await;
            key(ui.window, ui.cx, "home").await;
            key(ui.window, ui.cx, "enter").await;
            ui.update(|view, _, _| {
                assert!(view.overlay.is_none());
                let top = view.detail_list.state.logical_scroll_top();
                assert_eq!(top.item_ix, 0, "at {width} px");
                assert_eq!(top.offset_in_item, px(0.), "at {width} px");
            });
            key(ui.window, ui.cx, "2").await;
            ui.update(|view, _, cx| {
                assert_eq!(view.playlist_find.as_ref().unwrap().text(cx), "2");
                view.detail_list.state.scroll_to(gpui::ListOffset {
                    item_ix: 10,
                    offset_in_item: px(12.),
                });
                cx.notify();
            });
            ui.frame().await;
            // Narrowing the query while scrolled down brings row 0 and the find bar back.
            key(ui.window, ui.cx, "0").await;
            ui.update(|view, _, cx| {
                assert_eq!(view.playlist_find.as_ref().unwrap().text(cx), "20");
                let top = view.detail_list.state.logical_scroll_top();
                assert_eq!(top.item_ix, 0, "narrowing while scrolled at {width} px");
                assert_eq!(top.offset_in_item, px(0.), "narrowing at {width} px");
            });
            ui.update(|_, window, _| window.resize(size(px(420.), px(252.))));
            ui.frame().await;
            let check_match = |view: &Music, window: &gpui::Window| {
                let list = &view.detail_list.state;
                let result = list.bounds_for_item(1).expect("first match");
                let viewport = list.viewport_bounds();
                assert!(
                    window.pixel_snap(result.top()) >= window.pixel_snap(viewport.top() + px(28.))
                        && window.pixel_snap(result.bottom())
                            <= window.pixel_snap(viewport.bottom()),
                    "first match below the find field: {result:?}, viewport {viewport:?}"
                );
            };
            ui.update(|view, window, cx| {
                check_match(view, window);
                view.detail_list
                    .state
                    .scroll_to(gpui::ListOffset::default());
                cx.notify();
            });
            ui.frame().await;
            ui.key("tab").await;
            ui.update(|view, window, _| check_match(view, window));
            key(ui.window, ui.cx, "escape").await;
        }
    })
}

#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn collection_columns_share_extra_width_and_scroll_from_either_side() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let header = crate::catalog::parse_page(
            &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Collection"}}},"contents":[]}),
            "Collection",
        ).unwrap().header;
        for (i, width) in [1160., 1260., 1370., 1470., 1590., 1690.]
            .into_iter()
            .enumerate()
        {
            let id = if i % 2 == 0 {
                "VLmatrix"
            } else {
                "MPREbmatrix"
            };
            let requested = size(px(width), px(760.));
            ui.update(|view, win, cx| {
                win.resize(requested);
                view.sidebar_collapsed = true;
                let mut collection = page(80, false);
                collection.header = header.clone();
                view.navigate_with_page(
                    Route::Browse(BrowseLink::new(id, "Collection")),
                    Some(collection),
                    cx,
                );
                match i % 3 {
                    0 => view.error = Some("Unable to load more songs".into()),
                    1 => view.sync.page_error = Some("More songs unavailable".into()),
                    _ => view.notice = Some("Saved to your library".into()),
                }
                cx.notify();
            });
            ui.frame().await;
            let (header, list, row, back) = ui.update(|view, win, _| {
                super::assert_viewport(win, requested);
                assert_eq!(view.collection_header_scroll.max_offset().y, px(0.));
                let list = view.detail_list.state.viewport_bounds();
                let back = point(list.left() + px(view.page_layout(win).inset + 20.), px(76.));
                (
                    view.collection_header_scroll.bounds(),
                    list,
                    view.detail_list.state.bounds_for_item(2).unwrap(),
                    back,
                )
            });
            // Mirror the outside of the header into the track column. Its 20px title gutter
            // allows a little overhang. Right-click on opposite sides of the expected row edge.
            let edge = list.right() - (header.left() - list.left());
            let sample = point(edge - px(20.), row.top() + px(6.));
            let mut idle = None;
            for inside in [false, true] {
                let position = point(edge + px(if inside { -20. } else { 20. }), sample.y);
                ui.hover(position).await;
                let background = ui.update(|_, win, _| {
                    region(win, "layout-row", sample.x, sample.y, px(3.), px(3.))
                });
                if let Some(idle) = idle.replace(background.clone()) {
                    assert_eq!(background, idle, "hover added a row background at {width}");
                }
                ui.click(position, MouseButton::Right);
                ui.update(|view, win, cx| {
                    assert_eq!(
                        matches!(view.overlay_kind(), Some(Overlay::Track { .. })),
                        inside,
                        "track column edge at {width}: {position:?}"
                    );
                    if inside {
                        view.close_overlay(win, cx);
                    }
                });
                ui.frame().await;
            }
            for x in [header.center().x, list.right() - px(20.)] {
                let before = ui.update(|view, _, _| view.detail_list.state.logical_scroll_top());
                ui.dispatch([PlatformInput::Scroll(ScrollEvent {
                    position: point(x, list.center().y),
                    delta: ScrollDelta::Pixels(point(px(0.), px(-180.))),
                    touch_phase: gpui::TouchPhase::Moved,
                    ..Default::default()
                })]);
                ui.frame().await;
                ui.update(|view, _, _| {
                    assert!(
                        view.detail_list.state.logical_scroll_top().item_ix > before.item_ix,
                        "wheel at {x:?}, width {width}"
                    )
                });
            }
            ui.update(|_, win, _| {
                // Beside the arrow, the first ink must be the feedback on the following line.
                let strip = region(
                    win,
                    "layout-feedback",
                    back.x + px(21.),
                    px(64.),
                    px(90.),
                    list.top() - px(64.),
                );
                let first = strip
                    .rows()
                    .position(|mut row| row.any(|p| p[0] > 145))
                    .expect("visible feedback text");
                assert!(
                    first as f32 >= 24. * win.scale_factor(),
                    "feedback crosses the Back row at {width}: y={first}"
                );
            });
            ui.click(back, MouseButton::Left);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(
                    matches!(view.route, Route::Explore),
                    "Back with feedback at {width}"
                )
            });
        }
    })
}

/// Where the player bar drew its time and artwork, recorded only while a test asks.
#[derive(Default)]
struct BarLayout {
    time: Option<gpui::Bounds<Pixels>>,
    art: Option<gpui::Bounds<Pixels>>,
}
impl Global for BarLayout {}

pub(in crate::app) fn observe_bar_time(controls: gpui::Div) -> gpui::Div {
    controls.on_children_prepainted(|children, _, cx| {
        if cx.has_global::<BarLayout>() {
            // Previous, Play, Next, then the time.
            cx.global_mut::<BarLayout>().time = children.get(3).copied();
        }
    })
}

pub(in crate::app) fn observe_bar_art(details: gpui::Div) -> gpui::Div {
    details.on_children_prepainted(|children, _, cx| {
        if cx.has_global::<BarLayout>() {
            cx.global_mut::<BarLayout>().art = children.first().copied();
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn an_hour_long_track_time_stays_clear_of_the_artwork() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let track: crate::catalog::Track = serde_json::from_value(serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "A mix title long enough to fill the middle of the player bar ".repeat(3),
            "artist": "Test",
            "duration": 5738,
        }))
        .unwrap();
        ui.update(|view, _, cx| {
            cx.set_global(BarLayout::default());
            view.library.queue.replace(vec![track], 0);
            view.position = 717.;
            cx.notify();
        });
        // The bar shows the time from 936 px, and folds its right controls below 1150 px.
        for width in [940., 1060., 1280.] {
            ui.update(|_, win, _| win.resize(size(px(width), px(700.))));
            ui.frame().await;
            ui.update(|_, _, cx| {
                let layout = cx.global::<BarLayout>();
                let (time, art) = (layout.time.unwrap(), layout.art.unwrap());
                assert!(
                    art.left() - time.right() >= px(15.),
                    "11:57 / 1:35:38 crowds the artwork at {width}: {time:?}, {art:?}"
                );
            });
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn hovering_a_cut_short_song_title_shows_all_of_it() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let title = "A song title long enough that the row has to cut it short, ".repeat(4);
        ui.update(|view, _, cx| {
            view.sidebar_collapsed = true;
            let mut playlist = page(8, false);
            playlist.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Playlist"}}},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            for item in &mut playlist.shelves[0].items {
                if let Some(track) = item.track_mut() {
                    track.title = title.clone();
                    // A self-titled song still has two separate tooltip targets.
                    track.artist = title.clone();
                }
            }
            view.navigate_with_page(
                Route::Browse(BrowseLink::new("VLPLtooltip", "Playlist")),
                Some(playlist),
                cx,
            );
            cx.notify();
        });
        for width in [1470., 360.] {
            ui.update(|_, win, cx| {
                cx.set_global(ShownHint::default());
                cx.set_global(PlacedHint::default());
                win.resize(size(px(width), px(760.)));
            });
            ui.frame().await;
            // The title sits above the byline in the row's text column, past the artwork.
            let position = ui.update(|view, win, _| {
                let row = view.detail_list.state.bounds_for_item(2).unwrap();
                point(
                    row.left() + super::row_left(view, win) + px(160.),
                    row.center().y - px(12.),
                )
            });
            ui.hover(position).await;
            ui.cx
                .background_executor()
                .timer(std::time::Duration::from_millis(800))
                .await;
            ui.frame().await;
            let shown = ui.cx.update(|cx| cx.global::<ShownHint>().0.clone());
            assert_eq!(shown.as_deref(), Some(title.as_str()));
            // Like the web, it hangs under the title instead of covering it at the pointer.
            let (anchor, hint) = ui.cx.update(|cx| cx.global::<PlacedHint>().0).unwrap();
            assert!(
                anchor.contains(&position),
                "{anchor:?} is the hovered title"
            );
            assert_eq!(hint.top(), anchor.bottom() + px(8.));
            assert!(
                hint.left() >= px(8.) && hint.right() <= px(width - 8.),
                "{width}: {hint:?}"
            );
            if width == 1470. {
                assert!((hint.center().x - anchor.center().x).abs() < px(1.));
            }
        }
    })
}

#[test]
#[ignore = "requires a native window"]
fn a_number_before_hebrew_or_arabic_is_drawn() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|_, window, _| {
            let style = window.text_style();
            let drawn = |text: &str| {
                let run = style.to_run(text.len());
                let line = window
                    .text_system()
                    .layout_line(text, px(16.), &[run], None);
                let glyphs = line.runs.iter().map(|run| run.glyphs.len()).sum::<usize>();
                (glyphs, f32::from(line.width))
            };
            for (number, rest) in [("2024", " שלום"), ("1:23", " مرحبا"), ("100%", "... שלום")]
            {
                let (number_glyphs, number_width) = drawn(number);
                let (rest_glyphs, rest_width) = drawn(rest);
                let (glyphs, width) = drawn(&format!("{number}{rest}"));
                assert_eq!(glyphs, number_glyphs + rest_glyphs, "{number}{rest}");
                assert!((width - number_width - rest_width).abs() < 1.);
            }
        });
    })
}

/// Chrome shows a title attribute in its element's direction, and the web's rows read left
/// to right, so "Lyrics" stays at the right end of a Hebrew title's tooltip as in its row.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_hebrew_titles_tooltip_reads_left_to_right_like_its_row() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let title = "שני משוגעים - עומר אדם - מילים - Lyrics";
        ui.update(|view, win, cx| {
            cx.set_global(ShownHint::default());
            win.resize(size(px(1470.), px(760.)));
            view.sidebar_collapsed = true;
            let mut playlist = page(8, false);
            for item in &mut playlist.shelves[0].items {
                if let Some(track) = item.track_mut() {
                    track.title = title.to_owned();
                }
            }
            view.navigate_with_page(
                Route::Browse(BrowseLink::new("VLPLrtltooltip", "Playlist")),
                Some(playlist),
                cx,
            );
            cx.notify();
        });
        ui.frame().await;
        let position = ui.update(|view, win, _| {
            let row = view.detail_list.state.bounds_for_item(2).unwrap();
            point(
                row.left() + super::row_left(view, win) + px(160.),
                row.center().y - px(12.),
            )
        });
        ui.hover(position).await;
        ui.cx
            .background_executor()
            .timer(std::time::Duration::from_millis(800))
            .await;
        ui.frame().await;
        let shown = ui.cx.update(|cx| cx.global::<ShownHint>().0.clone());
        assert_eq!(shown.as_deref(), Some(format!("\u{200E}{title}").as_str()));
    })
}

#[test]
#[ignore = "requires a native window"]
fn a_cut_title_fits_with_its_ellipsis() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|_, window, _| {
            let style = crate::app::right_to_left::sized_style(28., window);
            for title in [
                "Supercalifragilistic",
                "مرحبا بالعالم",
                "שלום漢字が foo\u{2069}",
            ] {
                for width in (120..320).map(|width| px(width as f32 / 2.)) {
                    let cut =
                        crate::app::right_to_left::end_with_ellipsis(title, &style, width, window);
                    let run = style.to_run(cut.len());
                    let line = window
                        .text_system()
                        .layout_line(&cut, px(28.), &[run], None);
                    assert!(line.width <= width, "{cut} is wider than {width:?}");
                }
            }
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn clicking_an_artist_credit_leaves_no_tooltip_on_the_artist_page() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let mut songs = page(1, false);
        let artist = BrowseLink::new("UCartist", "Synthetic artist");
        let track = songs.shelves[0].items[0]
            .track_mut()
            .expect("expected a song");
        track.details.credits.get_or_insert_default().artist =
            Box::new([crate::catalog::CreditRun::Link(artist.clone())]);
        ui.update(|view, window, cx| {
            cx.set_global(ShownHint::default());
            window.resize(size(px(1550.), px(925.)));
            view.account = None;
            view.navigate_with_page(Route::Recent, Some(songs.clone()), cx);
        });
        ui.frame().await;
        let credit = ui.update(|view, _, _| {
            let list = &view.detail_list.state;
            let row = list.bounds_for_item(list.item_count() - 1).unwrap();
            point(px(443.), row.center().y + px(12.))
        });
        ui.hover(credit).await;
        ui.click(credit, MouseButton::Left);
        ui.update(|view, _, cx| {
            assert!(destination(view) == &Route::Browse(artist));
            songs.shelves[0].title = "Top songs".into();
            super::navigation::reply(view, songs, cx);
        });
        ui.cx
            .background_executor()
            .timer(std::time::Duration::from_millis(800))
            .await;
        ui.frame().await;
        assert!(ui.cx.update(|cx| cx.global::<ShownHint>().0.is_none()));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn revealing_more_on_a_song_never_shows_the_artists_tooltip() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            cx.set_global(ShownHint::default());
            win.resize(size(px(1200.), px(750.)));
            view.account = None;
            view.library.liked = page(12, false).tracks().into();
            view.navigate(Route::Liked, cx);
        });
        ui.frame().await;
        // The artist line gives up this space when the row reveals its buttons.
        let tooltip = async |ui: &mut NativeWindow<'_>, x| {
            ui.hover(point(px(x), px(250.))).await;
            ui.cx
                .background_executor()
                .timer(std::time::Duration::from_millis(800))
                .await;
            ui.frame().await;
            ui.cx.update(|cx| cx.global_mut::<ShownHint>().0.take())
        };
        if let Some(label) = tooltip(&mut ui, 1002.).await {
            assert_eq!(label, "More options");
        }
        assert_eq!(
            tooltip(&mut ui, 1003.).await.as_deref(),
            Some("More options")
        );
    })
}

/// During the tooltip delay, resizing moves Repeat and clicking it changes the label.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn the_repeat_tooltip_follows_a_resize_and_a_quick_click() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(1280.), px(800.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            cx.notify();
        });
        ui.frame().await;
        let (repeat, away) = (
            point(px(1280. - 174.), px(800. - 36.)),
            point(px(640.), px(300.)),
        );
        let shown = async |ui: &mut NativeWindow<'_>| {
            ui.cx
                .background_executor()
                .timer(std::time::Duration::from_millis(800))
                .await;
            ui.frame().await;
            ui.cx.update(|cx| {
                let label = cx.global_mut::<ShownHint>().0.take();
                let (button, _) = cx
                    .global_mut::<PlacedHint>()
                    .0
                    .take()
                    .expect("Repeat tooltip");
                (label, button)
            })
        };
        ui.update(|_, _, cx| {
            cx.set_global(ShownHint::default());
            cx.set_global(PlacedHint::default());
        });
        ui.hover(repeat).await;
        ui.update(|_, win, _| win.resize(size(px(1268.), px(800.))));
        ui.frame().await;
        ui.hover(repeat).await;
        let (label, after_resize) = shown(&mut ui).await;
        assert_eq!(label.as_deref(), Some("Repeat off"));

        ui.hover(away).await;
        ui.frame().await;
        ui.hover(repeat).await;
        ui.click(repeat, MouseButton::Left);
        assert_eq!(ui.update(|view, _, _| view.library.repeat), Repeat::All);
        let (label, fresh) = shown(&mut ui).await;
        assert_eq!(label.as_deref(), Some("Repeat all"));
        assert_eq!(
            after_resize, fresh,
            "Both hints must point to the resized button"
        );
    })
}

/// The page's thumb travels the whole window, over the player bar. Where thumbs always
/// show, as on Linux, the seek bar's end must still seek instead of reaching the thumb.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn the_seek_bars_end_seeks_beside_the_page_scrollbar() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            view.route = Route::Browse(BrowseLink::new("VLPLseekend", "Playlist"));
            view.page = page(80, false);
            view.rebuild_rows();
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.measured_duration = Some((view.library.queue.current().unwrap().id.clone(), 100.));
            view.position = 10.;
            win.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        let end = ui.update(|view, _, _| {
            let seek = view.seek_bounds.get();
            point(seek.right() - px(4.), seek.center().y)
        });
        // The pointer passing over the page shows its thumb, which is when it could take the press.
        let width = ui.update(|_, win, _| win.viewport_size().width);
        ui.hover(point(width - px(4.), px(120.))).await;
        ui.hover(end).await;
        // The test window has no player to finish a seek, so check where the press aims it.
        ui.press(end).await;
        ui.update(|view, _, _| {
            let target = view.seek_drag_position();
            assert!(
                target.is_some_and(|seconds| seconds > 95.),
                "the seek bar's end aims at its end, not {target:?}"
            );
        });
        ui.release(end);
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_finger_drags_the_seek_bar_opens_menus_and_taps_right_after_a_fling() -> anyhow::Result<()> {
    use gpui::{TouchEvent, TouchId, TouchPhase};
    use std::time::Duration;

    let touch = |phase, position| {
        PlatformInput::Touch(TouchEvent {
            id: TouchId(0),
            phase,
            position,
            predicted_position: None,
            force: None,
        })
    };
    check_cache_window(async move |mut ui| {
        ui.update(|view, win, cx| {
            view.route = Route::Browse(BrowseLink::new("VLPLtouch", "Playlist"));
            view.page = page(80, false);
            view.rebuild_rows();
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.measured_duration = Some((view.library.queue.current().unwrap().id.clone(), 100.));
            view.position = 10.;
            win.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;

        let (start, middle) = ui.update(|view, _, _| {
            let seek = view.seek_bounds.get();
            (point(seek.left() + px(20.), seek.center().y), seek.center())
        });
        ui.dispatch([touch(TouchPhase::Started, start)]);
        ui.dispatch([touch(TouchPhase::Moved, middle)]);
        ui.frame().await;
        ui.update(|view, _, _| {
            let target = view.seek_drag_position();
            assert!(
                target.is_some_and(|seconds| (49. ..51.).contains(&seconds)),
                "the seek bar follows the finger, not {target:?}"
            );
        });
        ui.dispatch([touch(TouchPhase::Ended, middle)]);
        ui.frame().await;
        ui.update(|view, _, _| assert!(view.seek_drag_position().is_none()));

        let song = ui.update(|view, _, _| {
            let list = view.detail_list.state.viewport_bounds();
            point(list.center().x, list.bottom() - px(120.))
        });
        let top = ui.update(|view, _, _| super::page_top(view));
        ui.dispatch([
            touch(TouchPhase::Started, song),
            touch(TouchPhase::Moved, song + point(px(0.), px(60.))),
        ]);
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(5))
            .await;
        ui.dispatch([
            touch(TouchPhase::Moved, song + point(px(0.), px(110.))),
            touch(TouchPhase::Ended, song + point(px(0.), px(110.))),
        ]);
        ui.frame().await;
        ui.update(|view, _, _| assert_eq!(super::page_top(view), top));

        ui.dispatch([touch(TouchPhase::Started, song)]);
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(600))
            .await;
        ui.dispatch([touch(TouchPhase::Ended, song)]);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(
                matches!(view.overlay_kind(), Some(Overlay::Track { .. })),
                "a finger held on a song opens its menu, even right after a fling to the top"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn escape_cancels_a_seek_and_the_next_drag_seeks_on_release() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let (player, commands) = crate::player::record_mpv_commands();
        ui.update(|view, win, cx| {
            super::isolate_playback(view);
            view.player = Some(player);
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.measured_duration = Some((view.library.queue.current().unwrap().id.clone(), 100.));
            view.position = 25.;
            view.player_open = true;
            win.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        let (start, target) = ui.update(|view, _, _| {
            let bounds = view.seek_bounds.get();
            let at = |fraction| {
                point(
                    bounds.left() + bounds.size.width * fraction,
                    bounds.center().y,
                )
            };
            (at(0.25), at(0.75))
        });
        ui.hover(start).await;
        ui.press(start).await;
        ui.drag_to(target).await;
        ui.key("escape").await;
        ui.release(target);
        ui.update(|view, _, _| {
            assert_eq!(view.playback_position(), 25.);
            assert!(view.player_open, "Escape should cancel the drag first");
        });
        assert!(commands().is_empty(), "a canceled drag must not seek");

        ui.hover(start).await;
        ui.press(start).await;
        ui.drag_to(target).await;
        ui.update(|view, _, _| {
            assert_eq!(view.seek_drag_position(), Some(75.));
            assert_eq!(view.playback_position(), 25.);
        });
        assert!(commands().is_empty(), "dragging only previews the seek");
        ui.release(target);
        ui.update(|view, _, _| {
            assert_eq!(view.playback_position(), 75.);
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn clicking_the_dialog_backdrop_leaves_the_playlist_in_place() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let (list, edge) = ui.update(|view, window, cx| {
            view.route = Route::Browse(BrowseLink::new("VLPLscroll", "Playlist"));
            view.page = page(80, false);
            view.rebuild_rows();
            view.open_overlay(Overlay::Help, window, cx);
            let size = window.viewport_size();
            (
                view.detail_list.state.clone(),
                point(size.width - px(4.), size.height - px(80.)),
            )
        });
        ui.frame().await;
        ui.hover(edge).await;
        ui.click(edge, MouseButton::Left);
        ui.frame().await;
        assert_eq!(list.scroll_px_offset_for_scrollbar().y, px(0.));
        ui.update(|view, _, _| assert!(view.overlay.is_none()));

        if crate::app::scrolling::scrollbars_always_shown() {
            ui.hover(edge).await;
            ui.click(edge, MouseButton::Left);
            ui.frame().await;
            assert!(list.scroll_px_offset_for_scrollbar().y < px(0.));
        }
    })
}

/// The phone-width player bar has no seek bar, so the page scrollbar keeps the strip a wider
/// window's seek bar took.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn the_page_scrollbar_pages_where_a_wider_windows_seek_bar_was() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            view.route = Route::Browse(BrowseLink::new("VLPLseekgone", "Playlist"));
            view.page = page(80, false);
            view.rebuild_rows();
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.active_id = Some(1);
            win.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        let (strip, height) = ui.update(|view, win, _| {
            (
                view.seek_bounds.get().center().y,
                win.viewport_size().height,
            )
        });
        ui.update(|_, win, _| win.resize(size(px(500.), height)));
        ui.frame().await;
        let page = ui.update(|view, _, _| view.scroll_areas.page.clone().unwrap());
        let scrolled = || match &page {
            crate::app::Scroller::List(list) => -list.scroll_px_offset_for_scrollbar().y,
            crate::app::Scroller::Div(handle) | crate::app::Scroller::Stacked(handle, _) => {
                -handle.offset().y
            }
        };
        let edge = ui.update(|_, win, _| win.viewport_size().width - px(4.));
        ui.hover(point(edge, px(120.))).await;
        let before = scrolled();
        let press = point(edge, strip);
        ui.hover(press).await;
        ui.press(press).await;
        ui.release(press);
        ui.frame().await;
        assert!(
            scrolled() > before,
            "a press low on the scrollbar's track pages down, from {before:?} at {press:?}"
        );
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn song_menu_tracks_the_player_bar_and_stays_usable_when_it_folds() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(1280.), px(800.)));
            view.account = None;
            view.library.queue.replace(page(2, false).tracks(), 0);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            cx.notify();
        });
        ui.frame().await;
        let more = ui.update(|view, _, _| {
            let ratings = view.rating_bounds.get();
            point(ratings.right() + px(34.), ratings.center().y)
        });
        ui.click(more, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, window, _| {
            assert!(matches!(view.overlay_kind(), Some(Overlay::Track { .. })));
            window.resize(size(px(1600.), px(960.)));
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|view, window, _| {
            let menu = view.menu_scroll.bounds();
            let ratings = view.rating_bounds.get();
            // GPUI rounds anchored offsets to whole logical pixels.
            assert!((menu.bottom() - (ratings.top() - px(8.))).abs() < px(1.));
            assert!((menu.left() - (ratings.right() + px(16.))).abs() < px(1.));
            window.resize(size(px(480.), px(480.)));
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|view, _, _| {
            let menu = view.menu_scroll.bounds();
            assert!(menu.size.height >= px(300.) && menu.bottom() <= px(480.));
        });
        ui.key("end").await;
        // Stats for nerds is the last item, below Sleep timer, Report and Share.
        for _ in 0..3 {
            ui.key("up").await;
        }
        ui.key("enter").await;
        ui.update(|view, _, cx| {
            let Some(Overlay::Share(share)) = view.overlay_kind() else {
                panic!("Share should open for the original song");
            };
            assert_eq!(
                share.link.read(cx).value(),
                "https://music.youtube.com/watch?v=00000000000"
            );
        });
    })
}

/// Below 1150 wide the bar folds volume, repeat and shuffle behind one button, named as on the web.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn the_narrow_player_bars_controls_button_names_itself() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            cx.set_global(ShownHint::default());
            win.resize(size(px(1000.), px(700.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            cx.notify();
        });
        ui.frame().await;
        // Right of it: the bar's 16px edge, the player page toggle, the mini player's button and the gaps.
        ui.hover(point(px(1000. - 122.), px(700. - 36.))).await;
        ui.cx
            .background_executor()
            .timer(std::time::Duration::from_millis(800))
            .await;
        ui.frame().await;
        let shown = ui.cx.update(|cx| cx.global::<ShownHint>().0.clone());
        assert_eq!(shown.as_deref(), Some("More player controls"));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn expanded_controls_leave_shuffle_and_the_song_menu_clickable() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(936.), px(700.)));
            let mut tracks = page(4, false).tracks();
            tracks[0].title = "A long title that leaves no extra space beside the song menu".into();
            view.library.queue.replace(tracks, 0);
            cx.notify();
        });
        ui.frame().await;
        let more = point(px(810.), px(664.));
        ui.click(more, MouseButton::Left);
        ui.frame().await;
        ui.click(more, MouseButton::Left);
        ui.frame().await;
        let menu = ui.update(|view, _, _| {
            assert!(view.library.queue.shuffled);
            let ratings = view.rating_bounds.get();
            point(ratings.right() + px(34.), ratings.center().y)
        });
        ui.hover(menu).await;
        ui.press(menu).await;
        ui.release(menu);
        ui.frame().await;
        ui.update(|view, _, _| assert!(matches!(view.overlay_kind(), Some(Overlay::Track { .. }))));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn escape_and_dialogs_stop_a_volume_drag_at_the_last_applied_level() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            view.library.queue.replace(page(4, false).tracks(), 0);
            view.library.volume = 20.;
            view.player_open = true;
            win.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        let slider = ui.update(|view, _, _| view.volume_bounds.get());
        let end = point(slider.right(), slider.center().y);
        for key in ["escape", "?"] {
            ui.hover(slider.center()).await;
            ui.press(slider.center()).await;
            ui.key(key).await;
            ui.drag_to(end).await;
            ui.release(end);
            ui.update(|view, _, _| {
                assert_eq!(view.library.effective_volume(), 50.);
                assert!(view.player_open);
                if key == "?" {
                    assert!(matches!(view.overlay_kind(), Some(Overlay::Help)));
                }
            });
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn resizing_during_a_volume_drag_keeps_the_last_level() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(1400.), px(750.)));
            view.library.queue.replace(page(4, false).tracks(), 0);
            view.library.volume = 20.;
            cx.notify();
        });
        ui.frame().await;
        let center = ui.update(|view, _, _| view.volume_bounds.get().center());
        ui.hover(center).await;
        ui.press(center).await;
        ui.update(|view, win, _| {
            assert_eq!(view.library.effective_volume(), 50.);
            win.resize(size(px(1200.), px(750.)));
        });
        ui.frame().await;
        let release = center - point(px(0.), px(3.));
        ui.drag_to(release).await;
        ui.release(release);
        ui.update(|view, _, _| assert_eq!(view.library.effective_volume(), 50.));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn dragging_volume_across_the_seek_bar_keeps_the_controls_open() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(936.), px(700.)));
            view.library.queue.replace(page(4, false).tracks(), 0);
            cx.notify();
        });
        ui.frame().await;
        ui.click(point(px(810.), px(664.)), MouseButton::Left);
        ui.frame().await;
        let (volume, seek) = ui.update(|view, _, _| {
            (
                view.volume_bounds.get().center(),
                view.seek_bounds.get().center(),
            )
        });
        ui.hover(volume).await;
        ui.press(volume).await;
        ui.drag_to(seek).await;
        ui.release(seek);
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert_eq!(view.library.effective_volume(), 0.);
            assert!(view.player_bar.read(cx).controls_expanded);
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_returns_to_more_player_controls_after_escape() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(1000.), px(700.)));
            view.library.queue.replace(page(4, false).tracks(), 0);
            cx.notify();
        });
        ui.frame().await;
        ui.click(point(px(874.), px(664.)), MouseButton::Left);
        ui.frame().await;
        ui.key("escape").await;
        let more = ui.update(|_, window, cx| window.focused(cx).unwrap());
        ui.key("shift-tab").await;
        ui.key("tab").await;
        ui.update(|_, window, cx| assert_eq!(window.focused(cx), Some(more)));
        ui.key("enter").await;
        ui.update(|view, _, cx| assert!(view.player_bar.read(cx).controls_expanded));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn folded_controls_still_refresh_next_when_repeat_all_changes() -> anyhow::Result<()> {
    use crate::media_controls::Event;

    check_cache_window(async |mut ui| {
        let (player, _requests) = crate::player::record_play_requests();
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.player = Some(player);
            view.library.autoplay = false;
            view.library.queue.replace(page(2, false).tracks(), 1);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|_, window, _| window.resize(size(px(1000.), px(700.))));
        ui.frame().await;
        ui.frame().await;
        let folded = ui.update(|view, _, cx| view.player_bar.read(cx).renders);
        ui.update(|view, _, cx| {
            view.desktop_event(Event::Volume(72.), cx);
            view.desktop_event(Event::LoopStatus(Repeat::One), cx);
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert_eq!(view.library.volume, 72.);
            assert_eq!(view.library.repeat, Repeat::One);
            assert_eq!(view.player_bar.read(cx).renders, folded);
        });

        ui.update(|view, _, cx| view.desktop_event(Event::LoopStatus(Repeat::All), cx));
        ui.frame().await;
        ui.click(point(px(137.), px(664.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| assert_eq!(view.library.queue.index, Some(0), "Next must wrap"));

        ui.click(point(px(878.), px(664.)), MouseButton::Left);
        ui.frame().await;
        let opened = ui.update(|view, _, cx| {
            assert!(view.player_bar.read(cx).controls_expanded);
            view.desktop_event(Event::Volume(25.), cx);
            view.player_bar.read(cx).renders
        });
        ui.frame().await;
        ui.update(|view, _, cx| assert!(view.player_bar.read(cx).renders > opened));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_quick_click_on_more_player_controls_shows_no_late_tooltip() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            cx.set_global(ShownHint::default());
            win.resize(size(px(1000.), px(700.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            cx.notify();
        });
        ui.frame().await;
        let more = point(px(1000. - 122.), px(700. - 36.));
        ui.hover(more).await;
        ui.click(more, MouseButton::Left);
        ui.frame().await;
        assert!(ui.update(|view, _, cx| view.player_bar.read(cx).controls_expanded));
        ui.cx
            .background_executor()
            .timer(std::time::Duration::from_millis(800))
            .await;
        ui.frame().await;
        let shown = ui.cx.update(|cx| cx.global::<ShownHint>().0.clone());
        assert_eq!(shown, None);
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn player_bar_hover_clears_across_breakpoints_and_escape() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            super::isolate_playback(view);
            win.resize(size(px(1200.), px(700.)));
            view.library.queue.replace(page(2, false).tracks(), 0);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            cx.notify();
        });
        ui.frame().await;

        // Hover the seek bar at desktop width, then shrink below 616px (mobile bar).
        ui.hover(point(px(600.), px(700. - 72.))).await;
        ui.frame().await;
        assert!(
            ui.update(|view, _, cx| view.player_bar.read(cx).has_seek_hover()),
            "seek hover must activate at desktop width"
        );
        ui.update(|_, win, _| win.resize(size(px(500.), px(700.))));
        ui.frame().await;
        assert!(
            ui.update(|view, _, cx| !view.player_bar.read(cx).has_seek_hover()),
            "seek hover must clear when the desktop bar unmounts below 616px"
        );

        // Hover volume at desktop width, then shrink below COMPACT_BELOW (1150px).
        ui.update(|_, win, _| win.resize(size(px(1200.), px(700.))));
        ui.frame().await;
        let vol = ui.update(|view, _, _| view.volume_bounds.get());
        ui.hover(vol.center()).await;
        ui.frame().await;
        assert!(
            ui.update(|view, _, cx| view.player_bar.read(cx).volume_hovered),
            "volume hover must activate at desktop width"
        );
        ui.update(|_, win, _| win.resize(size(px(1000.), px(700.))));
        ui.frame().await;
        assert!(
            ui.update(|view, _, cx| !view.player_bar.read(cx).volume_hovered),
            "volume hover must clear when controls fold below 1150px"
        );
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn chaptered_episode_seek_hover_shows_clamped_chapter_preview() -> anyhow::Result<()> {
    use crate::app::VideoCoverSlot;
    use crate::catalog::{Chapter, EpisodeContext};

    check_cache_window(async |mut ui| {
        let mut tracks = page(2, false).tracks();
        tracks[0].duration = Some(1800);
        tracks[1].duration = Some(1800);
        tracks[1].details.episode = Some(Box::new(EpisodeContext {
            chapters: vec![
                Chapter {
                    title: "Opening remarks".into(),
                    start_seconds: 0,
                },
                Chapter {
                    title: "A very long chapter title about building native desktop players".into(),
                    start_seconds: 600,
                },
                Chapter {
                    title: "Wrap up".into(),
                    start_seconds: 1200,
                },
            ],
            ..Default::default()
        }));

        ui.update(|view, win, cx| {
            super::isolate_playback(view);
            win.resize(size(px(1200.), px(700.)));
            view.library.queue.replace(tracks, 0);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            cx.notify();
        });
        ui.frame().await;
        let seek = ui.update(|view, _, _| view.seek_bounds.get());

        // Plain song renders the single-line time pill.
        ui.hover(seek.center()).await;
        ui.frame().await;
        let plain = ui
            .update(|view, _, _| {
                view.player_page.video_cover_slots[VideoCoverSlot::SeekPreview as usize].get()
            })
            .expect("plain song seek preview bounds");

        // Chaptered episode renders a taller two-line chapter+time pill clamped inside the window.
        ui.update(|view, _, cx| {
            view.library.queue.select(1);
            cx.notify();
        });
        ui.frame().await;
        ui.hover(point(seek.left() + px(4.), seek.center().y)).await;
        ui.frame().await;
        let left_pill = ui
            .update(|view, _, _| {
                view.player_page.video_cover_slots[VideoCoverSlot::SeekPreview as usize].get()
            })
            .expect("chapter preview at left edge");
        assert!(
            left_pill.size.height > plain.size.height + px(8.),
            "chapter preview ({:?}) must be taller than plain time pill ({:?})",
            left_pill.size,
            plain.size
        );
        assert!(
            left_pill.left() >= px(0.),
            "chapter preview at left edge must stay inside the viewport: {left_pill:?}"
        );

        ui.hover(point(seek.right() - px(4.), seek.center().y))
            .await;
        ui.frame().await;
        let right_pill = ui
            .update(|view, _, _| {
                view.player_page.video_cover_slots[VideoCoverSlot::SeekPreview as usize].get()
            })
            .expect("chapter preview at right edge");
        assert!(
            right_pill.right() <= px(1200.),
            "chapter preview at right edge must stay inside the viewport: {right_pill:?}"
        );
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn caption_track_chooser_selects_and_remembers_language() -> anyhow::Result<()> {
    use crate::player::{CaptionPreference, CaptionTrack, PlayerEvent};

    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            super::isolate_playback(view);
            win.resize(size(px(1200.), px(700.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.library.video = true;
            view.library.captions = false;
            view.active_id = Some(1);
            view.captions_track = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.player_event(
                PlayerEvent::CaptionTracks {
                    track_id: 1,
                    tracks: vec![
                        CaptionTrack {
                            language: "en".into(),
                            label: "English".into(),
                            auto: false,
                        },
                        CaptionTrack {
                            language: "ja".into(),
                            label: "Japanese".into(),
                            auto: false,
                        },
                    ],
                    active: Some(0),
                },
                cx,
            );
            assert!(view.has_caption_choices());
            view.open_overlay(Overlay::CaptionTracks, win, cx);
        });
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(view.overlay_kind(), Some(Overlay::CaptionTracks)));
        });
        let expected = CaptionPreference {
            language: "ja".into(),
            auto: false,
        };
        ui.update(|view, win, cx| {
            view.close_overlay(win, cx);
            view.set_caption_language(Some(expected.clone()), Some("Japanese"), cx);
        });
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(view.library.caption_language.as_ref(), Some(&expected));
            assert!(view.library.captions);
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn captions_toggle_directly_from_compact_and_full_player_bars() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, _| {
            super::isolate_playback(view);
            let mut tracks = page(1, false).tracks();
            tracks[0].details.wide_thumbnail = true;
            view.library.queue.replace(tracks, 0);
            view.library.video = true;
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.active_id = Some(1);
            view.captions_track = Some(1);
        });
        for (width, right, bottom) in [
            (935., 126., 32.),
            (936., 174., 36.),
            (1149., 174., 36.),
            (1150., 218., 36.),
            (615., 126., 32.),
            (360., 126., 32.),
        ] {
            ui.update(|view, win, cx| {
                win.resize(size(px(width), px(700.)));
                view.library.captions = false;
                cx.notify();
            });
            ui.frame().await;
            let captions = point(px(width - right), px(700. - bottom));
            ui.hover(captions).await;
            ui.click(captions, MouseButton::Left);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(view.library.captions, "Captions not toggled at {width}px");
                assert!(!view.player_open);
            });
        }

        ui.key("q").await;
        // From the timeline, Shift+Tab visits More, then Captions.
        let seek = ui.update(|view, _, _| view.seek_bounds.get().center());
        ui.click(seek, MouseButton::Left);
        ui.frame().await;
        ui.key("shift-tab").await;
        ui.key("shift-tab").await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(view.player_open);
            assert!(!view.library.captions, "Enter should hide captions");
        });
        ui.click(point(px(40.), px(656.)), MouseButton::Left);
        ui.frame().await;
        ui.click(point(px(234.), px(32.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert!(view.library.captions, "Captions above Up next");
            assert!(view.player_page.sheet_open);
            view.player_event(
                crate::player::PlayerEvent::CaptionsFailed { track_id: 1 },
                cx,
            );
            assert!(
                view.toast
                    .as_ref()
                    .is_some_and(|toast| toast.action.is_some())
            );
            assert!(
                view.library.captions,
                "A download error must keep the CC preference"
            );
        });
        ui.click(point(px(234.), px(32.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(!view.library.captions);
            assert!(view.toast.is_none(), "Turning CC off must retire Retry");
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn account_edits_confirm_with_a_toast_without_moving_a_stacked_header() -> anyhow::Result<()> {
    use crate::account::{Command, Effect, Event};

    check_cache_window(async |mut ui| {
        let (commands, pending) = async_channel::unbounded();
        ui.update(|view, win, cx| {
            win.resize(size(px(1470.), px(760.)));
            view.sidebar_collapsed = true;
            view.account_commands = commands;
            let mut album = page(40, false);
            album.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Album"}}},"contents":[]}),
                "Album",
            )
            .unwrap()
            .header;
            view.navigate_with_page(
                Route::Browse(BrowseLink::new("MPREbstacked", "Album")),
                Some(album),
                cx,
            );
            cx.notify();
        });
        ui.frame().await;
        let layout = |view: &Music| {
            (
                view.collection_header_scroll.bounds(),
                view.detail_list.state.viewport_bounds(),
            )
        };
        let before = ui.update(|view, _, _| layout(view));
        let edits: [fn(&mut Music, &mut gpui::Context<Music>); 4] = [
            |view, cx| {
                let track = view.page.tracks()[0].clone();
                view.toggle_like(&track, cx);
            },
            |view, cx| {
                let selected = view.page_collection().unwrap();
                view.save_collection(selected.clone(), cx);
                view.save_collection(selected, cx);
            },
            |view, cx| view.save_collection(view.page_collection().unwrap(), cx),
            |view, cx| {
                let artist = crate::catalog::Collection {
                    id: "UCsubscribe".into(),
                    title: "Artist".into(),
                    subtitle: String::new(),
                    thumbnail: None,
                    details: Default::default(),
                };
                view.save_collection(artist, cx);
            },
        ];
        // Subscribing is confirmed by the Subscribed button, not a library toast.
        for (edit, toast) in edits.into_iter().zip([
            None,
            Some("Saved to library"),
            Some("Removed from library"),
            None,
        ]) {
            ui.update(|view, _, _| view.toast = None);
            ui.update(|view, _, cx| edit(view, cx));
            ui.frame().await;
            ui.update(|view, win, cx| {
                assert_eq!(view.notice, None, "a pending edit shows no lasting message");
                assert_eq!(layout(view), before);
                let Ok(Command::Apply { session, mutation }) = pending.try_recv() else {
                    panic!("Expected the edit to reach the account")
                };
                view.account_event(
                    Event::Applied {
                        session,
                        mutation,
                        result: Ok(Effect::Changed),
                        session_rejected: false,
                    },
                    Some(win),
                    cx,
                );
            });
            ui.frame().await;
            ui.update(|view, _, _| {
                assert_eq!(
                    view.notice, None,
                    "a confirmed edit shows no lasting message"
                );
                assert_eq!(layout(view), before);
                assert_eq!(view.toast.as_ref().map(|toast| toast.text.as_ref()), toast);
                assert!(
                    pending.is_empty(),
                    "repeated clicks before confirmation must submit just one edit"
                );
            });
        }

        let bookmark = point(px(286.), px(210.));
        ui.click(bookmark, MouseButton::Left);
        ui.update(|view, window, cx| {
            let Ok(Command::Apply { session, mutation }) = pending.try_recv() else {
                panic!("Expected a library save")
            };
            view.account_event(
                Event::Applied {
                    session,
                    mutation,
                    result: Err("Could not save this album".into()),
                    session_rejected: false,
                },
                Some(window),
                cx,
            );
        });
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(layout(view), before);
            assert_eq!(
                view.toast.as_ref().map(|toast| toast.text.as_ref()),
                Some("Could not save this album")
            );
        });
        ui.click(bookmark, MouseButton::Left);
        let Ok(Command::Apply { mutation, .. }) = pending.try_recv() else {
            panic!("Retry moved away from the pointer")
        };
        assert!(matches!(
            *mutation,
            crate::account::Mutation::CollectionLibrary { save: true, .. }
        ));
        ui.update(|view, _, _| assert!(view.toast.is_none()));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn shuffling_the_queue_confirms_with_a_toast_without_moving_the_page() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(1280.), px(760.)));
            view.route = Route::Home;
            view.page = page(8, false);
            view.rebuild_rows();
            let tracks = page(8, false).tracks();
            view.library.queue.replace(tracks, 0);
            cx.notify();
        });
        ui.frame().await;
        let rows = |view: &Music| view.detail_list.state.viewport_bounds();
        let before = ui.update(|view, _, _| rows(view));
        ui.update(|view, _, cx| view.shuffle_queue(cx));
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.notice, None,
                "shuffling leaves no lasting page message"
            );
            assert_eq!(rows(view), before);
            assert_eq!(
                view.toast.as_ref().map(|toast| toast.text.as_ref()),
                Some("Upcoming songs shuffled")
            );
        });
    })
}

fn region(
    win: &Window,
    name: &str,
    x: Pixels,
    y: Pixels,
    w: Pixels,
    h: Pixels,
) -> image::RgbaImage {
    let image = capture(win, name);
    let device = |n: Pixels| (f32::from(n) * win.scale_factor()).round() as u32;
    image::imageops::crop_imm(&image, device(x), device(y), device(w), device(h)).to_image()
}

#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn player_error_does_not_paint_over_the_side_panel() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(1320.), px(860.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.player_open = true;
            view.error = Some(
                "Could not reach YouTube Music. Check your connection and try again.: \
                 error sending request: client error (Connect): dns error: failed to look up \
                 address information: Temporary failure in name resolution"
                    .into(),
            );
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, win, _| {
            let queue = view.player_page.queue_bounds.get();
            assert!(!queue.is_empty());
            let edge = f32::from(queue.left()) * win.scale_factor();
            let image = capture(win, "player-error");
            let message = error_text(&image);
            assert!(!message.is_empty(), "the error must remain visible");
            assert!(message.iter().all(|&(x, _)| (x as f32) < edge));
        });
    })
}

fn error_text(image: &image::RgbaImage) -> Vec<(u32, u32)> {
    image
        .enumerate_pixels()
        .filter(|(_, _, pixel)| {
            let [r, g, b, _] = pixel.0;
            r > 180 && g > 100 && r.saturating_sub(g) > 60 && g.abs_diff(b) < 20
        })
        .map(|(x, y, _)| (x, y))
        .collect()
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn cached_music_keeps_its_place_when_a_refresh_fails_offline() -> anyhow::Result<()> {
    use super::navigation::{deliver_page, take_page_request};

    check_cache_window(async |mut ui| {
        let shelf_top = ui.update(|view, _, cx| {
            let top = view.shelf_scroll[&0].bounds().top();
            view.revalidate_page(cx);
            let refresh = take_page_request(view);
            deliver_page(view, refresh, Err("Connection refused".into()), cx);
            top
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert_eq!(view.shelf_scroll[&0].bounds().top(), shelf_top);
            view.error = Some("Could not save this playlist".into());
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert!(
                view.shelf_scroll[&0].bounds().top() > shelf_top,
                "A failed action still needs its own message"
            );
            view.back_online(cx);
            take_page_request(view);
        });
    })
}

#[test]
#[ignore = "requires a native window with an isolated playlist and player"]
fn offline_playback_details_do_not_shift_playlist_rows() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let (player, _requests) = crate::player::record_play_requests();
        ui.update(|view, _, cx| {
            view.account = None;
            view.clear_account_state(cx);
            super::isolate_playback(view);
            view.player = Some(player);
            view.network = crate::app::window::Network::Offline(std::time::Instant::now());
            view.route = Route::Browse(BrowseLink::new("VLPLtest", "Playlist"));
            view.page = super::sync::playlist(8, false, "8 songs");
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        let next_row = |view: &Music| view.detail_list.state.bounds_for_item(2).unwrap().top();
        let top = ui.update(|view, _, cx| {
            let top = next_row(view);
            view.play_item(1, cx);
            let job = view.playback_jobs.captured().try_recv().unwrap();
            view.playback_result(
                job.watch_result(Err(anyhow::anyhow!("Connection refused"))),
                cx,
            );
            view.toggle_player_page(cx);
            top
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert_eq!(next_row(view), top);
            view.notice = Some("Loading more queued songs".into());
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, _, _| assert!(next_row(view) > top, "Keep other notices visible"));
    })
}

/// At 360 × 480 the prompt has just 72 px of height. It must still have a
/// reachable Sign in button, even after opening Up next and returning to the song.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_guest_can_sign_in_from_the_smallest_player() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let (commands, pending) = async_channel::unbounded();
        ui.update(|view, win, cx| {
            win.resize(size(px(360.), px(480.)));
            super::isolate_playback(view);
            view.account = None;
            view.account_commands = commands;
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.active_id = Some(1);
            view.player_open = true;
            view.player_event(
                crate::player::PlayerEvent::AgeRestricted { track_id: 1 },
                cx,
            );
        });
        ui.frame().await;
        ui.click(point(px(40.), px(436.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| assert!(view.player_page.sheet_open));
        ui.click(point(px(40.), px(32.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| assert!(!view.player_page.sheet_open));
        ui.click(point(px(180.), px(108.)), MouseButton::Left);
        ui.frame().await;
        assert!(matches!(
            pending.try_recv(),
            Ok(crate::account::Command::Connect(_))
        ));
    })
}

/// The full-window player page hides the player bar and the page under it, so it has to
/// show why playback stopped itself, over the art and in the raised sheet.
#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn the_mobile_player_page_shows_a_playback_error() -> anyhow::Result<()> {
    use super::navigation::{deliver_page, take_page_request};

    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(400.), px(800.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.navigate(Route::Home, cx);
            let home = take_page_request(view);
            deliver_page(view, home, Err("Connection refused".into()), cx);
            view.player_open = true;
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, win, cx| {
            assert!(view.sync.page_failed_offline());
            assert!(
                error_text(&capture(win, "mobile-player-offline")).is_empty(),
                "The page behind the player must not cover the artwork with its error"
            );
            view.error = Some("Could not play this song. Try another one.".into());
            cx.notify();
        });
        for sheet in [false, true] {
            ui.update(|view, _, cx| view.set_sheet(sheet, cx));
            for _ in 0..30 {
                ui.frame().await;
            }
            ui.update(|_, win, _| {
                let image = capture(win, &format!("mobile-player-error-{sheet}"));
                assert!(
                    !error_text(&image).is_empty(),
                    "the error must be visible with the sheet raised: {sheet}"
                );
            });
        }
    })
}

#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn a_failed_library_save_can_be_retried_inside_up_next() -> anyhow::Result<()> {
    use crate::library::{LibraryWriter, Store};

    check_cache_window(async |mut ui| {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("library.json");
        ui.update(|view, win, cx| {
            win.resize(size(px(400.), px(800.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.player_open = true;
            view.player_page.sheet_open = true;
            let (store, _) = Store::open(file.clone()).unwrap();
            view.store = Some(LibraryWriter::new(store).0);
            view.library_error = Some("No space left on device".into());
            cx.notify();
        });
        ui.frame().await;
        assert!(
            !error_text(&ui.logical_frame("queue-save-error")).is_empty(),
            "The open queue hid the save failure"
        );
        let retry = point(px(304.), px(153.));
        ui.hover(retry).await;
        ui.click(retry, MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(view.player_open && view.player_page.sheet_open);
            drop(view.store.take());
            let (_, saved) = Store::open(file).unwrap();
            assert_eq!(
                saved.queue.current().unwrap().id,
                view.library.queue.current().unwrap().id
            );
        });
    })
}

/// Below 616 wide the player page fills the window like the web's phone layout. Its tabs
/// wait 68px above the bottom and raise a sheet of 64px Up next rows; the bar that replaces
/// the controls lowers it.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn the_mobile_player_page_raises_and_lowers_its_sheet() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let (width, height) = (400., 800.);
        ui.update(|view, win, cx| {
            win.resize(size(px(width), px(height)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.player_open = true;
            cx.notify();
        });
        ui.frame().await;
        ui.click(point(px(40.), px(height - 44.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| assert!(view.player_page.sheet_open, "Up next raises the sheet"));
        ui.frame().await;
        ui.update(|view, _, _| {
            let list = view.player_page.queue_scroll.0.borrow().last_item_size;
            let rows = view.up_next_layout().rows() as f32;
            assert_eq!(list.map(|size| size.contents.height / rows), Some(px(64.)));
            assert_eq!(
                view.player_page.queue_bounds.get().bottom(),
                px(height),
                "the raised mobile sheet must reach the bottom of the window"
            );
            assert!(!view.player_bar_shown, "The sheet has its own play button");
            assert!(
                view.has_player_bar(width, true),
                "Full screen hides the sheet and needs the playback controls back"
            );
        });
        ui.click(point(px(width / 2.), px(32.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(
                !view.player_page.sheet_open,
                "the bar above the sheet lowers it"
            );
            assert!(view.player_open);
        });
        ui.click(point(px(44.), px(32.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| assert!(!view.player_open, "the chevron closes the page"));

        // Below 616px the mobile bar's open target must be reachable via keyboard Tab.
        ui.update(|view, win, cx| {
            win.focus(&view.focus, cx);
        });
        // With 1 song and no captions, the bar's stops are Open player page -> Play/Pause.
        ui.key("shift-tab").await;
        ui.key("shift-tab").await;
        ui.key("enter").await;
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(
                view.player_open,
                "Tab + Enter on the mobile player bar must open the player page"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tabbing_through_the_stacked_queue_keeps_the_controls_visible() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(700.), px(480.)));
            super::isolate_playback(view);
            view.library.queue.replace(page(6, false).tracks(), 0);
            view.player_open = true;
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, win, cx| view.queue_focus.focus(0, win, cx));
        // The header can be clipped by either the artwork above it or the queue itself.
        for offset in [0., -100.] {
            ui.update(|view, _, cx| {
                let list = view.player_page.queue_scroll.0.borrow();
                list.base_handle.set_offset(point(px(0.), px(offset)));
                cx.notify();
            });
            ui.frame().await;
            // From the first song, Shift+Tab visits Autoplay, Save, then Up next.
            ui.key("shift-tab").await;
            ui.update(|view, _, _| {
                let player = &view.player_page;
                let list = player.queue_scroll.0.borrow();
                let top = list.base_handle.bounds().top() + list.base_handle.offset().y;
                let page = player.page_scroll.bounds();
                assert!(top >= page.top() - px(1.));
                assert!(top + player.queue_header.get() <= page.bottom() + px(1.));
            });
            ui.key("shift-tab").await;
            ui.key("shift-tab").await;
            ui.update(|view, win, _| {
                let player = &view.player_page;
                assert!(player.tab_focus.as_ref().unwrap()[0].is_focused(win));
                let tabs = player.tabs_scroll.bounds();
                let page = player.page_scroll.bounds();
                assert!(
                    tabs.top() >= page.top() - px(1.) && tabs.bottom() <= page.bottom() + px(1.)
                );
            });
            for _ in 0..3 {
                ui.key("tab").await;
            }
            ui.update(|view, win, _| assert_eq!(view.queue_focus.focused(win), Some(0)));
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn home_reaches_the_queue_controls_in_a_short_tile() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(493.), px(253.)));
            super::isolate_playback(view);
            view.library.queue.replace(page(30, false).tracks(), 29);
            view.library.autoplay = false;
            view.toggle_player_page(cx);
            view.player_page.sheet_open = true;
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, win, _| {
            let queue = view.player_page.queue_scroll.0.borrow();
            let bounds = queue.base_handle.bounds();
            let device = |y: Pixels| (f32::from(y) * win.scale_factor()).round();
            assert!(
                device(bounds.bottom()) <= device(win.viewport_size().height),
                "{bounds:?}"
            );
        });
        ui.key("home").await;
        ui.frame().await;
        ui.click(point(px(425.), px(166.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| assert!(view.library.autoplay, "Home reveals the Autoplay switch"));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_short_desktop_tile_keeps_the_video_and_the_first_song_visible() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.network = crate::app::window::Network::Offline(
                std::time::Instant::now()
                    .checked_sub(std::time::Duration::from_secs(1))
                    .unwrap(),
            );
            view.library.queue.replace(page(30, false).tracks(), 29);
            view.library.queue.playing_from = Some("Synthetic playlist".into());
            view.library.video = true;
            view.toggle_player_page(cx);
        });
        // At the narrower width the Autoplay description wraps to two lines.
        for (width, height) in [(1920., 281.), (936., 426.)] {
            ui.update(|_, win, _| win.resize(size(px(width), px(height))));
            ui.frame().await;
            ui.key("home").await;
            ui.frame().await;
            let first = ui.update(|view, win, _| {
                let video = view.player_page.video_bounds.get().expect("visible video");
                let list = view.player_page.queue_bounds.get();
                assert!(video.size.height >= px(90.), "{video:?}");
                assert!(
                    win.pixel_snap(list.size.height) >= win.pixel_snap(px(57.)),
                    "{list:?}"
                );
                list.origin + point(px(72.), px(26.))
            });
            ui.click(first, MouseButton::Right);
            ui.update(|view, _, _| {
                let Some(Overlay::Track { track, .. }) = view.overlay_kind() else {
                    panic!("expected the first queued song's menu");
                };
                assert_eq!(track.id, view.library.queue.tracks[0].id);
            });
            ui.key("escape").await;
        }
    })
}

/// A Hyprland tile can be shorter than the app's requested minimum. The video
/// used to have zero height there, and the title covered the collapse button.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_short_tile_keeps_the_video_beside_the_seek_bar() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(557.), px(341.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.library.video = true;
            view.player_open = true;
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, _, _| {
            let video = view.player_page.video_bounds.get().expect("visible video");
            let seek = view.seek_bounds.get();
            assert!(
                video.top() >= px(64.) && video.size.height > px(0.),
                "{video:?}"
            );
            assert!(
                video.right() < seek.left() && seek.size.width > px(0.),
                "{video:?} {seek:?}"
            );
        });
        // A quarter of a 1024 × 600 display, less gaps. Even with the offline
        // banner, the full row of controls must fit above Up next.
        ui.update(|view, win, cx| {
            win.resize(size(px(493.), px(253.)));
            view.network = crate::app::window::Network::Offline(std::time::Instant::now());
            cx.notify();
        });
        ui.frame().await;
        let repeat = ui.update(|view, _, _| {
            let tabs = view.player_page.tabs_scroll.bounds().top();
            let video = view.player_page.video_bounds.get().expect("visible video");
            assert!(tabs - video.bottom() >= px(48.), "{tabs:?} {video:?}");
            point(px(435.), tabs - px(24.))
        });
        ui.click(repeat, MouseButton::Left);
        ui.frame().await;
        // In portrait the video fits above a full-width timeline again.
        ui.update(|view, win, cx| {
            assert_ne!(view.library.repeat, Repeat::Off);
            view.network = crate::app::window::Network::Online;
            win.resize(size(px(360.), px(452.)));
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, _, _| {
            let video = view.player_page.video_bounds.get().unwrap();
            let seek = view.seek_bounds.get();
            assert!(
                video.bottom() < seek.top()
                    && seek.left() < video.left()
                    && seek.right() > video.right(),
                "{video:?} {seek:?}"
            );
        });
        ui.click(point(px(44.), px(32.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| assert!(!view.player_open));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn retry_video_fits_below_the_media_buttons_in_a_short_tile() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        const ERROR: &str = "The video is unavailable. Try again or switch to audio.";
        ui.update(|view, win, cx| {
            cx.set_global(ShownHint::default());
            win.resize(size(px(493.), px(253.)));
            super::isolate_playback(view);
            view.network = crate::app::window::Network::Offline(std::time::Instant::now());
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.library.video = true;
            view.player_open = true;
            view.video_error = Some(crate::app::video::VideoError::Surface(ERROR.into()));
            cx.notify();
        });
        ui.frame().await;
        let retry = ui.update(|view, _, _| {
            let video = view.player_page.video_bounds.get().expect("video");
            point(video.center().x, video.bottom() - px(18.))
        });
        ui.hover(retry).await;
        ui.cx
            .background_executor()
            .timer(std::time::Duration::from_millis(800))
            .await;
        ui.frame().await;
        let shown = ui.cx.update(|cx| cx.global::<ShownHint>().0.clone());
        assert_eq!(shown.as_deref(), Some(ERROR));
        ui.click(retry, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(view.video_error.is_none(), "Retry clears the video error");
            assert_eq!(view.playback, Playback::Stopped);
        });
    })
}

/// Above the raised phone-width sheet the video shrinks into the bar's 48px thumbnail slot.
/// In a short window the video's full-size box is wide, and scaling that box down used to
/// push the video over the song's title.
#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn the_video_above_a_raised_sheet_stays_clear_of_the_title() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(400.), px(600.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.library.video = true;
            view.player_open = true;
            view.set_sheet(true, cx);
            cx.notify();
        });
        // Let the sheet finish sliding up.
        for _ in 0..30 {
            ui.frame().await;
        }
        ui.update(|view, win, _| {
            let video = view
                .player_page
                .video_bounds
                .get()
                .expect("the video is drawn");
            let slot = px(16. + view.window_buttons);
            capture(win, "mobile-video-sheet");
            assert!(
                video.left() >= slot && video.right() <= slot + px(48.),
                "the video must stay in the 48px thumbnail slot, clear of the title: {video:?}"
            );
            assert!(video.top() >= px(8.) && video.bottom() <= px(56.));
        });
    })
}

/// The full-window player page hides the page under it, so scroll keys must leave that page
/// where it was.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn scroll_keys_leave_the_page_under_the_mobile_player_page() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(400.), px(800.)));
            view.route = Route::Browse(BrowseLink::new("VLPLunder", "Playlist"));
            view.page = page(80, false);
            view.rebuild_rows();
            win.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.player_open = true;
            cx.notify();
        });
        ui.frame().await;
        ui.key("end").await;
        ui.key("pagedown").await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.detail_list.state.logical_scroll_top().item_ix,
                0,
                "the hidden page must not scroll"
            );
        });
    })
}

/// The full-window player page covers the header, so `/` must not leave a search field
/// open behind it for the page to reveal when it closes.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn search_shortcut_leaves_no_field_open_behind_the_mobile_player_page() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(400.), px(800.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.player_open = true;
            win.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.key("/").await;
        ui.update(|view, _, cx| view.toggle_player_page(cx));
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(!view.player_open);
            assert!(
                !view.search_open,
                "closing the page must not reveal an open search field"
            );
        });
    })
}

// Both the glyph and its background must be visible inside the button's circular edge.
async fn glyph_after_move(
    ui: &mut NativeWindow<'_>,
    button: Point<Pixels>,
    pointer: Point<Pixels>,
    background_limit: u8,
) -> bool {
    ui.hover(pointer).await;
    ui.update(|_, win, _| {
        let sample = region(
            win,
            "layout-play",
            button.x - px(11.),
            button.y - px(11.),
            px(22.),
            px(22.),
        );
        let mut light = 0;
        let mut dark = 0;
        for pixel in sample.pixels() {
            let [r, g, b, _] = pixel.0;
            light += usize::from(r.min(g).min(b) > 200);
            dark += usize::from(r.max(g).max(b) < background_limit);
        }
        let minimum = (16. * win.scale_factor().powi(2)) as usize;
        light >= minimum && dark >= minimum
    })
}

#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn card_and_transport_play_controls_remain_visible_on_hover() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        for (i, width) in [956., 1280., 1440.].into_iter().enumerate() {
            ui.update(|view, win, cx| {
                win.resize(size(px(width), px(700.)));
                view.sidebar_collapsed = true;
                view.route = Route::Home;
                view.page = page(8, false);
                view.page.shelves[0].layout = ShelfLayout::Cards;
                view.theme = Theme::load();
                if i == 1 {
                    view.theme.raised = gpui::white();
                }
                view.player_open = false;
                view.error = None;
                view.rebuild_rows();
                cx.notify();
            });
            ui.frame().await;
            let (center, corner, below, title) = ui.update(|view, win, _| {
                view.library.queue = Default::default();
                let shelf = view.shelf_scroll[&0].bounds_for_item(0).unwrap();
                let layout = view.page_layout(win);
                let edge = layout.card_width();
                let left = shelf.left() + px(i as f32 * (edge + layout.card_gap()));
                (
                    point(left + px(edge / 2.), shelf.top() + px(edge / 2.)),
                    point(left + px(edge - 32.), shelf.top() + px(edge - 32.)),
                    point(left + px(edge - 4.), shelf.top() + px(edge + 24.)),
                    point(left + px(4.), shelf.top() + px(edge + 24.)),
                )
            });
            ui.click(below, MouseButton::Left);
            ui.update(|view, _, _| {
                assert!(
                    view.library.queue.current().is_none(),
                    "card {i} must ignore a click past its title's text"
                );
            });
            assert!(
                glyph_after_move(&mut ui, center, corner, 150).await,
                "card {i} must keep its centered Play visible on hover"
            );
            assert!(
                !glyph_after_move(&mut ui, corner, corner, 150).await,
                "card {i} must not add a second Play control on hover"
            );
            ui.click(if i == 0 { title } else { center }, MouseButton::Left);
            ui.update(|view, _, _| {
                let track = view.library.queue.current().unwrap();
                assert_eq!(
                    track.details.set_video_id.as_deref(),
                    Some(format!("occurrence-{i}").as_str())
                );
            });
            // The transport is present once a track is queued. Sample both icons while hovered.
            let transport = point(px(82.), px(664.));
            for paused in [false, true] {
                ui.update(|view, _, cx| {
                    view.theme = Theme::load();
                    view.playback = Playback::Loaded {
                        paused,
                        buffering: false,
                    };
                    view.notify_playback(cx);
                });
                for pointer in [point(px(2.), px(2.)), transport] {
                    assert!(
                        glyph_after_move(&mut ui, transport, pointer, 100).await,
                        "transport paused={paused}, pointer={pointer:?}"
                    );
                }
            }
        }
    })
}

#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn popular_episodes_more_lays_out_cards_in_row_order() -> anyhow::Result<()> {
    use serde_json::json;
    check_cache_window(async |mut ui| {
        let items: Vec<_> = (0..6)
            .map(|i| {
                crate::catalog::tests::episode(&format!("episode{i:04}"), &format!("Episode {i}"))
            })
            .collect();
        let response = json!({"contents":[{"gridRenderer":{"items":items}}]});
        ui.update(|view, win, cx| {
            win.resize(size(px(1280.), px(800.)));
            view.sidebar_collapsed = true;
            view.account = None;
            view.theme.raised = gpui::rgb(0x00ff00).into();
            view.route = Route::Browse(BrowseLink::new(
                "FEmusic_podcasts_popular_episodes",
                "Popular episodes",
            ));
            view.page = crate::catalog::parse_page(&response, "Popular episodes").unwrap();
            view.rebuild_rows();
            win.focus(&view.focus, cx);
            cx.notify();
        });
        ui.hover(point(px(2.), px(2.))).await;
        let image = ui.logical_frame("popular-episodes-grid");
        for (x, y) in [(246, 194), (583, 194), (921, 194), (246, 338)] {
            assert!(
                image.get_pixel(x, y)[1] > 240,
                "There should be episode artwork at {x},{y}"
            );
        }
        ui.click(point(px(583.), px(194.)), MouseButton::Right);
        ui.update(|view, _, _| {
            let Some(Overlay::Track { track, .. }) = view.overlay_kind() else {
                panic!("expected the second episode's menu");
            };
            assert_eq!(track.id, "episode0001");
        });
    })
}

#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn hovering_an_episode_title_reveals_play_and_a_centered_menu() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let episode = crate::catalog::tests::episode("episode0001", "The first episode");
        let response = serde_json::json!({"contents":[{"gridRenderer":{"items":[episode]}}]});
        ui.update(|view, win, cx| {
            win.resize(size(px(1280.), px(800.)));
            view.account = None;
            view.sidebar_collapsed = false;
            view.theme.raised = gpui::rgb(0x00ff00).into();
            view.route = Route::Browse(BrowseLink::new(
                "FEmusic_podcasts_popular_episodes",
                "Popular episodes",
            ));
            view.page = crate::catalog::parse_page(&response, "Popular episodes").unwrap();
            view.rebuild_rows();
            cx.notify();
        });
        ui.hover(point(px(505.), px(188.))).await;
        let frame = ui.logical_frame("episode-hover");
        assert!(frame.get_pixel(385, 194)[1] < 70, "the artwork should dim");
        assert!(frame.get_pixel(414, 194)[0] > 240, "Play should appear");
        ui.click(point(px(577.), px(194.)), MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(matches!(view.overlay_kind(), Some(Overlay::Track { .. })));
        });
    })
}

#[test]
#[ignore = "requires an isolated native window with synthetic podcast episodes"]
fn the_current_episode_pauses_and_resumes_from_its_thumbnail() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let (player, requests) = crate::player::record_play_requests();
        ui.update(|view, _, _| {
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
        });
        let episodes = [
            crate::catalog::tests::episode("episode0001", "The first episode"),
            crate::catalog::tests::episode("episode0002", "The second episode"),
        ];
        let response = serde_json::json!({"contents":[{"gridRenderer":{"items":episodes}}]});
        let page = crate::catalog::parse_page(&response, "Episodes").unwrap();
        for (id, x, y) in [
            ("FEmusic_podcasts_popular_episodes", 415., 194.),
            ("MPSPPLshow", 378., 176.),
        ] {
            ui.update(|view, _, cx| {
                view.library.queue.replace(page.tracks(), 0);
                view.active_id = Some(42);
                view.playback = Playback::Loaded {
                    paused: false,
                    buffering: false,
                };
                view.position = 120.;
                view.navigate_with_page(
                    Route::Browse(BrowseLink::new(id, "Episodes")),
                    Some(page.clone()),
                    cx,
                );
            });
            let thumbnail = point(px(x), px(y));
            ui.hover(thumbnail).await;
            for paused in [true, false] {
                ui.click(thumbnail, MouseButton::Left);
                ui.frame().await;
                ui.update(|view, _, _| {
                    assert_eq!(view.playback.is_paused(), paused, "{id}");
                    assert_eq!(view.position, 120.);
                    assert_eq!(view.library.queue.tracks.len(), 2);
                    assert!(!view.player_open);
                    assert!(requests().is_empty(), "The episode must not restart");
                });
            }
        }
        ui.update(|view, window, cx| view.detail_list.episode_focus.focus(0, window, cx));
        ui.frame().await;
        for paused in [true, false] {
            ui.key("enter").await;
            ui.update(|view, window, _| {
                assert_eq!(view.playback.is_paused(), paused);
                assert_eq!(view.detail_list.episode_focus.focused(window), Some(0));
            });
        }
    })
}

#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn popular_episodes_open_the_matching_row_across_columns() -> anyhow::Result<()> {
    use serde_json::json;
    check_cache_window(async |mut ui| {
        let rows: Vec<_> = (0..6)
            .map(|i| {
                crate::catalog::tests::episode(&format!("episode{i:04}"), &format!("Episode {i}"))
            })
            .collect();
        let response = json!({"contents":[{"musicCarouselShelfRenderer":{
            "header":{"musicCarouselShelfBasicHeaderRenderer":{"title":{"simpleText":"Popular episodes"}}},
            "contents":rows
        }}]});
        ui.update(|view, win, cx| {
            win.resize(size(px(1280.), px(800.)));
            view.sidebar_collapsed = true;
            view.theme.raised = gpui::rgb(0x00ff00).into();
            view.page = crate::catalog::parse_page(&response, "Explore").unwrap();
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        let bounds = ui.update(|view, _, _| view.shelf_scroll[&0].bounds_for_item(0).unwrap());
        ui.hover(point(px(2.), px(2.))).await;
        ui.update(|_, win, _| {
            let image = region(
                win,
                "episode-frame",
                bounds.left(),
                bounds.top(),
                px(150.),
                px(120.),
            );
            let green = |p: &image::Rgba<u8>| p[1].saturating_sub(p[0].max(p[2])) > 80;
            let width = (0..image.width())
                .filter(|&x| green(image.get_pixel(x, image.height() / 2)))
                .count();
            let height = (0..image.height())
                .filter(|&y| green(image.get_pixel(image.width() / 2, y)))
                .count();
            let logical = |n: usize| (n as f32 / win.scale_factor()).round() as i32;
            assert_eq!((logical(width), logical(height)), (120, 68));
        });
        // Six episodes fill two columns, read from top to bottom.
        for col in 0..2 {
            for row in 0..3 {
                let position = point(
                    bounds.left() + bounds.size.width * (col as f32 + 0.5) / 2.,
                    bounds.top() + bounds.size.height * (row as f32 + 0.5) / 3.,
                );
                ui.click(position, MouseButton::Right);
                ui.update(|view, win, cx| {
                    let Some(Overlay::Track { track, .. }) = view.overlay_kind() else {
                        panic!("expected an episode menu at {position:?}")
                    };
                    assert_eq!(track.id, format!("episode{:04}", 3 * col + row));
                    view.close_overlay(win, cx);
                });
                ui.frame().await;
            }
        }
    })
}

#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn country_menu_opens_eight_pixels_under_the_chip_edge() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(1280.), px(800.)));
            view.account = None;
            view.sidebar_collapsed = true;
            view.route = Route::Browse(BrowseLink::new("FEmusic_charts", "Charts"));
            view.page = page(1, false);
            view.page.title = "Charts".into();
            view.page.countries = (0..4)
                .map(|index| BrowseChoice {
                    label: format!("Country {index}"),
                    selected: index == 0,
                    target: BrowseLink::new(format!("country-{index}"), format!("Country {index}")),
                })
                .collect();
            view.rebuild_rows();
            cx.notify();
        });
        ui.hover(point(px(2.), px(2.))).await;
        let image = super::render::capture_frame(ui.window, ui.cx, "country-chip");
        let scale = ui.update(|_, win, _| win.scale_factor());
        let device = |n: f32| (n * scale).round() as u32;
        // The chip's 10% white fill and border.
        let chip = |x: u32, y: u32| (20..60).contains(&image.get_pixel(x, y)[0]);
        let row = |y: u32| {
            (device(100.)..device(700.)).filter(|&x| chip(x, y)).count() > device(40.) as usize
        };
        let top = (device(60.)..device(300.))
            .find(|&y| row(y))
            .expect("the country chip should be drawn");
        let bottom = (top..device(300.))
            .take_while(|&y| row(y))
            .last()
            .unwrap_or(top);
        let middle = (top + bottom) / 2;
        let left = (device(100.)..device(700.))
            .find(|&x| chip(x, middle))
            .unwrap_or(0);
        ui.click(
            point(px(left as f32 / scale + 30.), px(middle as f32 / scale)),
            MouseButton::Left,
        );
        ui.hover(point(px(2.), px(2.))).await;
        let image = super::render::capture_frame(ui.window, ui.cx, "country-menu");
        let border = |x: u32, y: u32| (50..62).contains(&image.get_pixel(x, y)[0]);
        let menu_top = (bottom + 1..image.height())
            .find(|&y| border(left + device(100.), y))
            .expect("the country menu should open under the chip");
        let logical = |edge: u32| (edge as f32 / scale).round() as i32;
        assert_eq!(
            logical(menu_top) - logical(bottom + 1),
            8,
            "8px between the chip and the menu"
        );
        assert_eq!(
            (left - 5..left + 5).find(|&x| border(x, menu_top + device(100.))),
            Some(left),
            "the menu's edge lines up with the chip's"
        );
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn settings_back_preserves_scroll_while_browsing_categories() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(360.), px(480.)));
            cx.set_global(DialogLayout::default());
            view.open_overlay(Overlay::Settings, window, cx);
        });
        ui.frame().await;
        let origin = ui.update(|_, _, cx| cx.global::<DialogLayout>().0.unwrap().origin);
        let playback = origin + point(px(150.), px(136.));
        ui.click(playback, MouseButton::Left);
        ui.frame().await;
        ui.key("end").await;
        let offset = ui.update(|view, _, _| view.overlay_scroll.offset().y);
        assert!(offset < px(0.));

        ui.click(origin + point(px(36.), px(32.)), MouseButton::Left); // Back
        ui.frame().await;
        ui.update(|view, _, _| assert!(view.settings_listed));
        ui.key("home").await;
        ui.click(playback, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(view.settings_section, crate::app::SettingsSection::Playback);
            assert_eq!(view.overlay_scroll.offset().y, offset);
        });
    })
}

/// Failed installs often explain themselves with long paths. The reason wraps under the summary
/// instead of squeezing the section list or pushing Open release out of the window.
#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read Settings"]
fn tabbing_to_the_selected_settings_category_shows_focus() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            cx.set_global(SettingsLayout::default());
            view.open_overlay(Overlay::Settings, window, cx);
        });
        ui.frame().await;
        let list = ui.update(|_, _, cx| cx.global::<SettingsLayout>().panes[0]);
        let before = ui.logical_frame("settings-open");
        ui.key("tab").await; // Close
        ui.key("tab").await; // General
        let focused = ui.logical_frame("settings-general-focus");
        let x = f32::from(list.center().x) as u32;
        let top = f32::from(list.top()).round() as u32;
        assert!(
            (top..top + 3).any(|y| before.get_pixel(x, y) != focused.get_pixel(x, y)),
            "Tab must visibly distinguish focus from the selected category"
        );

        // A tiling compositor can give Settings less than the minimum window height.
        ui.update(|_, window, _| window.resize(size(px(616.), px(256.))));
        ui.frame().await;
        let list = ui.update(|_, _, cx| cx.global::<SettingsLayout>().panes[0]);
        ui.click(
            point(list.center().x, list.bottom() - px(16.)),
            MouseButton::Left,
        );
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(view.settings_section, crate::app::SettingsSection::About)
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_long_update_failure_keeps_settings_sections_and_open_release_in_place() -> anyhow::Result<()> {
    use crate::app::SettingsSection::About;
    use crate::updates::{InstallKind, ReleaseInfo, UpdateStatus, Version};

    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            cx.set_global(SettingsLayout::default());
            view.update_install_kind = InstallKind::LinuxHome;
            view.open_overlay(Overlay::Settings, win, cx);
            view.settings_section = About;
            view.settings_listed = false;
            view.update_status = UpdateStatus::ManualRequired {
                release: ReleaseInfo {
                    version: Version {
                        major: 9,
                        minor: 1,
                        patch: 0,
                    },
                    url: "https://github.com/AksharP5/yt-music-gpui/releases/tag/v9.1.0".into(),
                },
                reason: "Could not create temp file in \
                         /home/a-rather-long-user-name/.local/share/licenses/yt-music-gpui/\
                         LICENSE-APACHE.yt-music-update-0123456789abcdef"
                    .into(),
                retry: false,
            };
            cx.notify();
        });
        for (width, height) in [(1320., 850.), (850., 680.), (360., 480.)] {
            ui.update(|_, win, _| win.resize(size(px(width), px(height))));
            ui.frame().await;
            ui.update(|_, win, cx| {
                let SettingsLayout { panes, update_row } = cx.global::<SettingsLayout>();
                let section = *panes.last().unwrap();
                if width >= 616. {
                    assert_eq!(panes[0].size.width, px(234.), "section list at {width}");
                }
                let [text, action] = update_row[..] else {
                    panic!("the Updates row has text and an action: {update_row:?}");
                };
                let viewport = Bounds::new(point(px(0.), px(0.)), win.viewport_size());
                assert!(
                    text.right() < action.left()
                        && action.is_contained_within(&section)
                        && section.is_contained_within(&viewport),
                    "Open release clipped at {width}: text {text:?}, action {action:?}, section {section:?}"
                );
            });
        }
    })
}

/// Listen again keeps square cards even when mixed with a 16:9 video, shows its
/// circular header avatar and pinned subtitle icon, and the sidebar highlights
/// active Episodes for Later and user playlists.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn listen_again_shelf_header_avatar_pins_and_sidebar_active_highlight() -> anyhow::Result<()> {
    use crate::app::Section;
    use crate::catalog::Collection;

    check_cache_window(async |mut ui| {
        let mut playlists = Vec::new();
        for (i, name) in ["Real", "bapa", "boogie", "ind", "Type shit", "new fye"]
            .into_iter()
            .enumerate()
        {
            playlists.push(serde_json::json!({"musicTwoRowItemRenderer":{
                "title":{"simpleText":name},
                "subtitle":{"runs":[{"text":"nymadeap"},{"text":" • "},{"text":format!("{} tracks", (i + 1) * 40)}]},
                "subtitleBadges":[{"musicInlineBadgeRenderer":{"icon":{"iconType":"KEEP"}}}],
                "navigationEndpoint":{"browseEndpoint":{"browseId":format!("VLPL{i}")}},
                "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_SQUARE"
            }}));
        }
        playlists.push(serde_json::json!({"musicTwoRowItemRenderer":{
            "title":{"simpleText":"Music Video"},
            "subtitle":{"runs":[{"text":"Artist"}]},
            "navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}},
            "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_RECTANGLE_16_9"
        }}));
        let page = crate::catalog::parse_page(
            &serde_json::json!({"contents":[{"musicCarouselShelfRenderer":{
                "header":{"musicCarouselShelfBasicHeaderRenderer":{
                    "strapline":{"simpleText":"NYMADEAP"},
                    "title":{"simpleText":"Listen again"},
                    "thumbnail":{"musicThumbnailRenderer":{
                        "thumbnail":{"thumbnails":[{"url":"https://lh3.googleusercontent.com/a/avatar=s120","width":120,"height":120}]},
                        "thumbnailCrop":"MUSIC_THUMBNAIL_CROP_CIRCLE"
                    }},
                    "moreContentButton":{"buttonRenderer":{
                        "text":{"simpleText":"More"},
                        "navigationEndpoint":{"browseEndpoint":{"browseId":"FEmusic_listen_again"}}
                    }}
                }},
                "contents":playlists
            }}]}),
            "Home",
        )
        .unwrap();
        assert_eq!(page.shelves[0].layout, ShelfLayout::Cards);
        let sidebar_playlist = Collection {
            id: "VLPL0".into(),
            title: "Real".into(),
            subtitle: "nymadeap • 40 tracks".into(),
            thumbnail: None,
            details: crate::catalog::CollectionDetails {
                pinned: true,
                ..Default::default()
            },
        };
        assert_eq!(
            crate::app::sidebar::sidebar_subtitle(&sidebar_playlist.subtitle),
            "nymadeap"
        );
        ui.update(|view, win, cx| {
            win.resize(size(px(1440.), px(820.)));
            view.account = Some(super::account::connection(super::account::session("test")));
            view.sync.has_saved_episodes = false;
            view.sidebar_playlists = vec![sidebar_playlist.clone()];
            view.route = Route::Home;
            view.page = page;
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        ui.update(|_, win, _| {
            super::render::capture(win, "home-listen-again");
        });

        // Without VLSE, Episodes for Later is hidden and the first user playlist sits right
        // below Liked Music (y = 373..429).
        let pending_route = |view: &Music| match &view.pending_navigation {
            Some(
                crate::app::PendingNavigation::Pressed { route, .. }
                | crate::app::PendingNavigation::Opening(route),
            ) => Some(route.clone()),
            None => None,
        };
        ui.click(point(px(120.), px(401.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            let scroll = view.sidebar_scroll.0.borrow();
            let list_bounds = scroll.base_handle.bounds();
            let item_size = scroll.last_item_size;
            drop(scroll);
            assert!(
                pending_route(view).as_ref() == Some(&Route::Browse(BrowseLink::new("VLPL0", "Real"))),
                "Without VLSE, the slot below Liked Music opens the first user playlist (playlists={}, pending={}, list_bounds={list_bounds:?}, item_size={item_size:?})",
                view.sidebar_playlists.len(),
                view.pending_navigation.is_some()
            );
        });

        // When VLSE is present, Episodes for Later appears directly below Liked Music and
        // shifts the user playlist down.
        let guide_with_episodes = crate::catalog::Page {
            shelves: vec![crate::catalog::Shelf {
                rows_per_column: None,
                strapline: String::new(),
                link: None,
                title: String::new(),
                thumbnail: None,
                items: vec![
                    crate::catalog::Item::from(Collection {
                        id: "VLLM".into(),
                        title: "Liked Music".into(),
                        subtitle: "Auto playlist".into(),
                        thumbnail: None,
                        details: Default::default(),
                    }),
                    crate::catalog::Item::from(Collection {
                        id: "VLSE".into(),
                        title: "Episodes for Later".into(),
                        subtitle: "Auto playlist".into(),
                        thumbnail: None,
                        details: Default::default(),
                    }),
                    crate::catalog::Item::from(sidebar_playlist),
                ],
                layout: ShelfLayout::Songs,
                more: None,
            }],
            ..Default::default()
        };
        ui.update(|view, _, cx| {
            view.pending_navigation = None;
            view.sync.update_sidebar(
                &mut view.sidebar_playlists,
                guide_with_episodes,
                false,
                false,
            );
            assert!(view.sync.has_saved_episodes);
            view.route = Route::Home;
            cx.notify();
        });
        ui.frame().await;
        ui.click(point(px(120.), px(401.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(
                pending_route(view).as_ref() == Some(&Route::Library(Section::Episodes)),
                "With VLSE present, Episodes for Later appears below Liked Music"
            );
        });
        ui.update(|view, _, cx| {
            view.pending_navigation = None;
            view.route = Route::Library(Section::Episodes);
            cx.notify();
        });
        ui.frame().await;
        ui.click(point(px(120.), px(457.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert!(
                pending_route(view).as_ref()
                    == Some(&Route::Browse(BrowseLink::new("VLPL0", "Real"))),
                "User playlist sits below Episodes for Later when VLSE is present"
            );
            view.pending_navigation = None;
            view.route = Route::Browse(BrowseLink::new("VLPL0", "Real"));
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, win, _| {
            assert!(view.route == Route::Browse(BrowseLink::new("VLPL0", "Real")));
            super::render::capture(win, "sidebar-playlist-active");
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn owned_playlist_offers_find_in_playlist_without_save_to_library() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let header = crate::catalog::parse_page(
            &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"My Mix"}
            }},"contents":[]}),
            "My Mix",
        )
        .unwrap()
        .header;
        ui.update(|view, win, cx| {
            win.resize(size(px(1200.), px(650.)));
            view.account = None;
            view.route = Route::Browse(BrowseLink::new("VLPLowned", "My Mix"));
            view.page = page(20, false);
            view.page.editable = true;
            view.page.header = header;
            view.rebuild_rows();
            let collection = view.page_collection().unwrap();
            assert!(collection.details.editable);
            assert!(view.is_owned_playlist(&collection));
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, win, cx| {
            view.open_collection_menu(view.page_collection().unwrap(), win, cx);
        });
        ui.frame().await;
        // Find in playlist is the first menu action when there is no Shuffle play target.
        key(ui.window, ui.cx, "home").await;
        key(ui.window, ui.cx, "enter").await;
        ui.update(|view, _, _| {
            assert!(view.overlay.is_none());
            assert!(
                view.playlist_find.is_some(),
                "owned playlists must offer Find in playlist"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn selection_bar_hides_over_player_page_and_fits_narrow_windows() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(360.), px(640.)));
            let tracks = page(5, false).tracks();
            view.library.queue.replace(tracks[..1].to_vec(), 0);
            view.selected_songs = tracks[..2].to_vec();
            view.player_open = false;
            view.video_fullscreen = crate::app::VideoFullscreen::Off;
            assert!(view.selection_bar(72., 360., cx).is_some());
            view.player_open = true;
            assert!(view.selection_bar(72., 360., cx).is_none());
            view.player_open = false;
            view.video_fullscreen = crate::app::VideoFullscreen::Active;
            assert!(view.selection_bar(72., 360., cx).is_none());
            view.video_fullscreen = crate::app::VideoFullscreen::Off;
            cx.notify();
        });
        ui.frame().await;
        // Clicking dismiss inside the 360px bar clears the selection cleanly.
        ui.click(
            point(px(40.), px(640. - 72. - 32. - 35.)),
            MouseButton::Left,
        );
        ui.frame().await;
        ui.update(|view, _, _| assert!(view.selected_songs.is_empty()));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn captions_tooltip_describes_the_toggle_action() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            cx.set_global(ShownHint::default());
            win.resize(size(px(1150.), px(700.)));
            view.library.queue.replace(page(1, false).tracks(), 0);
            view.library.video = true;
            view.library.captions = false;
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.active_id = Some(1);
            view.captions_track = Some(1);
            cx.notify();
        });
        ui.frame().await;
        let captions = point(px(1150. - 218.), px(700. - 36.));
        for (expected_hint, expected_after) in [("Show captions", true), ("Hide captions", false)] {
            ui.cx.update(|cx| cx.global_mut::<ShownHint>().0 = None);
            ui.hover(point(px(10.), px(10.))).await;
            ui.frame().await;
            ui.hover(captions).await;
            ui.cx
                .background_executor()
                .timer(std::time::Duration::from_millis(800))
                .await;
            ui.frame().await;
            let shown = ui.cx.update(|cx| cx.global::<ShownHint>().0.clone());
            assert_eq!(shown.as_deref(), Some(expected_hint));
            ui.click(captions, MouseButton::Left);
            ui.frame().await;
            ui.update(|view, _, _| assert_eq!(view.library.captions, expected_after));
        }
    })
}
