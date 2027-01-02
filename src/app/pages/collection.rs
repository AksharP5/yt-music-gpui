//! Shared album/playlist headers, metadata, and collection actions.

use super::super::*;
use super::{
    EPISODE_CONTROLS, PageLayout, Tier,
    items::{PLAYLIST_ROW_HEIGHT, live_badge},
};
use crate::app::dialogs::cover::{Cover, HeaderCover};
use crate::{
    catalog::{CreditRun, EpisodeNoteLink},
    input::{InputEvent, SearchInput},
};
use std::sync::OnceLock;

/// Find in playlist: the bar above a playlist's songs and its text.
pub(in crate::app) struct PlaylistFind {
    input: Entity<SearchInput>,
    filter: PlaylistFindFilter,
    last_viewport: Rc<Cell<Size<Pixels>>>,
    _subscription: Subscription,
    _prepare: Task<()>,
}

#[derive(Default)]
struct PlaylistFindFilter {
    query: String,
    source_len: Option<usize>,
    prepared: Arc<OnceLock<Vec<Option<FindTrack>>>>,
}

struct FindTrack {
    source: Arc<Track>,
    fields: [String; 3],
}

fn find_fields(track: &Track) -> [&str; 3] {
    [
        &track.title,
        &track.artist,
        track.album.as_deref().unwrap_or_default(),
    ]
}

impl FindTrack {
    fn new(track: Arc<Track>) -> Self {
        Self {
            fields: find_fields(&track).map(str::to_lowercase),
            source: track,
        }
    }
}

/// Lines are whole pixels tall and the web's are not. Its next block of text
/// starts this much lower, which only denser screens can show.
const LOST_LINE_FRACTIONS: f32 = 0.4;

impl PlaylistFindFilter {
    fn matches(&self, index: usize, item: &Item) -> bool {
        // The user can type before preparation finishes, and a refresh
        // can replace or reorder songs while the field is still open.
        if let Item::Track(track) = item
            && let Some(Some(cached)) = self.prepared.get().and_then(|rows| rows.get(index))
            && Arc::ptr_eq(track, &cached.source)
        {
            return cached
                .fields
                .iter()
                .any(|field| field.contains(&self.query));
        }
        find_matches(&self.query, item)
    }

    fn filtered_rows<'a>(&self, items: impl Iterator<Item = &'a Item>) -> Vec<ListRow> {
        let mut rows: Vec<_> = items
            .enumerate()
            .filter(|(index, item)| self.matches(*index, item))
            .map(|(index, _)| ListRow::Item(index))
            .collect();
        if rows.is_empty() {
            rows.push(ListRow::EmptyPlaylist);
        }
        rows
    }

    fn filtering(&self) -> bool {
        !self.query.is_empty()
    }

    /// Updates the query and returns the filtered rows when active, or `None` when
    /// cleared. When the new query extends the previous one over the same track count,
    /// narrows only the previously matched indices instead of scanning every row.
    fn update<'a, I>(
        &mut self,
        query: String,
        current_rows: &[ListRow],
        total_items: usize,
        item_at: impl Fn(usize) -> Option<&'a Item>,
        all_items: impl FnOnce() -> I,
    ) -> Option<Vec<ListRow>>
    where
        I: Iterator<Item = &'a Item>,
    {
        let narrow = !self.query.is_empty()
            && self.source_len == Some(total_items)
            && query.contains(self.query.as_str());
        self.query = query;
        if self.query.is_empty() {
            self.source_len = None;
            return None;
        }
        self.source_len = Some(total_items);
        if narrow {
            let mut rows: Vec<_> = current_rows
                .iter()
                .filter_map(|row| match *row {
                    ListRow::Item(index)
                        if item_at(index).is_some_and(|item| self.matches(index, item)) =>
                    {
                        Some(ListRow::Item(index))
                    }
                    _ => None,
                })
                .collect();
            if rows.is_empty() {
                rows.push(ListRow::EmptyPlaylist);
            }
            return Some(rows);
        }
        Some(self.filtered_rows(all_items()))
    }
}

#[derive(Default)]
struct EpisodeLinkFocus {
    links: Vec<FocusHandle>,
    focused: Option<usize>,
}

impl PlaylistFind {
    pub(in crate::app) fn filtered_rows<'a>(
        &self,
        items: impl Iterator<Item = &'a Item>,
    ) -> Vec<ListRow> {
        self.filter.filtered_rows(items)
    }

    pub(in crate::app) fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_owned()
    }

    pub(in crate::app) fn filtering(&self) -> bool {
        self.filter.filtering()
    }
}

/// Matches fields that have not been prepared yet.
fn contains_ignore_case(haystack: &str, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() {
        if !query_lower.is_ascii() {
            return false;
        }
        let needle = query_lower.as_bytes();
        return haystack
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle));
    }
    haystack.to_lowercase().contains(query_lower)
}

/// Like the web, a song matches when its title, artists or album contain
/// the lowercased query.
fn find_matches(query: &str, item: &Item) -> bool {
    let Item::Track(track) = item else {
        return false;
    };
    find_fields(track)
        .into_iter()
        .any(|text| contains_ignore_case(text, query))
}

/// Normalizes ASCII whitespace to single spaces over a bounded prefix sufficient for
/// the episode row's two-line clamp, avoiding full-description work on every frame.
fn episode_description_preview(description: &str) -> String {
    const MAX_CHARS: usize = 512;
    const MAX_SCAN_CHARS: usize = 2048;
    let mut out = String::with_capacity(description.len().min(MAX_CHARS));
    let mut count = 0usize;
    let mut pending_space = false;
    for ch in description.chars().take(MAX_SCAN_CHARS) {
        if ch.is_ascii_whitespace() {
            if count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count + 1 >= MAX_CHARS {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= MAX_CHARS {
            break;
        }
        out.push(ch);
        count += 1;
    }
    out
}

impl Music {
    /// Whether the current page supports Find in playlist (a non-artist, non-episode collection).
    pub(in crate::app) fn can_find_in_playlist(&self) -> bool {
        !self.route.is_home()
            && !matches!(self.route, Route::Explore)
            && self.page.header.is_some()
            && !self.route.is_artist()
            && self.page_episode().is_none()
    }

    pub(in crate::app) fn open_playlist_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Render the first row so the find field can request its own scroll position.
        self.detail_list
            .state
            .scroll_to(gpui::ListOffset::default());
        if let Some(find) = &self.playlist_find {
            find.last_viewport.take();
            window.focus(&find.input.focus_handle(cx), cx);
            return;
        }
        let input = cx.new(|cx| {
            let mut input = SearchInput::new(cx);
            input.set_placeholder("Find on this page", cx);
            input.set_text_size(px(13.33));
            input
        });
        let subscription =
            cx.subscribe_in(
                &input,
                window,
                |view, input, event, window, cx| match event {
                    InputEvent::Changed => {
                        let query = input.read(cx).value().trim().to_lowercase();
                        let changed = view
                            .playlist_find
                            .as_ref()
                            .is_some_and(|find| find.filter.query != query);
                        if changed {
                            let total = view.rows.len();
                            let next_rows = view.playlist_find.as_mut().and_then(|find| {
                                find.last_viewport.take();
                                find.filter.update(
                                    query,
                                    &view.list_rows,
                                    total,
                                    |index| view.rows.shelf_item(&view.page.shelves, index),
                                    || view.rows.shelf_items(&view.page.shelves),
                                )
                            });
                            if let Some(rows) = next_rows {
                                view.list_rows = rows;
                                view.detail_list.reset(
                                    view.list_rows.len()
                                        + usize::from(view.detail_list.inline_header),
                                );
                            } else {
                                view.rebuild_rows();
                                view.detail_list
                                    .state
                                    .scroll_to(gpui::ListOffset::default());
                            }
                        }
                        view.content_view.update(cx, |_, cx| cx.notify());
                    }
                    InputEvent::Blur => view.close_playlist_find(window, cx),
                    InputEvent::Submit => {}
                },
            );
        window.focus(&input.focus_handle(cx), cx);
        // Lowercase the loaded songs once while Find is open.
        let filter = PlaylistFindFilter::default();
        let prepared = filter.prepared.clone();
        let tracks: Vec<_> = self
            .rows
            .shelf_items(&self.page.shelves)
            .map(|item| match item {
                Item::Track(track) => Some(track.clone()),
                _ => None,
            })
            .collect();
        let prepare = cx.background_executor().spawn(async move {
            let fields = tracks
                .into_iter()
                .map(|track| track.map(FindTrack::new))
                .collect();
            let _ = prepared.set(fields);
        });
        self.playlist_find = Some(PlaylistFind {
            input,
            filter,
            _prepare: prepare,
            last_viewport: Rc::default(),
            _subscription: subscription,
        });
        self.rebuild_rows();
        self.content_view.update(cx, |_, cx| cx.notify());
    }

    pub(in crate::app) fn close_playlist_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.playlist_find.take().is_some() {
            self.rebuild_rows();
            window.focus(&self.focus, cx);
            self.content_view.update(cx, |_, cx| cx.notify());
        }
    }

    /// The web's Find in playlist bar: a 28px field with a clear button,
    /// and Cancel beside it, right above the songs.
    pub(in crate::app) fn playlist_find_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let find = self.playlist_find.as_ref()?;
        let last_viewport = find.last_viewport.clone();
        let text = rgb(0xf1f1f1);
        let clear = find.filtering().then(|| {
            let input = find.input.clone();
            div()
                .id("playlist-find-clear")
                .role(Role::Button)
                .aria_label("Clear")
                .keyboard_control(self.theme)
                .size(px(24.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(icon("close", 16., text.into()))
                .on_click(cx.listener(move |_, _, window, cx| {
                    input.update(cx, |input, cx| {
                        input.set_value(String::new(), cx);
                        cx.emit(InputEvent::Changed);
                    });
                    window.focus(&input.focus_handle(cx), cx);
                }))
        });
        Some(
            div()
                .h(px(30.))
                .flex()
                .items_center()
                .gap(px(2.))
                .capture_key_down({
                    let last_viewport = last_viewport.clone();
                    move |event, _, _| {
                        if event.keystroke.key == "tab" {
                            last_viewport.take();
                        }
                    }
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(28.))
                        .pl(px(10.))
                        .pr(px(2.))
                        .rounded(px(13.))
                        .bg(gpui::white().opacity(0.15))
                        .flex()
                        .items_center()
                        .child(div().flex_1().min_w_0().child(find.input.clone()))
                        .children(clear),
                )
                .child(
                    div()
                        .id("playlist-find-cancel")
                        .role(Role::Button)
                        .aria_label("Cancel")
                        .keyboard_control(self.theme)
                        .h(px(24.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text)
                        .cursor_pointer()
                        .child("Cancel")
                        .on_click(
                            cx.listener(|view, _, window, cx| view.close_playlist_find(window, cx)),
                        ),
                )
                .child(
                    // At fractional scales, the padding above and below the field can differ by a pixel.
                    canvas(
                        move |mut bar, window, _| {
                            let size = window.content_mask().bounds.size;
                            // Requesting every frame would fight wheel scrolling.
                            if last_viewport.replace(size) != size {
                                let row = window.pixel_snap(px(PLAYLIST_ROW_HEIGHT));
                                bar.size.height = (bar.size.height + row).min(size.height);
                                window.request_autoscroll(bar);
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
    }

    pub(in crate::app) fn page_collection(&self) -> Option<Collection> {
        let id = self.route.collection_browse_id(self.account.is_some())?;
        if !["MPRE", "VL", "MPSP"]
            .iter()
            .any(|prefix| id.starts_with(prefix))
        {
            return None;
        }
        let header = self.page.header.as_ref()?;
        let mut details = header.collection.clone();
        details.editable |= self.page.editable;
        Some(Collection {
            id: id.to_owned(),
            title: self.page.title.clone(),
            subtitle: header.subtitle.clone(),
            thumbnail: header.thumbnail.clone(),
            details,
        })
    }

    pub(in crate::app) fn is_owned_playlist(&self, collection: &Collection) -> bool {
        if !collection.id.starts_with("VL") {
            return false;
        }
        if collection.details.editable || matches!(collection.id.as_str(), "VLLM" | "VLSE") {
            return true;
        }
        let on_page =
            self.route.collection_browse_id(self.account.is_some()) == Some(collection.id.as_str());
        if !on_page {
            return false;
        }
        if self.page.editable {
            return true;
        }
        let Some(account) = self.account.as_ref().map(|connection| &connection.account) else {
            return false;
        };
        let Some(header) = self.page.header.as_ref() else {
            return false;
        };
        let authored_by_user = |author: &str| {
            !author.is_empty()
                && (author == account.name
                    || (!account.handle.is_empty() && author == account.handle))
        };
        authored_by_user(&header.owner)
            || authored_by_user(
                &header
                    .artist
                    .iter()
                    .map(CreditRun::label)
                    .collect::<String>(),
            )
    }

    pub(super) fn page_episode(&self) -> Option<&Track> {
        if let Route::Browse(link) = &self.route
            && link.id.starts_with("MPED")
            && self.rows.len() == 1
            && let Some(Row::Track(track)) = self.row_item(0)
            && track.details.episode.is_some()
        {
            Some(track)
        } else {
            None
        }
    }

    pub(super) fn episode_notes(
        &self,
        track: &Track,
        inset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(episode) = &track.details.episode else {
            return div().into_any_element();
        };
        let layout = self.page_layout(window);
        let body = div()
            .w_full()
            .pl(px(inset))
            .pr(px(inset - hanging_space(14.)))
            // The web's notes start 17px into their shelf, which a stacked page
            // lowers by the header's lift.
            .pt(px(if layout.tier >= Tier::Wide {
                33. - layout.episode_lift()
            } else {
                17.
            }))
            .pb(px(40.))
            .whitespace_normal()
            .text_size(px(14.))
            .line_height(px(19.6))
            .text_color(self.theme.muted);
        let mut links = episode.description_links.clone();
        if links.is_empty() {
            return body
                .child(wrapping_text(episode.description.clone()))
                .into_any_element();
        }

        let row = if layout.tier >= Tier::Wide {
            layout.collection_columns().1
        } else {
            layout.column + 2. * layout.inset
        };
        let description = BrokenText::new(
            episode.description.clone().into(),
            &sized_style(14., window),
            px(row - 2. * inset),
            window,
        );
        for (range, _) in &mut links {
            *range = description.range(range.clone());
        }

        let focus = window.use_keyed_state(("episode-link-focus", self.list_id), cx, |_, _| {
            EpisodeLinkFocus::default()
        });
        let (focused, reveal) = focus.update(cx, |focus, cx| {
            focus.links.resize_with(links.len(), || {
                cx.focus_handle().tab_index(0).tab_stop(true)
            });
            let current = focus.links.iter().position(|link| link.is_focused(window));
            let reveal = current
                .filter(|_| current != focus.focused)
                .map(|index| links[index].0.start);
            focus.focused = current;
            (current, reveal)
        });
        let highlights = links.iter().enumerate().map(|(index, (range, _))| {
            let focused = Some(index) == focused;
            (
                range.clone(),
                HighlightStyle {
                    color: Some(if focused {
                        self.theme.bg
                    } else {
                        self.theme.text
                    }),
                    background_color: focused.then_some(self.theme.text),
                    ..Default::default()
                },
            )
        });
        let text = StyledText::new(description.text.clone()).with_highlights(highlights);
        let layout = text.layout().clone();
        let follow = {
            let track = Rc::new(track.clone());
            let music = cx.weak_entity();
            move |link: &EpisodeNoteLink, cx: &mut App| match link {
                EpisodeNoteLink::External(url) => cx.open_url(url.as_str()),
                EpisodeNoteLink::Timestamp(seconds) => {
                    let _ = music.update(cx, |view, cx| {
                        if view.play_from_timestamp(Some((*track).clone()), f64::from(*seconds), cx)
                            && !view.player_open
                        {
                            view.toggle_player_page(cx);
                        }
                    });
                }
                EpisodeNoteLink::Search(query) => {
                    let _ = music.update(cx, |view, cx| view.search_for(query.clone(), cx));
                }
            }
        };
        let controls = links
            .iter()
            .zip(&focus.read(cx).links)
            .enumerate()
            .map(|(index, ((range, link), handle))| {
                let label = description.text.get(range.clone()).unwrap_or_default();
                let link = link.clone();
                let follow = follow.clone();
                div()
                    .id(("episode-note-link", index))
                    .role(Role::Link)
                    .aria_label(label.to_owned())
                    .track_focus(handle)
                    .absolute()
                    .size(px(0.))
                    .on_click(move |_, _, cx| follow(&link, cx))
            })
            .collect::<Vec<_>>();
        #[cfg(all(test, unix))]
        crate::app::native_tests::keyboard::observe_episode_notes(&layout, cx);
        body.relative()
            .child(primary_text_links(
                "episode-notes",
                text,
                links,
                follow,
                window,
                cx,
            ))
            // Link controls share the text layout. Their focus is painted on the text itself.
            .children(controls)
            .when_some(reveal, |body, offset| {
                let list = self.detail_list.state.clone();
                body.on_children_prepainted(move |_, window, _| {
                    let Some(position) = layout.position_for_index(offset) else {
                        return;
                    };
                    // The list still holds a mutable borrow while laying out this row.
                    let list = list.clone();
                    window.on_next_frame(move |window, _| {
                        let viewport = list.viewport_bounds();
                        let top = viewport.top() + px(8.);
                        let bottom = (viewport.bottom() - px(28.)).max(top);
                        let distance = position.y - position.y.clamp(top, bottom);
                        if distance != px(0.) {
                            list.scroll_by(distance);
                            window.refresh();
                        }
                    });
                })
            })
            .into_any_element()
    }

    /// An album, playlist or podcast header: cover, title, metadata and actions.
    pub(in crate::app) fn page_heading(
        &mut self,
        edge: f32,
        layout: PageLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let text_size = layout.text_size();
        let small = text_size < 16.;
        let header = self.page.header.clone();
        let title = self.page.title.clone();
        let has_songs = self.row_items().any(|item| item.playable_track().is_some());
        let collection = self.page_collection();
        let upcoming = collection
            .as_ref()
            .is_some_and(|collection| collection.details.upcoming);
        let episode = self.page_episode().cloned();
        let podcast = self.route.is_podcast_show();
        let mut cover = None;
        let mut creator = None;
        let mut heading = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .w_full()
            .items_center()
            .text_center();
        if let Some(header) = header {
            let avatar = header.artist_thumbnail.as_deref().and_then(|url| {
                self.artwork.get(url, size(px(16.), px(16.))).map(|image| {
                    img(image)
                        .size(px(16.))
                        .flex_shrink_0()
                        .rounded_full()
                        .object_fit(ObjectFit::Cover)
                })
            });
            creator = (!header.artist.is_empty()).then(|| {
                let names = header
                    .artist
                    .iter()
                    .map(CreditRun::label)
                    .collect::<String>();
                full_text(div().id("collection-artist"), names, self.theme)
                    .max_w_full()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(text_size))
                    .line_height(relative(1.2))
                    // A show's host and an episode's show are grey on the web; an
                    // album's artist stays white.
                    .when(podcast || episode.is_some(), |strapline| {
                        strapline.text_color(rgb(0xaaaaaa))
                    })
                    // The web keeps 4px on both sides of the name.
                    .when(avatar.is_some(), |strapline| strapline.mr(px(4.)))
                    .children(avatar)
                    .child(self.linked_text(header.artist, cx))
            });
            if let Some(url) = header.thumbnail {
                // The web sizes 16:9 art, an episode's or a playlist's led by a
                // video, by tier beside the tracks. Above them an episode's is
                // 128px tall and a playlist's as tall as a cover, within the web's
                // 500px column less 8px each side.
                let wide = episode.is_some() || header.wide_thumbnail;
                let width = match (wide, episode.is_some(), layout.tier) {
                    (false, _, _) => edge,
                    (true, _, Tier::Huge) => 317.,
                    (true, _, Tier::Large) => 245.,
                    (true, _, Tier::Wide) => 264.,
                    (true, true, _) => 128. * 16. / 9.,
                    (true, false, _) => {
                        (edge * 16. / 9.).min((layout.column + layout.inset * 2.).min(500.) - 16.)
                    }
                };
                let height = if wide { width * 9. / 16. } else { edge };
                let size = size(px(width), px(height));
                cover = Some(match self.artwork.get(&url, size) {
                    Some(image) => HeaderCover {
                        image,
                        cover: Cover {
                            url,
                            title: title.clone(),
                            size,
                        },
                        music: cx.weak_entity(),
                    }
                    .into_any_element(),
                    None => div()
                        .w(size.width)
                        .h(size.height)
                        .rounded(px(12.))
                        .bg(self.theme.raised)
                        .into_any_element(),
                });
            }
            if let Some(track) = &episode
                && let Some(episode) = &track.details.episode
            {
                let stats = [&episode.subtitle, &episode.duration_text]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" • ");
                heading = heading.child(
                    div()
                        .flex()
                        .text_size(px(text_size))
                        .line_height(relative(1.2))
                        .text_color(self.theme.muted)
                        .when(track.details.live, |line| {
                            line.child(live_badge().mr(px(6.)))
                        })
                        .when(!stats.is_empty(), |line| {
                            line.child(div().min_w_0().child(text!(left_to_right(stats))))
                        }),
                );
            }
            // Roboto sets about 4% wider than the web's YouTube Sans, so the
            // title gets that much more room for the part Roboto draws, to wrap
            // at the same words. Both draw CJK and other scripts in the same
            // system fallback fonts, so those get none.
            // Albums and playlists cap titles at 28px and two lines; podcast
            // shows and episodes scale with the viewport and allow four lines.
            let podcast_page = podcast || episode.is_some();
            let title_size = if podcast_page {
                layout.heading_size()
            } else {
                layout.heading_size().min(28.)
            };
            let title_lines = if podcast_page { 4 } else { 2 };
            heading = heading.child(
                full_text(div().id("collection-title"), title.clone(), self.theme)
                    .role(Role::Heading)
                    .aria_level(1)
                    .aria_label(title.clone())
                    .w(relative(
                        1. + 0.04 * self.roboto_share(&title, title_size, window),
                    ))
                    .text_size(px(title_size))
                    .line_height(relative(1.2))
                    .font_weight(FontWeight::BOLD)
                    .child(ClampedText::new(left_to_right(title), title_lines)),
            );
            if !header.owner.is_empty() {
                let avatar = header.owner_thumbnail.as_deref().map(|url| {
                    match self.artwork.get(url, size(px(24.), px(24.))) {
                        Some(image) => img(image)
                            .size(px(24.))
                            .rounded_full()
                            .object_fit(ObjectFit::Cover)
                            .into_any_element(),
                        None => div()
                            .size(px(24.))
                            .rounded_full()
                            .bg(self.theme.raised)
                            .into_any_element(),
                    }
                });
                heading = heading.child(
                    div()
                        .when(avatar.is_some(), |owner| owner.h(px(32.)))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .children(avatar)
                        .child(left_to_right(header.owner))
                        .map(|owner| {
                            let Some(link) = header.owner_link else {
                                return owner.into_any_element();
                            };
                            owner
                                .id("collection-owner")
                                .role(Role::Link)
                                .aria_label(link.title.clone())
                                .keyboard_control(self.theme)
                                .cursor_pointer()
                                .page_link(Route::Browse(link.clone()), cx)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.navigate(Route::Browse(link.clone()), cx)
                                }))
                                .into_any_element()
                        }),
                );
            }
            if episode.is_none() && (!header.subtitle.is_empty() || !header.stats.is_empty()) {
                heading = heading.child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .items_center()
                        .when(!small && creator.is_some(), |lines| {
                            lines.mt(px(LOST_LINE_FRACTIONS))
                        })
                        .text_size(px(text_size))
                        .line_height(relative(1.2))
                        .text_color(self.theme.muted)
                        .when(!header.subtitle.is_empty(), |d| {
                            d.child(self.byline(
                                header.collection.explicit,
                                vec![CreditRun::Plain(header.subtitle)],
                                text_size,
                                cx,
                            ))
                        })
                        .when(!header.stats.is_empty(), |d| {
                            d.child(
                                div()
                                    .w_full()
                                    .when(small, |stats| stats.mt(px(-1.)))
                                    .one_line()
                                    .child(text!(left_to_right(header.stats))),
                            )
                        }),
                );
            }
        }
        if episode.is_none() && !self.page.description.is_empty() {
            // The web shows line breaks as spaces until the text is opened.
            let words: Vec<_> = self.page.description.split_whitespace().collect();
            let description = words.join(" ");
            let description = div()
                .id("page-description")
                .role(Role::Button)
                .aria_label(self.page.description.clone())
                .keyboard_control(self.theme)
                .flex_1()
                .min_w_0()
                .hanging_space(text_size)
                .text_size(px(text_size))
                .text_color(self.theme.muted)
                .line_height(relative(1.2))
                .overflow_hidden()
                .when(podcast, |description| {
                    description
                        .text_color(self.theme.text)
                        .line_height(relative(1.4))
                })
                .cursor_pointer()
                .child(ClampedText::hanging(&description, 2))
                .on_click(cx.listener(move |view, _, window, cx| {
                    let description = Overlay::Description {
                        title: podcast.then(|| view.page.title.clone()),
                        text: view.page.description.clone(),
                        links: view
                            .page
                            .header
                            .as_ref()
                            .map(|header| {
                                header
                                    .description_links
                                    .iter()
                                    .map(|(range, url)| {
                                        (
                                            range.clone(),
                                            url.clone(),
                                            cx.focus_handle().tab_stop(true),
                                        )
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    };
                    view.open_overlay(description, window, cx);
                }));
            heading = heading.child(
                div()
                    .w_full()
                    // The web narrows a show's description on phones.
                    .when(podcast && layout.window < 616., |text| {
                        text.w(px(layout.window * 0.85))
                    })
                    .flex()
                    .when(small && podcast, |text| text.mt(px(-0.6)))
                    .when(!small && !podcast, |text| text.mt(px(LOST_LINE_FRACTIONS)))
                    .child(description),
            );
        }
        let playlist_shuffle = collection
            .as_ref()
            .and_then(|collection| collection.details.playlist_shuffle);
        let mut actions = div()
            .flex()
            .items_center()
            .when(!podcast && !upcoming, |actions| actions.flex_wrap())
            .gap(px(
                if playlist_shuffle.is_some() || podcast || episode.is_some() || upcoming {
                    16.
                } else {
                    32.
                },
            ))
            .mt(px(8.))
            // The header's odd width there puts the buttons on half pixels.
            .when(layout.tier == Tier::Large, |actions| actions.pl(px(1.)))
            .justify_center();
        if let Some(shuffled) = playlist_shuffle {
            let theme = self.theme;
            let (ink, background) = if shuffled {
                (theme.bg, theme.text)
            } else {
                (theme.text, gpui::white().opacity(0.1))
            };
            actions = actions.child(self.play_all_button(true, cx)).child(
                icon_button("playlist-shuffle", icon("shuffle", 24., ink), None, theme)
                    .aria_label("Shuffle")
                    .aria_toggled(shuffled.into())
                    .bg(background)
                    .keyboard_control(theme)
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(shuffled) = view
                            .page
                            .header
                            .as_mut()
                            .and_then(|header| header.collection.playlist_shuffle.as_mut())
                        {
                            *shuffled = !*shuffled;
                            cx.notify();
                        }
                    })),
            );
        }
        let collection = if upcoming {
            actions = actions.children(
                collection
                    .iter()
                    .flat_map(|album| self.upcoming_album_buttons(album, cx)),
            );
            None
        } else {
            collection
        };
        if let Some(collection) = collection.as_ref() {
            if podcast {
                let shared = collection.clone();
                actions = actions.child(
                    button("share-podcast", "menu-share", "Share", self.theme)
                        .size(px(36.))
                        .bg(self.theme.panel)
                        .keyboard_control(self.theme)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.share_collection(&shared, window, cx);
                        })),
                );
            }
            if !self.is_owned_playlist(collection) {
                let selected = collection.clone();
                let saved = self.is_saved(collection);
                let filled = podcast && !saved;
                let (foreground, background, hover) = if filled {
                    // Unlike the buttons beside it, the web's doesn't change under the pointer.
                    (rgb(0x030303).into(), gpui::white(), gpui::white())
                } else if podcast {
                    (self.theme.text, self.theme.panel, self.theme.raised)
                } else {
                    let fill = gpui::white().opacity(0.1);
                    (self.theme.text, fill, fill)
                };
                let label = if saved {
                    "Remove from library"
                } else {
                    "Save to library"
                };
                actions =
                    actions.child(
                        icon_button(
                            "save-collection",
                            icon(
                                if saved { "bookmark-filled" } else { "bookmark" },
                                if podcast { 24. } else { 18. },
                                foreground,
                            ),
                            hover,
                            self.theme,
                        )
                        .when(podcast, |button| button.hint(label, self.theme))
                        .aria_label(label)
                        .bg(background)
                        // The web's focus lightens this button's own fill.
                        .focus_visible(|style| style.bg(gpui::white().opacity(0.19)))
                        .text_color(foreground)
                        .when(podcast, |button| {
                            button
                                .keyboard_control(self.theme)
                                .w_auto()
                                .h(px(36.))
                                .px(px(22.5))
                                .gap(px(8.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(if saved {
                                    "Saved to library"
                                } else {
                                    "Save to library"
                                })
                        })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.save_collection(selected.clone(), cx)
                        })),
                    );
            }
        }
        if let Some(track) = episode.as_ref() {
            let signed_in = self.account.is_some();
            let saved = signed_in
                && track
                    .details
                    .episode
                    .as_ref()
                    .and_then(|episode| episode.saved_for_later)
                    .unwrap_or(false);
            let pending = signed_in && self.pending_mutations.contains_key(&track.id);
            let glyph = if saved {
                "playlist-add-check"
            } else {
                "add-circle"
            };
            let label = if saved {
                "Remove from Episodes for Later"
            } else {
                "Save to Episodes for Later"
            };
            // Unlike the menu beside it, the web's button doesn't lighten on hover.
            let fill = self.theme.panel;
            let button = icon_button(
                "episode-save",
                icon(glyph, 18., self.theme.text),
                fill,
                self.theme,
            )
            .hint(label, self.theme)
            .size(px(36.))
            .bg(fill)
            .keyboard_control(self.theme);
            let button = if signed_in {
                let track = track.clone();
                button
                    .when(pending, |button| button.opacity(0.6).cursor_default())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if !view.pending_mutations.contains_key(&track.id) {
                            view.mutate(
                                Mutation::EpisodeForLater {
                                    track: track.clone(),
                                    save: !saved,
                                },
                                cx,
                            );
                        }
                    }))
            } else {
                // The web's "Save to Episodes for Later" asks a guest to sign in, from under the button.
                let bounds = Rc::new(Cell::new(Bounds::default()));
                let measured = bounds.clone();
                button
                    .child(
                        canvas(move |rect, _, _| measured.set(rect), |_, _, _, _| {})
                            .absolute()
                            .inset_0(),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        let button = bounds.get();
                        view.open_sign_in_prompt(SignInPrompt::SaveToLibrary, window, cx);
                        if let Some(overlay) = &mut view.overlay {
                            overlay.placement = Some(OverlayPlacement::Pointer(point(
                                button.left(),
                                button.bottom(),
                            )));
                        }
                    }))
            };
            actions = actions.child(button);
        }
        if has_songs && !podcast && playlist_shuffle.is_none() {
            actions = actions.child(self.play_all_button(false, cx));
        }
        if let Some(collection) = collection {
            let open = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                view.open_collection_menu(collection.clone(), window, cx);
            };
            let menu = if podcast {
                self.menu_button("collection-header-menu", cx, open)
                    .size(px(36.))
                    .bg(self.theme.panel)
            } else {
                self.menu_trigger(
                    "collection-header-menu",
                    gpui::white().opacity(0.28),
                    cx,
                    open,
                )
                .aria_label("Action menu")
                .bg(gpui::white().opacity(0.1))
            };
            actions = actions.child(menu);
        }
        if let Some(track) = episode {
            actions = actions.child(
                self.menu_button("episode-menu", cx, move |view, window, cx| {
                    view.open_track_menu(track.clone(), None, window, cx);
                })
                .size(px(36.))
                .bg(self.theme.panel),
            );
        } else if self.rows.len() == 1
            && let Some(Row::Track(track)) = self.row_item(0)
            && track
                .details
                .episode
                .as_ref()
                .is_some_and(|episode| !episode.chapters.is_empty())
        {
            let track = track.clone();
            actions = actions.child(
                div()
                    .id("page-chapters")
                    .role(Role::Button)
                    .aria_label("Chapters")
                    .keyboard_control(self.theme)
                    .px(px(12.))
                    .py(px(10.))
                    .cursor_pointer()
                    .child("Chapters")
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_overlay(
                            Overlay::Chapters(Box::new(track.as_ref().clone())),
                            window,
                            cx,
                        );
                    })),
            );
        }
        if self.account.is_some() && self.page.editable {
            actions = actions
                .child(
                    filter_chip("edit-playlist", "Edit playlist", false, self.theme).on_click(
                        cx.listener(|view, _, window, cx| {
                            view.playlist_form(true, Vec::new(), window, cx)
                        }),
                    ),
                )
                .child(
                    filter_chip("delete-playlist", "Delete", false, self.theme).on_click(
                        cx.listener(|view, _, window, cx| view.delete_playlist_prompt(window, cx)),
                    ),
                );
        }
        if self.account.is_some()
            && matches!(
                self.route,
                Route::Saved | Route::Library(Section::Playlists)
            )
        {
            actions = actions.child(
                filter_chip("new-playlist", "New playlist", false, self.theme).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.playlist_form(false, Vec::new(), window, cx)
                    }),
                ),
            );
        }
        let heading = self.reveal_on_tab(
            ("heading-focus", self.list_id),
            heading.child(actions),
            window,
            cx,
        );
        match cover {
            Some(cover) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(16.))
                .child(
                    self.reveal_on_tab(
                        ("cover-focus", self.list_id),
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(16.))
                            .children(creator)
                            .child(cover),
                        window,
                        cx,
                    ),
                )
                .child(heading)
                .into_any_element(),
            None => div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .children(creator)
                .child(heading)
                .into_any_element(),
        }
    }

    pub(super) fn show_episode_row(
        &mut self,
        row: usize,
        index: usize,
        inset: f32,
        text_size: f32,
        track: &Track,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(episode) = track.details.episode.as_deref() else {
            return div().into_any_element();
        };
        let group = "show-episode";
        let [play_focus, title_focus, menu_focus] = std::array::from_fn(|control| {
            self.detail_list
                .episode_focus
                .handle(row * EPISODE_CONTROLS + control, cx)
        });
        let image = track
            .thumbnail
            .as_deref()
            .and_then(|url| self.artwork.get(url, size(px(48.), px(27.))));
        let art = div()
            .w(px(48.))
            .h(px(27.))
            .picture(image, 4., self.theme.raised)
            .when(text_size >= 16., |frame| frame.mt(px(1.)));
        // The web darkens the whole 48px square around the 16:9 thumbnail on hover.
        let play = div()
            .id(("show-episode-play", index))
            .keyboard_control(self.theme)
            .track_focus(&play_focus)
            .size(px(48.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .child(art);
        let play = self.episode_play_button(play, track, index, group, cx);
        let link = BrowseLink::new(format!("MPED{}", track.id), track.title.clone());
        let title = div().id(("show-episode-title", index));
        let title = full_text(title, track.title.clone(), self.theme)
            .role(Role::Link)
            .aria_label(track.title.clone())
            .keyboard_control(self.theme)
            .track_focus(&title_focus)
            .flex_1()
            .min_w_0()
            .pb(px(2.))
            .hanging_space(text_size)
            .text_size(px(text_size))
            .line_height(relative(1.2))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .hover(|title| title.underline())
            .child(ClampedText::hanging_title(&track.title, 2))
            .page_link(Route::Browse(link.clone()), cx)
            .on_click(cx.listener(move |view, _, _, cx| {
                view.navigate(Route::Browse(link.clone()), cx);
            }));
        let released = track.details.byline.clone().unwrap_or_default();
        let duration = if released.is_empty() || episode.duration_text.is_empty() {
            episode.duration_text.clone()
        } else {
            format!(" • {}", episode.duration_text)
        };
        div()
            .w_full()
            .px(px(inset))
            .child(
                div()
                    .id(("show-episode", index))
                    .group(group)
                    .relative()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            view.open_item_menu(index, window, cx);
                        }),
                    )
                    .border_b_1()
                    .border_color(self.theme.border)
                    .h(px(167.))
                    .px(px(8.))
                    .pt(px(16.))
                    .child(
                        div()
                            .h(px(48.))
                            .mb(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .child(play)
                            .child(title),
                    )
                    .when(!episode.description.is_empty(), |row| {
                        // Like the web's `white-space: normal`, line breaks run on
                        // as spaces so the two lines fill instead of ending at the
                        // first paragraph.
                        let description = episode_description_preview(&episode.description);
                        row.child(
                            div()
                                .mb(px(if text_size < 16. { 15.4 } else { 16. }))
                                .text_size(px(text_size))
                                .line_height(relative(1.2))
                                .hanging_space(text_size)
                                .text_color(self.theme.muted)
                                .id(("show-episode-description", index))
                                .child(ClampedText::hanging(&description, 2))
                                .spoken(description),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .text_size(px(14.))
                            .line_height(px(19.))
                            .text_color(self.theme.muted)
                            .when(track.details.live, |line| {
                                line.child(live_badge().mr(px(6.)))
                            })
                            .child(div().text_color(rgb(0xaaaaaa)).child(text!(
                                id = ("show-episode-released", index),
                                left_to_right(released)
                            )))
                            .child(text!(
                                id = ("show-episode-duration", index),
                                left_to_right(duration)
                            )),
                    )
                    // Like the web, the menu floats over the title's end rather
                    // than taking width from it.
                    .child(
                        self.episode_menu("show-episode-menu", index, group, cx)
                            .track_focus(&menu_focus)
                            .top(px(16.)),
                    ),
            )
            .into_any_element()
    }

    pub(in crate::app) fn move_episode_focus(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(current) = self.detail_list.episode_focus.focused(window) else {
            return false;
        };
        let next = if reverse {
            current.checked_sub(1)
        } else {
            Some(current + 1)
        };
        let Some(next) = next else { return false };
        let Some(ListRow::Item(index)) = self.list_rows.get(next / EPISODE_CONTROLS) else {
            return false;
        };
        if !self
            .row_at(*index)
            .track()
            .is_some_and(|track| track.details.episode.is_some())
        {
            return false;
        }
        self.detail_list.episode_focus.focus(next, window, cx);
        self.reveal_episode_focus(window, cx);
        true
    }

    pub(in crate::app) fn reveal_episode_focus(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(control) = self.detail_list.episode_focus.focused(window) else {
            return;
        };
        let row = control / EPISODE_CONTROLS + usize::from(self.detail_list.inline_header);
        let list = &self.detail_list.state;
        if list.bounds_for_item(row).is_some() {
            list.scroll_to_reveal_item(row);
        } else {
            list.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            });
        }
        cx.notify();
    }

    /// Whether the queue was started from this page's album or playlist, in either order.
    fn queue_from_page(&self) -> bool {
        self.route
            .collection_browse_id(self.account.is_some())
            .is_some_and(|id| {
                let header = self.page.header.as_ref();
                let playlist = header.and_then(|header| header.collection.playlist_id.as_deref());
                self.queue_plays(id, playlist)
            })
    }

    /// Whether the song in the player, or the queue about to replace it, belongs to the
    /// album or playlist `id`, whose songs play as `playlist`. Autoplay's songs don't.
    pub(in crate::app) fn queue_plays(&self, id: &str, playlist: Option<&str>) -> bool {
        let pending = self
            .pending_playback_query()
            .is_some_and(PlaybackQuery::replaces_queue);
        let queue = &self.library.queue;
        let current = queue
            .current()
            .and_then(|track| track.details.watch.as_ref()?.playlist_id());
        if let (false, Some(playlist), Some(current)) = (pending, playlist, current) {
            return playlist == current;
        }
        if let Some(playing) = self.collection_playback() {
            return playing.id() == id;
        }
        if pending {
            return false;
        }
        if let Some(source) = queue.source.as_ref().and_then(|source| source.browse_id()) {
            return source == id;
        }
        // Complete cached playlists have neither a continuation nor playback actions.
        queue.playing_from.is_some()
            && self
                .playing_page_track()
                .and_then(|track| track.details.playlist_row.as_ref())
                .is_some_and(|(source, _)| source.as_ref() == id)
    }

    /// What the header of an album that isn't out yet offers instead of Play.
    fn upcoming_album_buttons(
        &self,
        album: &Collection,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let theme = self.theme;
        let fill = gpui::white().opacity(0.1);
        let round = |id, glyph, label| {
            icon_button(id, icon(glyph, 24., theme.text), fill, theme)
                .aria_label(label)
                .bg(fill)
                .keyboard_control(theme)
        };
        let mix = PlaybackQuery::mix(album).map(|query| {
            round("album-mix", "mix", "Mix")
                .queue_press(query.clone(), cx)
                .on_click(cx.listener(move |view, _, _, cx| view.start_queue(query.clone(), cx)))
        });
        let (glyph, label, ink, background) = if self.is_saved(album) {
            ("bookmark-filled", "Pre-saved", theme.text, fill)
        } else {
            ("bookmark", "Pre-save", rgb(0x030303).into(), gpui::white())
        };
        let saved = album.clone();
        let save = icon_button("save-collection", icon(glyph, 24., ink), background, theme)
            .aria_label(label)
            .bg(background)
            .text_color(ink)
            .keyboard_control(theme)
            .w(px(166.))
            .h(px(36.))
            .gap(px(8.))
            .font_weight(FontWeight::MEDIUM)
            .child(label)
            .on_click(cx.listener(move |view, _, _, cx| view.save_collection(saved.clone(), cx)));
        let shared = album.clone();
        let share = round("album-share", "menu-share", "Share").on_click(
            cx.listener(move |view, _, window, cx| view.share_collection(&shared, window, cx)),
        );
        mix.into_iter()
            .chain([save, share])
            .map(|button| button.flex_shrink_0())
            .collect()
    }

    fn play_all_button(&self, compact: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        // While this page's songs play, the web turns Play into Pause.
        let playing = self.queue_from_page()
            && self.transport().status == media_controls::PlaybackStatus::Playing;
        let (glyph_name, label) = if playing {
            ("pause", "Pause")
        } else {
            ("play", "Play")
        };
        let (edge, glyph, background, foreground) = if compact {
            (40., 24., gpui::white().opacity(0.1), self.theme.text)
        } else {
            (64., 32., self.theme.text, self.theme.bg)
        };
        let rested = Rc::new(Destination::PagePlay);
        div()
            .id("play-all")
            .role(Role::Button)
            .keyboard_control(self.theme)
            .size(px(edge))
            .rounded_full()
            .bg(background)
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .aria_label(label)
            .when(
                self.route
                    .collection_browse_id(self.account.is_some())
                    .is_none(),
                |button| {
                    button
                        .hover(|style| style.bg(rgb(0xe0e0e0)))
                        .hint(label, self.theme)
                },
            )
            .child(icon(glyph_name, glyph, foreground))
            .on_mouse_move(cx.listener(move |view, _, _, _| view.touch(&rested)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, _| view.press_page()),
            )
            .on_click(cx.listener(|view, _, _, cx| view.play_page(cx)))
    }

    /// Starts finding the first song's stream when [`Self::play_page`] would play it.
    fn press_page(&self) {
        if self.queue_from_page() {
            return;
        }
        if let Some(query) = self.page_shuffle() {
            self.press_queue(&query);
        } else if let Some(first) = self.row_items().find_map(Row::playable_track) {
            self.press_song(&first.id);
        }
    }

    /// [`Self::press_page`] for a pointer that rests on Play. A queue names its first song
    /// once it arrives.
    pub(in crate::app) fn rest_page(&self) -> Option<async_channel::Receiver<String>> {
        if self.queue_from_page() {
            return None;
        }
        if let Some(query) = self.page_shuffle() {
            return self.rest_queue(query);
        }
        self.press_page();
        None
    }

    pub(in crate::app) fn play_page(&mut self, cx: &mut Context<Self>) {
        if self.queue_from_page() {
            self.toggle_play(cx);
        } else if let Some(query) = self.page_shuffle() {
            self.start_queue(query, cx);
        } else {
            self.replace_page_queue(0, cx);
        }
    }

    /// The shuffled queue Play starts for a playlist set to shuffle.
    fn page_shuffle(&self) -> Option<PlaybackQuery> {
        let collection = self.page_collection()?;
        (collection.details.playlist_shuffle == Some(true))
            .then(|| PlaybackQuery::collection(&collection, PlaybackOrder::Shuffled))
            .flatten()
    }

    /// The title of a page without a collection header, such as Charts with
    /// its country menu. Explore's pages have no play button on the web.
    pub(in crate::app) fn browse_heading(
        &mut self,
        layout: PageLayout,
        cx: &mut Context<Self>,
    ) -> Div {
        let (title_size, title_line) = layout.title();
        let play = !matches!(self.route, Route::Browse(_))
            && self.row_items().any(|item| matches!(item, Row::Track(_)));
        let country = self
            .page
            .countries
            .iter()
            .find(|choice| choice.selected)
            .map(|choice| choice.label.clone())
            .or_else(|| (!self.page.countries.is_empty()).then(|| "Country".into()));
        div()
            .px(px(layout.inset))
            .pt(px(16.))
            // The web leaves 24px under the country menu.
            .pb(px(if country.is_some() { 24. } else { 16. }))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(16.))
            .child(
                // The web's title is a Tab stop as wide as the page.
                div()
                    .id("page-title")
                    .role(Role::Heading)
                    .aria_level(1)
                    .aria_label(self.page.title.clone())
                    .keyboard_control(self.theme)
                    .self_stretch()
                    .text_size(px(title_size))
                    .line_height(px(title_line))
                    .font_weight(FontWeight::BOLD)
                    .child(wrapping_text(left_to_right(self.page.title.clone()))),
            )
            .when(play, |heading| {
                heading.child(self.play_all_button(false, cx))
            })
            .when_some(country, |heading, country| {
                let bounds = Rc::new(Cell::new(Bounds::default()));
                let measured = bounds.clone();
                heading.child(
                    menu_chip("chart-country", country, self.theme)
                        .relative()
                        .child(
                            // Out over the chip's 1px border: the web opens the menu
                            // from the chip's outer edge.
                            canvas(move |rect, _, _| measured.set(rect), |_, _, _, _| {})
                                .absolute()
                                .top(px(-1.))
                                .right(px(-1.))
                                .bottom(px(-1.))
                                .left(px(-1.)),
                        )
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.country_picker(window, cx);
                            if let Some(overlay) = &mut view.overlay {
                                overlay.placement = Some(OverlayPlacement::Button(bounds.get()));
                            }
                        })),
                )
            })
    }

    /// A playlist's Sort button above its songs, with the web's menu below
    /// it. Editable playlists leave it out so a reorder never applies to a
    /// sorted view.
    pub(in crate::app) fn playlist_sort(&self, cx: &mut Context<Self>) -> Option<Div> {
        let podcast = self.page.podcast.as_ref();
        if self.page.editable
            || self.page.playlist_sort.is_empty()
            || (self.rows.is_empty() && podcast.is_none())
        {
            return None;
        }
        let theme = self.theme;
        let text = rgb(0xf1f1f1);
        let sort_name = podcast.and_then(|_| {
            self.page
                .playlist_sort
                .iter()
                .find(|choice| choice.selected)
        });
        let button = if let Some(sort_name) = sort_name {
            menu_chip("playlist-sort", sort_name.label.clone(), theme)
                .h(px(32.))
                .pl(px(12.))
                .pr(px(6.))
                .gap(px(6.))
                .border_0()
                .rounded(px(8.))
                .font_weight(FontWeight::NORMAL)
        } else {
            div()
                .id("playlist-sort")
                .role(Role::Button)
                .aria_label("Sort")
                .keyboard_control(theme)
                .h(px(24.))
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(text)
                .cursor_pointer()
                .active(|style| style.bg(rgba(0xaaaaaa40)))
                .child(icon("sort", 24., text.into()))
                .child("Sort")
        };
        let anchor = self.page_sort_menu(PageSort::Playlist, button, &self.page.playlist_sort, cx);
        if let Some(podcast) = podcast {
            return Some(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(12.))
                    .py(px(6.))
                    .child(anchor)
                    .children(podcast.chips.iter().enumerate().map(|(index, chip)| {
                        let reload = chip.reload.clone();
                        filter_chip(
                            ("podcast-filter", index),
                            chip.label.clone(),
                            chip.selected,
                            theme,
                        )
                        .aria_toggled(chip.selected.into())
                        .h(px(32.))
                        .when(!chip.selected, |chip| chip.bg(gpui::white().opacity(0.1)))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(reload) = &reload {
                                view.request(Query::Reload(reload.clone()), cx);
                            }
                        }))
                    })),
            );
        }
        // The web lines the button up with the songs' thumbnails, 18px above them.
        Some(div().pl(px(16.)).pb(px(18.)).child(anchor))
    }
}

impl Music {
    /// How much of a bold `title`'s width Roboto draws, rather than the system
    /// fonts it falls back to for scripts it doesn't cover.
    fn roboto_share(&self, title: &str, size: f32, window: &Window) -> f32 {
        if title.is_ascii() {
            return 1.;
        }
        let bits = size.to_bits();
        if let Some((cached_title, cached_bits, share)) =
            self.detail_list.roboto_share_cache.borrow().as_ref()
            && *cached_bits == bits
            && cached_title == title
        {
            return *share;
        }
        let share = compute_roboto_share(title, size, window);
        *self.detail_list.roboto_share_cache.borrow_mut() = Some((title.to_owned(), bits, share));
        share
    }
}

fn compute_roboto_share(title: &str, size: f32, window: &Window) -> f32 {
    let font = Font {
        weight: FontWeight::BOLD,
        ..roboto()
    };
    let roboto = window.text_system().resolve_font(&font);
    let run = TextRun {
        len: title.len(),
        font,
        ..Default::default()
    };
    let line = window
        .text_system()
        .shape_line(title.to_owned().into(), px(size), &[run], None);
    let glyphs: Vec<_> = line
        .runs
        .iter()
        .flat_map(|run| {
            run.glyphs
                .iter()
                .map(|glyph| (run.font_id, glyph.position.x))
        })
        .collect();
    let ends = glyphs.iter().skip(1).map(|&(_, x)| x).chain([line.width]);
    let roboto_width: f32 = glyphs
        .iter()
        .zip(ends)
        .filter(|((font_id, _), _)| *font_id == roboto)
        .map(|(&(_, start), end)| f32::from(end - start))
        .sum();
    if line.width > px(0.) {
        roboto_width / f32::from(line.width)
    } else {
        1.
    }
}

#[cfg(test)]
mod tests {
    use super::{FindTrack, PlaylistFindFilter, episode_description_preview, find_matches};
    use crate::{
        app::ListRow,
        catalog::{Item, Track},
    };
    use std::cell::Cell;

    fn track(id: &str, title: &str, artist: &str, album: Option<&str>) -> Item {
        Item::from(Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.map(Into::into),
            duration: None,
            thumbnail: None,
            details: Default::default(),
        })
    }

    #[test]
    fn find_in_playlist_matches_title_artist_or_album_ignoring_case() {
        let song = track(
            "abcdefghijk",
            "Old Time Rock & Roll",
            "Bob Seger & The Silver Bullet Band",
            Some("Stranger In Town"),
        );
        for query in ["rock", "seger", "stranger in", "old time", ""] {
            assert!(find_matches(query, &song), "{query}");
        }
        assert!(!find_matches("hurricane", &song));
        assert!(!find_matches(
            "old time rock & roll and then some more text",
            &song
        ));
    }

    #[test]
    fn find_in_playlist_matches_unicode_case_insensitively() {
        let song = track("unicode1", "CAFÉ DEL MAR", "Björk", Some("ÜBER"));
        assert!(find_matches("café", &song));
        assert!(find_matches("björk", &song));
        assert!(find_matches("über", &song));
        assert!(find_matches("mar", &song));
        assert!(!find_matches("cafe", &song));
    }

    #[test]
    fn playlist_find_tracks_replacements_while_the_field_is_open() {
        let first = track("1", "Café", "One", None);
        let second = track("2", "Late", "Two", None);
        let mut filter = PlaylistFindFilter {
            query: "café".into(),
            ..Default::default()
        };
        let before = filter.filtered_rows([&first, &second].into_iter());
        assert!(matches!(before.as_slice(), [ListRow::Item(0)]));
        filter.prepared.get_or_init(|| {
            [&first, &second]
                .into_iter()
                .map(|item| item.playable_track().cloned().map(FindTrack::new))
                .collect()
        });
        let after = filter.filtered_rows([&first, &second].into_iter());
        assert!(matches!(after.as_slice(), [ListRow::Item(0)]));

        let edited = track("1", "Late", "One", None);
        let changed = filter.filtered_rows([&edited, &first].into_iter());
        assert!(matches!(changed.as_slice(), [ListRow::Item(1)]));
        filter.query = "café one".into();
        assert!(!filter.matches(0, &first), "matches cannot span two fields");
    }

    #[test]
    fn playlist_find_narrows_existing_matches_when_query_extends_over_same_count() {
        let items = vec![
            track("1", "Starlight", "Muse", Some("Black Holes")),
            track("2", "Starboy", "The Weeknd", Some("Starboy")),
            track("3", "Dreams", "Fleetwood Mac", Some("Rumours")),
            track("4", "Stairway to Heaven", "Led Zeppelin", None),
        ];
        let mut filter = PlaylistFindFilter::default();

        let indices = |rows: &[ListRow]| -> Vec<usize> {
            rows.iter()
                .filter_map(|row| match *row {
                    ListRow::Item(index) => Some(index),
                    _ => None,
                })
                .collect()
        };

        let full_scans = Cell::new(0usize);
        let indexed_checks = Cell::new(0usize);
        let mut rows = filter
            .update(
                "sta".into(),
                &[],
                items.len(),
                |i| {
                    indexed_checks.set(indexed_checks.get() + 1);
                    items.get(i)
                },
                || {
                    full_scans.set(full_scans.get() + 1);
                    items.iter()
                },
            )
            .unwrap();
        assert_eq!(full_scans.get(), 1);
        assert_eq!(indexed_checks.get(), 0);
        assert_eq!(indices(&rows), vec![0, 1, 3]);

        // Extending the query ("sta" -> "star") narrows only the 3 previous matches.
        rows = filter
            .update(
                "star".into(),
                &rows,
                items.len(),
                |i| {
                    indexed_checks.set(indexed_checks.get() + 1);
                    items.get(i)
                },
                || {
                    full_scans.set(full_scans.get() + 1);
                    items.iter()
                },
            )
            .unwrap();
        assert_eq!(full_scans.get(), 1, "must not rescan the full playlist");
        assert_eq!(
            indexed_checks.get(),
            3,
            "must inspect only previous matches"
        );
        assert_eq!(indices(&rows), vec![0, 1]);

        // Extending to a non-matching query returns EmptyPlaylist without rescanning.
        rows = filter
            .update(
                "starz".into(),
                &rows,
                items.len(),
                |i| {
                    indexed_checks.set(indexed_checks.get() + 1);
                    items.get(i)
                },
                || {
                    full_scans.set(full_scans.get() + 1);
                    items.iter()
                },
            )
            .unwrap();
        assert_eq!(full_scans.get(), 1);
        assert!(matches!(rows.as_slice(), [ListRow::EmptyPlaylist]));

        // Backspacing ("starz" -> "star") falls back to a full scan.
        rows = filter
            .update(
                "star".into(),
                &rows,
                items.len(),
                |i| items.get(i),
                || {
                    full_scans.set(full_scans.get() + 1);
                    items.iter()
                },
            )
            .unwrap();
        assert_eq!(full_scans.get(), 2);
        assert_eq!(indices(&rows), vec![0, 1]);

        // A changed track count also falls back to a full scan even if query extends.
        let mut expanded = items;
        expanded.push(track("5", "Starships", "Nicki Minaj", None));
        rows = filter
            .update(
                "stars".into(),
                &rows,
                expanded.len(),
                |i| expanded.get(i),
                || {
                    full_scans.set(full_scans.get() + 1);
                    expanded.iter()
                },
            )
            .unwrap();
        assert_eq!(full_scans.get(), 3);
        assert_eq!(indices(&rows), vec![4]);

        // Clearing returns None so the caller restores the full playlist rows.
        assert!(
            filter
                .update(
                    String::new(),
                    &rows,
                    expanded.len(),
                    |i| expanded.get(i),
                    || expanded.iter(),
                )
                .is_none()
        );
        assert!(!filter.filtering());
    }

    #[test]
    fn episode_description_preview_normalizes_whitespace_and_bounds_length() {
        assert_eq!(episode_description_preview(""), "");
        assert_eq!(episode_description_preview("   \n\t\r  "), "");
        assert_eq!(
            episode_description_preview("  First   paragraph.\n\nSecond\tline.  "),
            "First paragraph. Second line."
        );

        let long_ascii = "word ".repeat(500);
        let preview = episode_description_preview(&long_ascii);
        assert!(preview.chars().count() <= 512);
        assert!(!preview.ends_with(' '));
        assert!(preview.starts_with("word word word"));

        let long_unicode = "日本語テスト\n".repeat(200);
        let unicode_preview = episode_description_preview(&long_unicode);
        assert!(unicode_preview.chars().count() <= 512);
        assert!(!unicode_preview.ends_with(' '));
        assert!(unicode_preview.starts_with("日本語テスト 日本語テスト"));
    }
}
