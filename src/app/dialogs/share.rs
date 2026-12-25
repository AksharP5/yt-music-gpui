//! The Share dialog: a link to copy and, for songs and videos, a Start at time.

use super::{super::*, TOAST_DURATION, overlay_surface};
use crate::app::pages::shelves::CarouselMotion;
use crate::input::{InputEvent, SearchInput};

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct Share {
    url: String,
    /// The link, read-only but selectable, as on the web.
    pub(in crate::app) link: Entity<SearchInput>,
    /// Start at's time field, for songs and videos.
    start: Option<Entity<SearchInput>>,
    /// The Start at checkbox and its label, one control.
    start_toggle: FocusHandle,
    /// Whole seconds that Start at adds to a song or video link.
    seconds: u64,
    start_at: bool,
    /// The row of apps, moved by its arrows.
    targets_motion: CarouselMotion,
}

impl Share {
    fn link(&self) -> String {
        start_link(&self.url, if self.start_at { self.seconds } else { 0 })
    }

    /// Take the typed time, shown again in the web's format, and put it in the link.
    fn commit_start(&mut self, cx: &mut App) {
        if let Some(start) = &self.start {
            self.seconds = parse_start(start.read(cx).value());
            let text = clock(self.seconds as f64);
            start.update(cx, |input, cx| input.set_value(text, cx));
        }
        let link = self.link();
        self.link.update(cx, |input, cx| input.set_value(link, cx));
    }
}

/// Each app the dialog can hand a link to, in the web's order: its icon, its page for new
/// posts and the field for the link.
const SHARE_TARGETS: [(&str, &str, &str, &str); 8] = [
    (
        "WhatsApp",
        "share-whatsapp",
        "https://api.whatsapp.com/send/",
        "text",
    ),
    (
        "Facebook",
        "share-facebook",
        "https://www.facebook.com/sharer/sharer.php",
        "u",
    ),
    ("X", "share-x", "https://x.com/intent/post", "url"),
    (
        "Messages",
        "share-messages",
        "https://messages.google.com/web/share",
        "text",
    ),
    ("Email", "share-email", "mailto:", "body"),
    (
        "Reddit",
        "share-reddit",
        "https://www.reddit.com/submit",
        "url",
    ),
    (
        "Pinterest",
        "share-pinterest",
        "https://pinterest.com/pin/create/button/",
        "url",
    ),
    (
        "LinkedIn",
        "share-linkedin",
        "https://www.linkedin.com/shareArticle",
        "url",
    ),
];

/// The width of each app and the empty room after it.
const TARGET_WIDTH: f32 = 70.;
const TARGET_GAP: f32 = 8.;
const TARGETS_WIDTH: f32 = (TARGET_WIDTH + TARGET_GAP) * SHARE_TARGETS.len() as f32;

fn share_target_url(page: &str, field: &str, link: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse_with_params(page, [(field, link)]).ok()
}

/// Like the web, a start of 0:00 leaves the link as it is.
fn start_link(url: &str, seconds: u64) -> String {
    if seconds == 0 {
        return url.to_owned();
    }
    format!("{url}&t={seconds}")
}

/// Read a typed Start at time as music.youtube.com does: each colon multiplies what came
/// before it by 60, so `1:2:3` is 1:02:03, `0:61` is 1:01 and `5:` is 5:00.
fn parse_start(text: &str) -> u64 {
    text.split(':').fold(0, |total: u64, part| {
        let part = part
            .chars()
            .filter_map(|ch| ch.to_digit(10))
            .fold(0, |number: u64, digit| {
                number.saturating_mul(10).saturating_add(u64::from(digit))
            });
        total.saturating_mul(60).saturating_add(part)
    })
}

/// The share link and Start at's time, in the dialog's 14px text.
fn share_field(color: u32, cx: &mut Context<SearchInput>) -> SearchInput {
    let mut input = SearchInput::new(cx);
    input.set_placeholder("", cx);
    input.set_text_size(px(14.));
    input.set_line_height(px(20.));
    input.set_color(rgb(color));
    input
}

impl Music {
    /// Start at offers the current position when the song is the one playing, as on the web.
    pub(in crate::app) fn share_track(
        &mut self,
        track: &Track,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let playing = self
            .library
            .queue
            .current()
            .is_some_and(|current| current.id == track.id);
        let seconds = if playing {
            self.playback_position().max(0.) as u64
        } else {
            0
        };
        let start = cx.new(|cx| {
            let mut input = share_field(0xaaaaaa, cx);
            // Like the web's field, it takes only digits and colons.
            input.set_allowed(|ch| ch.is_ascii_digit() || ch == ':');
            input.set_value(clock(seconds as f64), cx);
            input
        });
        let url = format!("https://music.youtube.com/watch?v={}", track.id);
        self.open_share(url, Some(start), seconds, window, cx);
    }

    pub(in crate::app) fn share_collection(
        &mut self,
        collection: &Collection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_share(collection_share_url(collection), None, 0, window, cx);
    }

    fn open_share(
        &mut self,
        url: String,
        start: Option<Entity<SearchInput>>,
        seconds: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let link = cx.new(|cx| {
            let mut input = share_field(0xf1f1f1, cx);
            input.set_read_only();
            input.set_value(url.clone(), cx);
            input
        });
        // Escape in either field closes the dialog, as on the web.
        let mut subscriptions =
            vec![
                cx.subscribe_in(&link, window, |view, _, event, window, cx| {
                    if let InputEvent::Blur = event {
                        view.close_overlay(window, cx);
                    }
                }),
            ];
        // Focus listeners run while the frame is drawn, so what they change waits until
        // after it, or it shows only at the next repaint. Leaving Start at commits its time
        // before Tab can select the link it changes.
        if let Some(start) = &start {
            subscriptions.push(
                cx.on_blur(&start.focus_handle(cx), window, |_, window, cx| {
                    cx.defer_in(window, |view, _, cx| view.commit_share_start(cx))
                }),
            );
        }
        // As in a browser, reaching the link by keyboard selects it, ready to copy, and
        // a link that has lost focus shows no selection.
        let selected = link.clone();
        subscriptions.push(
            cx.on_focus(&link.focus_handle(cx), window, move |_, window, cx| {
                if window.last_input_was_keyboard() {
                    let selected = selected.clone();
                    cx.defer_in(window, move |_, _, cx| {
                        selected.update(cx, |input, cx| input.select_all_text(cx))
                    });
                }
            }),
        );
        let left = link.clone();
        subscriptions.push(
            cx.on_blur(&link.focus_handle(cx), window, move |_, window, cx| {
                let left = left.clone();
                cx.defer_in(window, move |_, _, cx| {
                    left.update(cx, |input, cx| {
                        let value = input.value().to_owned();
                        input.set_value(value, cx)
                    })
                });
            }),
        );
        if let Some(start) = &start {
            subscriptions.push(
                cx.subscribe_in(start, window, |view, _, event, window, cx| match event {
                    InputEvent::Submit => view.commit_share_start(cx),
                    InputEvent::Blur => view.close_overlay(window, cx),
                    InputEvent::Changed => {}
                }),
            );
        }
        let share = Share {
            url,
            link,
            start,
            start_toggle: cx.focus_handle().tab_stop(true),
            seconds,
            start_at: false,
            targets_motion: CarouselMotion::default(),
        };
        self.open_overlay(Overlay::Share(share), window, cx);
        if let Some(overlay) = &mut self.overlay {
            overlay._subscription = Some(Subscription::new(move || drop(subscriptions)));
        }
    }

    fn commit_share_start(&mut self, cx: &mut Context<Self>) {
        if let Some(Overlay::Share(share)) = self.overlay_kind_mut() {
            share.commit_start(cx);
            cx.notify();
        }
    }

    /// music.youtube.com's Share dialog.
    pub(in crate::app) fn share_dialog(
        &self,
        share: &Share,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let divider = gpui::white().opacity(0.2);
        let secondary = rgb(0xaaaaaa);
        let field = rgb(0x0f0f0f);
        let surface = rgb(0x212121);
        let pill = |id: &'static str, label: &'static str, behind: Rgba| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .keyboard_control_on(theme, behind)
                .h(px(36.))
                .px(px(15.))
                .flex()
                .items_center()
                .rounded_full()
                .border_1()
                .border_color(divider)
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(|button| button.bg(gpui::white().opacity(0.2)))
                .active(|button| button.bg(gpui::white().opacity(0.28)))
                .child(label)
        };
        let link = div()
            .mt(px(24.))
            .h(px(54.))
            .pl(px(16.))
            .pr(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .bg(field)
            .border_1()
            .border_color(divider)
            .rounded(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(2.))
                    .child(share.link.clone()),
            )
            .child(pill("share-copy", "Copy", field).on_click(cx.listener(
                |view, _, window, cx| {
                    let Some(Overlay::Share(share)) = view.overlay_kind_mut() else {
                        return;
                    };
                    // Clicking Copy ends any typing in Start at, as the web's blur does.
                    share.commit_start(cx);
                    cx.write_to_clipboard(ClipboardItem::new_string(share.link()));
                    // The web then selects the link in its field.
                    let link = share.link.clone();
                    link.update(cx, |input, cx| input.select_all_text(cx));
                    window.focus(&link.focus_handle(cx), cx);
                    view.show_toast_with_action(
                        "Link copied to clipboard".into(),
                        BoxShadow::new(px(0.), px(0.), gpui::black().opacity(0.1))
                            .blur_radius(px(12.)),
                        None,
                        TOAST_DURATION,
                        cx,
                    );
                },
            )));
        let start_at = share.start.as_ref().map(|start| {
            // As on the web, keyboard focus shows as a halo round the checkbox, not a ring over the label.
            let halo = (window.last_input_was_keyboard() && share.start_toggle.is_focused(window))
                .then(|| {
                    div()
                        .absolute()
                        .top(px(-17.))
                        .left(px(-17.))
                        .size(px(54.))
                        .rounded_full()
                        .bg(Hsla::from(if share.start_at {
                            rgb(0x3ea6ff)
                        } else {
                            rgb(0xf1f1f1)
                        })
                        .opacity(0.15))
                });
            let checkbox = div()
                .relative()
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(2.))
                .children(halo)
                .map(|checkbox| {
                    if share.start_at {
                        checkbox
                            .bg(rgb(0x3ea6ff))
                            .child(icon("check", 18., rgb(0x0f0f0f).into()))
                    } else {
                        checkbox.border_2().border_color(rgb(0xf1f1f1))
                    }
                });
            // The web's field is disabled and faded while Start at is off; a focused
            // field's line turns white and twice as thick.
            let field = div().ml(px(8.)).w(px(50.));
            let field = if !share.start_at {
                field
                    .h(px(22.))
                    .pb(px(2.))
                    .opacity(0.33)
                    .child(start.read(cx).value().to_owned())
            } else if start.focus_handle(cx).is_focused(window) {
                field
                    .h(px(22.))
                    .border_b_2()
                    .border_color(rgb(0xf1f1f1))
                    .child(start.clone())
            } else {
                field
                    .h(px(21.))
                    .border_b_1()
                    .border_color(secondary)
                    .child(start.clone())
            };
            div()
                .mt(px(24.))
                .h(px(48.))
                .pt(px(24.))
                .border_t_1()
                .border_color(divider)
                .flex()
                .items_start()
                .text_color(secondary)
                .child(
                    div()
                        .id("share-start-at")
                        .role(Role::CheckBox)
                        .aria_label("Start at")
                        .aria_toggled(share.start_at.into())
                        .track_focus(&share.start_toggle)
                        .flex()
                        .items_center()
                        .gap(px(16.))
                        .cursor_pointer()
                        .child(checkbox)
                        .child("Start at")
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(Overlay::Share(share)) = view.overlay_kind_mut() {
                                share.start_at = !share.start_at;
                                share.commit_start(cx);
                                cx.notify();
                            }
                        })),
                )
                .child(field)
        });
        // The web sizes the dialog to fit six, four or three of its 80px app targets.
        let width = match window.viewport_size().width {
            width if width >= px(616.) => 518.,
            width if width >= px(440.) => 358.,
            _ => 278.,
        };
        let body = overlay_surface()
            .id("overlay-body")
            .w(px(width))
            .px(px(24.))
            .pt(px(24.))
            .pb(px(36.))
            .rounded(px(12.))
            .bg(surface)
            .shadow(super::panel_shadow())
            .text_color(rgb(0xf1f1f1))
            .text_size(px(14.))
            .line_height(px(20.))
            .child(
                div()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(16.)).line_height(px(22.)).child("Share"))
                    .child(
                        self.dialog_dismiss("close-share", gpui::white().opacity(0.5), cx)
                            .size(px(32.)),
                    ),
            )
            .child(self.share_targets(share, width - 48., window, cx))
            .child(link)
            .children(start_at);
        self.backdrop("Share", body.into_any_element(), cx)
    }

    /// Scrolls the app at `index` into view.
    pub(in crate::app) fn reveal_share_target(&self, index: usize) {
        if index >= SHARE_TARGETS.len() {
            return;
        }
        let scroll = &self.overlay_scroll;
        let left = index as f32 * (TARGET_WIDTH + TARGET_GAP);
        let right = left + TARGET_WIDTH + TARGET_GAP;
        let shown = -f32::from(scroll.offset().x);
        let shown = shown.max(right - f32::from(scroll.bounds().size.width));
        scroll.set_offset(point(px(-shown.min(left)), px(0.)));
    }

    /// The Share dialog's row of apps, with an arrow over each end that hides more of them.
    fn share_targets(
        &self,
        share: &Share,
        viewport: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let scroll = &self.overlay_scroll;
        share
            .targets_motion
            .advance(self.list_id, viewport, scroll, window);
        let end = TARGETS_WIDTH - viewport;
        let shown = -f32::from(scroll.offset().x);
        let targets = SHARE_TARGETS.map(|(label, glyph, page, field)| {
            let target = div()
                .id(label)
                .role(Role::Button)
                .aria_label(label)
                .tab_index(0)
                // The web's keyboard focus: a light square, its outline 1px outside the app.
                .focus_visible(|style| {
                    style.shadow(vec![
                        BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.2))
                            .spread_radius(px(1.)),
                    ])
                })
                .w(px(TARGET_WIDTH))
                .h(px(93.))
                .rounded(px(2.))
                .pt(px(6.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .child(picture(glyph, 60., 60.))
                .child(div().text_size(px(12.)).line_height(px(18.)).child(label))
                .on_click(cx.listener(move |view, _, _, cx| {
                    let Some(Overlay::Share(share)) = view.overlay_kind_mut() else {
                        return;
                    };
                    share.commit_start(cx);
                    if let Some(url) = share_target_url(page, field, &share.link()) {
                        cx.open_url(url.as_str());
                    }
                }));
            div().flex_shrink_0().pr(px(TARGET_GAP)).child(target)
        });
        let arrow = |id: &'static str, glyph, label: &'static str, step: f32| {
            icon_button(id, icon(glyph, 24., self.theme.text), None, self.theme)
                .aria_label(label)
                .tab_stop(false)
                .absolute()
                .top(px(16.))
                .bg(rgb(0x212121))
                .shadow(vec![
                    BoxShadow::new(px(0.), px(4.), gpui::black().opacity(0.3)).blur_radius(px(4.)),
                    BoxShadow::new(px(0.), px(0.), gpui::black().opacity(0.2)).blur_radius(px(4.)),
                ])
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(Overlay::Share(share)) = view.overlay_kind() {
                        let animate = !cfg!(test) && !cx.reduce_motion();
                        share.targets_motion.start(
                            view.list_id,
                            viewport,
                            &view.overlay_scroll,
                            animate,
                            |base| (base + step).clamp(-end, 0.),
                        );
                        cx.notify();
                    }
                }))
        };
        div()
            .relative()
            .mt(px(16.))
            .h(px(97.))
            .child(
                div()
                    .id("share-targets")
                    .size_full()
                    .flex()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(scroll)
                    .children(targets),
            )
            .when(shown > 0., |row| {
                row.child(arrow("share-previous", "back", "Previous", viewport).left(px(-14.)))
            })
            .when(shown < end, |row| {
                row.child(arrow("share-next", "forward", "Next", -viewport).right(px(-14.)))
            })
    }
}

fn collection_share_url(collection: &Collection) -> String {
    if collection.id.starts_with("UC") {
        return format!("https://music.youtube.com/channel/{}", collection.id);
    }
    if let Some(list) = collection
        .details
        .playlist_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .or_else(|| {
            collection
                .id
                .strip_prefix("VL")
                .or_else(|| collection.id.strip_prefix("MPSP"))
                .filter(|id| !id.is_empty())
        })
    {
        return format!("https://music.youtube.com/playlist?list={list}");
    }
    format!("https://music.youtube.com/browse/{}", collection.id)
}

#[cfg(test)]
mod tests {
    use super::{SHARE_TARGETS, collection_share_url, parse_start, share_target_url, start_link};
    use crate::catalog::{Collection, CollectionDetails};

    fn collection(id: &str, playlist_id: Option<&str>) -> Collection {
        Collection {
            id: id.into(),
            title: String::new(),
            subtitle: String::new(),
            thumbnail: None,
            details: CollectionDetails {
                playlist_id: playlist_id.map(str::to_owned),
                ..Default::default()
            },
        }
    }

    #[test]
    fn start_at_adds_the_time_to_the_copied_link() {
        let url = "https://music.youtube.com/watch?v=kTJczUoc26U";
        assert_eq!(start_link(url, 46), format!("{url}&t=46"));
        assert_eq!(start_link(url, 0), url);
    }

    #[test]
    fn typed_start_times_read_as_on_youtube_music() {
        // Typed into music.youtube.com's Start at, with the seconds its link then carried.
        for (typed, seconds) in [
            ("1:30", 90),
            ("90", 90),
            ("1:5", 65),
            ("0:61", 61),
            ("99:99", 6039),
            ("1:2:3", 3723),
            ("1:2:3:4", 223_384),
            ("5:", 300),
            ("::5", 5),
            ("1::", 3600),
            ("00:00:07", 7),
            (":", 0),
            ("", 0),
        ] {
            assert_eq!(parse_start(typed), seconds, "{typed}");
        }
    }

    #[test]
    fn share_targets_receive_the_whole_link() {
        let link = start_link("https://music.youtube.com/watch?v=kTJczUoc26U", 90);
        let urls = SHARE_TARGETS
            .map(|(_, _, page, field)| String::from(share_target_url(page, field, &link).unwrap()));
        let encoded = "https%3A%2F%2Fmusic.youtube.com%2Fwatch%3Fv%3DkTJczUoc26U%26t%3D90";
        assert_eq!(
            urls,
            [
                format!("https://api.whatsapp.com/send/?text={encoded}"),
                format!("https://www.facebook.com/sharer/sharer.php?u={encoded}"),
                format!("https://x.com/intent/post?url={encoded}"),
                format!("https://messages.google.com/web/share?text={encoded}"),
                format!("mailto:?body={encoded}"),
                format!("https://www.reddit.com/submit?url={encoded}"),
                format!("https://pinterest.com/pin/create/button/?url={encoded}"),
                format!("https://www.linkedin.com/shareArticle?url={encoded}"),
            ]
        );
    }

    #[test]
    fn collection_share_urls_match_youtube_music_links() {
        assert_eq!(
            collection_share_url(&collection("UC-J-KZfRV8c13fOCkhXdLiQ", None)),
            "https://music.youtube.com/channel/UC-J-KZfRV8c13fOCkhXdLiQ"
        );
        assert_eq!(
            collection_share_url(&collection(
                "MPREb_tuSfUInIkS4",
                Some("OLAK5uy_nm9P3X6o00Dl0ipqVu_J1gtdVIdJAUWJQ")
            )),
            "https://music.youtube.com/playlist?list=OLAK5uy_nm9P3X6o00Dl0ipqVu_J1gtdVIdJAUWJQ"
        );
        assert_eq!(
            collection_share_url(&collection("MPREb_tuSfUInIkS4", None)),
            "https://music.youtube.com/browse/MPREb_tuSfUInIkS4"
        );
        assert_eq!(
            collection_share_url(&collection(
                "VLRDCLAK5uy_mcZWLaApLs3D3SYsdd6r8fZWrr5dSOtI8",
                None
            )),
            "https://music.youtube.com/playlist?list=RDCLAK5uy_mcZWLaApLs3D3SYsdd6r8fZWrr5dSOtI8"
        );
        assert_eq!(
            collection_share_url(&collection("MPSPPLCqGc7uWCn7ug7v2c-3O3OJLYTmdoeh-E", None)),
            "https://music.youtube.com/playlist?list=PLCqGc7uWCn7ug7v2c-3O3OJLYTmdoeh-E"
        );
    }
}
