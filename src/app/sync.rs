//! Preserve loaded pages while account reads and confirmed edits arrive.
use super::*;
use crate::catalog::PlaylistEdits;

#[derive(Default)]
pub(in crate::app) struct SyncState {
    pub refreshed_at: Option<Instant>,
    pub page_fetched_at: Option<Instant>,
    pub sidebar_continuation: Option<Continuation>,
    pub sidebar_coverage: PageCoverage,
    pub has_saved_episodes: bool,
    pub sidebar_loaded: bool,
    pub page_from_disk: bool,
    pub page_custom_reload: bool,
    /// Edits this session has confirmed, oldest first. Saved pages can predate them.
    pub confirmed_edits: Vec<Mutation>,
    pub rating_edits: HashMap<String, RatingEdit>,
    /// The newest details saved for each playlist, until YouTube's reply puts them on the page.
    pub unconfirmed_details: HashMap<String, Mutation>,
    pub page_changes: Vec<PageChange>,
    pub page_coverage: PageCoverage,
    pub page_error: Option<String>,
    pub page_reload: Option<PageReload>,
    // Library and guide reads can lag a deletion the service has confirmed.
    deleted_playlists: HashSet<String>,
    // One record per playlist. Only queued records compete for the readback worker.
    pub playlist_refreshes: VecDeque<PlaylistRefresh>,
    pub playlist_metadata_error: Option<(String, String)>,
    /// Confirmed changes recorded since the outstanding guide read began.
    pub sidebar_changes: HashMap<String, SidebarChange>,
}

#[derive(Clone, Copy, Default)]
pub(in crate::app) struct PageCoverage {
    pub first_page_len: usize,
    pub continued: bool,
}

pub(super) enum PageChange {
    Confirmed(Box<Mutation>),
    EditedHeader(EditedHeader),
    PlaylistEdits(PlaylistRefresh, Option<Box<PlaylistMetadata>>),
}

/// The parts of a playlist's header that YouTube writes from its details.
#[derive(Clone)]
pub(super) struct EditedHeader {
    id: String,
    subtitle: Option<String>,
    description_links: Vec<(std::ops::Range<usize>, reqwest::Url)>,
}

impl EditedHeader {
    pub(super) fn new(id: &str, page: &Page) -> Self {
        let header = page.header.as_ref();
        Self {
            id: id.to_owned(),
            subtitle: header.map(|header| header.subtitle.clone()),
            description_links: header
                .map(|header| header.description_links.clone())
                .unwrap_or_default(),
        }
    }

    fn apply(&self, page: &mut Page, route: &Route) -> bool {
        if matches_playlist(route, &self.id)
            && let Some(header) = &mut page.header
        {
            if let Some(subtitle) = &self.subtitle {
                header.subtitle.clone_from(subtitle);
            }
            header.description_links.clone_from(&self.description_links);
            return true;
        }
        false
    }
}

impl PageChange {
    pub(super) fn apply(
        self,
        page: &mut Page,
        route: &Route,
        first_page: bool,
        retained: &mut Option<PageCoverage>,
    ) -> bool {
        match self {
            Self::Confirmed(mutation) if first_page => patch_page(page, route, &mutation),
            Self::Confirmed(mutation) => patch_rows(page, route, &mutation),
            Self::EditedHeader(header) => header.apply(page, route),
            Self::PlaylistEdits(refresh, metadata) => {
                let patched = refresh.apply(page, route, first_page, retained);
                (first_page && metadata.is_some_and(|metadata| metadata.apply(page, route)))
                    || patched
            }
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum PlaylistReadback {
    #[default]
    Queued,
    Failed,
    AwaitingPage,
}

#[derive(Clone, Default)]
pub(in crate::app) struct PlaylistRefresh {
    pub id: String,
    pub edits: PlaylistEdits,
    // Replay owns its rows even after a metadata result retires the active record.
    pub rows: Option<Arc<PlaylistRows>>,
    pub moved: bool,
    pub account_generation: u64,
    pub(super) readback: PlaylistReadback,
}

#[derive(Clone)]
pub(in crate::app) struct PlaylistRows {
    pub page: Page,
    coverage: PageCoverage,
}

impl PlaylistRefresh {
    pub(super) fn new(id: &str, account_generation: u64) -> Self {
        Self {
            id: id.to_owned(),
            account_generation,
            ..Self::default()
        }
    }

    fn matches(&self, route: &Route) -> bool {
        route
            .collection_browse_id(true)
            .is_some_and(|id| id.trim_start_matches("VL") == self.id)
    }

    fn merge(
        &mut self,
        additions: Vec<Arc<Track>>,
        removals: Vec<String>,
        rows: Option<PlaylistRows>,
        moved: bool,
    ) {
        if let Some(rows) = rows
            && self.rows.as_ref().is_none_or(|previous| {
                crate::catalog::playlist_order_visible(&rows.page, &previous.page) == Some(true)
            })
        {
            self.rows = Some(Arc::new(rows));
        }
        self.moved |= moved;
        self.edits.add(additions);
        for removal in removals {
            self.edits.remove(removal);
        }
    }

    pub(super) fn order_page(&self) -> Option<&Page> {
        self.rows
            .as_ref()
            .filter(|_| self.moved)
            .map(|rows| &rows.page)
    }

    fn apply(
        &self,
        page: &mut Page,
        route: &Route,
        first_page: bool,
        retained: &mut Option<PageCoverage>,
    ) -> bool {
        if !self.matches(route) {
            return false;
        }
        let mut patched = false;
        if first_page && let Some(rows) = &self.rows {
            let retain_order = self.moved
                && crate::catalog::playlist_order_visible(page, &rows.page) != Some(true);
            let retain_addition = page.continuation.is_some()
                && rows.page.continuation.is_none()
                && !crate::catalog::playlist_occurrences_visible(
                    page,
                    &self.edits.addition_ids(),
                    &[],
                );
            if retain_order || retain_addition {
                page.shelves = rows.page.shelves.clone();
                page.continuation = rows.page.continuation.clone();
                keep_playlist_edits(page, rows.page.playlist_edits.clone());
                *retained = Some(rows.coverage);
                patched = true;
            }
        }
        page.playlist_edits.merge(self.edits.clone());
        patched
            | if first_page {
                finish_playlist_edits(page, 0)
            } else {
                replay_playlist_removals(page, 0)
            }
    }
}

#[derive(Clone)]
pub(super) struct PlaylistMetadata {
    id: String,
    stats: String,
    count: Option<String>,
    thumbnail: Option<String>,
    background: Option<String>,
}

impl PlaylistMetadata {
    fn from_page(id: String, page: &Page) -> Result<Self, String> {
        let header = page.header.as_ref().ok_or_else(|| {
            "Playlist saved, but its details are unavailable. Refresh the playlist.".to_owned()
        })?;
        let count = header.track_count().map(str::to_owned);
        Ok(Self {
            id,
            stats: header.stats.clone(),
            count,
            thumbnail: header.thumbnail.clone(),
            background: page.background.clone(),
        })
    }

    fn apply(&self, page: &mut Page, route: &Route) -> bool {
        if route
            .collection_browse_id(true)
            .is_some_and(|id| id.trim_start_matches("VL") == self.id)
        {
            if let Some(header) = &mut page.header {
                header.stats = self.stats.clone();
                header.thumbnail = self.thumbnail.clone();
            }
            page.background = self.background.clone();
            return true;
        }
        false
    }
}

#[derive(Default)]
pub(super) struct SidebarChange {
    title: Option<String>,
    metadata: Option<PlaylistMetadata>,
}

impl SidebarChange {
    fn apply(&self, playlist: &mut Collection) {
        if let Some(title) = &self.title {
            playlist.title.clone_from(title);
        }
        if let Some(metadata) = &self.metadata {
            if let Some(count) = &metadata.count {
                playlist.subtitle = playlist.subtitle.rsplit_once(" • ").map_or_else(
                    || count.clone(),
                    |(prefix, _)| format!("{prefix} • {count}"),
                );
            }
            playlist.thumbnail.clone_from(&metadata.thumbnail);
        }
    }
}

pub(super) const FOCUS_REFRESH_AGE: Duration = Duration::from_secs(180);

pub(super) fn needs_refresh(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= FOCUS_REFRESH_AGE)
}

fn item_key<'a>(item: impl Into<Row<'a>>) -> (&'a str, Option<&'a str>, u8) {
    match item.into() {
        Row::Track(track) => (&track.id, track.details.set_video_id.as_deref(), 0),
        Row::Collection(collection) => (&collection.id, None, 1),
        Row::Navigation(link) => (&link.id, None, 2),
    }
}

type ItemKey = (String, Option<String>, u8);

fn owned_item_key(item: Row<'_>) -> ItemKey {
    let (id, occurrence, kind) = item_key(item);
    (id.to_owned(), occurrence.map(str::to_owned), kind)
}

enum RowAnchor {
    Item(ItemKey),
    Shelf(String, ShelfLayout),
    Suggestion(String),
    SuggestionsHeading,
    SuggestionsFooter,
    EmptyPlaylist,
    EmptyPodcast,
    ArtistAbout,
}

pub(super) struct PageAnchor {
    detail: Option<(RowAnchor, ListOffset)>,
    /// The song or item at the top of a flat list, and how far into it the page has scrolled.
    flat: Option<(ItemKey, Pixels)>,
    shelves: Vec<(String, ShelfLayout, ScrollHandle)>,
}

pub(super) struct PageReload {
    anchor: PageAnchor,
    rows: usize,
}

/// Replaces the first response. `join_tail` turns the previous one and the loaded
/// continuations into the rows that follow it.
fn merge_first_page<T>(
    loaded: &mut Vec<T>,
    mut fresh: Vec<T>,
    coverage: &mut PageCoverage,
    paginated: bool,
    join_tail: impl FnOnce(Vec<T>, Vec<T>, &[T]) -> Vec<T>,
) -> bool {
    let first_page_len = fresh.len();
    let preserve_tail = paginated && coverage.continued;
    if preserve_tail {
        let tail = loaded.split_off(coverage.first_page_len.min(loaded.len()));
        let tail = join_tail(std::mem::take(loaded), tail, &fresh);
        fresh.extend(tail);
    } else {
        coverage.continued = false;
    }
    coverage.first_page_len = first_page_len;
    *loaded = fresh;
    preserve_tail
}

/// How many rows new entries pushed off the end of a refreshed first response. They sit
/// between it and the loaded continuations, so neither one lists them.
fn pushed_rows<K: Eq + std::hash::Hash>(
    previous: impl DoubleEndedIterator<Item = K>,
    fresh: &HashSet<K>,
    last_fresh: Option<K>,
) -> usize {
    let mut pushed = 0;
    let mut survivors = previous.rev().skip_while(|row| {
        let missing = !fresh.contains(row);
        pushed += usize::from(missing);
        missing
    });
    // Any other last row means the list moved up or was replaced: the missing rows are gone.
    let moved_down = last_fresh.is_some_and(|last| survivors.any(|row| row == last));
    drop(survivors);
    if moved_down && pushed <= fresh.len() {
        pushed
    } else {
        0
    }
}

/// Keeps the last `count` items, still under their own headings.
fn last_items(mut shelves: Vec<Shelf>, mut count: usize) -> Vec<Shelf> {
    for shelf in shelves.iter_mut().rev() {
        let kept = count.min(shelf.items.len());
        shelf.items.drain(..shelf.items.len() - kept);
        count -= kept;
    }
    shelves.retain(|shelf| !shelf.items.is_empty());
    shelves
}

fn selected_playlist_sort(page: &Page) -> Option<&str> {
    page.playlist_sort
        .iter()
        .find(|choice| choice.selected)
        .map(|choice| choice.label.as_str())
}

fn selected_reload_chips(page: &Page) -> HashSet<&str> {
    page.library
        .as_ref()
        .map(|library| {
            library
                .reload_chips
                .iter()
                .filter(|chip| chip.selected)
                .map(|chip| chip.label.as_str())
                .collect()
        })
        .unwrap_or_default()
}

fn podcast_view(page: &Page) -> Option<(Option<&str>, HashSet<&str>)> {
    let podcast = page.podcast.as_ref()?;
    let sort = selected_playlist_sort(page);
    let filters = podcast
        .chips
        .iter()
        .filter(|chip| chip.selected)
        .map(|chip| chip.label.as_str())
        .collect();
    Some((sort, filters))
}

pub(super) fn keep_partial_view(loaded: &mut Page, fresh: &mut Page) -> bool {
    let same_partial_view = fresh.continuation.is_some()
        && loaded.selected_sort().map(|sort| &sort.label)
            == fresh.selected_sort().map(|sort| &sort.label)
        && selected_playlist_sort(loaded) == selected_playlist_sort(fresh)
        && selected_reload_chips(loaded) == selected_reload_chips(fresh)
        && podcast_view(loaded) == podcast_view(fresh);
    let mut retained = std::mem::take(&mut loaded.playlist_edits);
    if !same_partial_view {
        retained.additions.clear();
    }
    keep_playlist_edits(fresh, retained);
    same_partial_view
}

fn playlist_shuffle(page: &mut Page) -> Option<&mut bool> {
    page.header.as_mut()?.collection.playlist_shuffle.as_mut()
}

pub(super) fn merge_page(loaded: &mut Page, mut fresh: Page, coverage: &mut PageCoverage) -> bool {
    let same_partial_view = keep_partial_view(loaded, &mut fresh);
    // Home's carousels are picks, not one list that new entries push down.
    let list = fresh.library.is_some()
        || fresh
            .shelves
            .iter()
            .all(|shelf| shelf.layout == ShelfLayout::Songs && shelf.rows_per_column.is_none());
    if merge_first_page(
        &mut loaded.shelves,
        std::mem::take(&mut fresh.shelves),
        coverage,
        same_partial_view,
        |previous, mut tail, fresh| {
            fn keys(
                shelves: &[Shelf],
            ) -> impl DoubleEndedIterator<Item = (&str, Option<&str>, u8)> {
                shelves.iter().flat_map(|shelf| &shelf.items).map(item_key)
            }
            let listed: HashSet<_> = keys(fresh).collect();
            let pushed = if list {
                pushed_rows(keys(&previous), &listed, keys(fresh).next_back())
            } else {
                0
            };
            // A replay moves a History song out of its old day bucket. Playlist
            // occurrence IDs still distinguish repeated songs.
            tail.retain_mut(|shelf| {
                shelf.items.retain(|item| !listed.contains(&item_key(item)));
                !shelf.items.is_empty()
            });
            let mut kept = last_items(previous, pushed);
            kept.append(&mut tail);
            kept
        },
    ) {
        fresh.continuation = loaded.continuation.take();
        fresh.retained_previous_tail = true;
    }
    fresh.shelves = std::mem::take(&mut loaded.shelves);
    let replayed = finish_playlist_edits(&mut fresh, 0);
    // YouTube doesn't hear about the page's Shuffle button until Play.
    if let Some(shuffled) = playlist_shuffle(&mut fresh)
        && let Some(chosen) = playlist_shuffle(loaded)
    {
        *shuffled = *chosen;
    }
    *loaded = fresh;
    replayed
}

impl SyncState {
    pub(super) fn page_failed_offline(&self) -> bool {
        self.page_error.as_deref().is_some_and(pages::is_offline)
    }

    pub(super) fn shows_deleted_playlist(&self, route: &Route) -> bool {
        self.deleted_playlists
            .iter()
            .any(|id| matches_playlist(route, id))
    }

    pub(super) fn hide_deleted_playlists(&self, page: &mut Page) {
        if self.deleted_playlists.is_empty() {
            return;
        }
        for shelf in &mut page.shelves {
            shelf.items.retain(|item| {
                !matches!(item, Item::Collection(collection)
                    if self.deleted_playlists.contains(collection.id.trim_start_matches("VL")))
            });
        }
    }

    /// Applies this session's edits to a page saved under `key`, which can predate them.
    /// An edit saves or drops the entries it targets, so those already show it.
    pub(super) fn replay_edits(&self, page: &mut Page, route: &Route, key: CacheKey) {
        for edit in &self.confirmed_edits {
            if !mutation_cache_targets(edit).includes(key) {
                patch_page(page, route, edit);
            }
        }
    }

    pub(super) fn cancel_playlist_refreshes(&mut self) {
        self.playlist_refreshes.clear();
        self.playlist_metadata_error = None;
        self.sidebar_changes.clear();
    }

    fn next_playlist_read(&self) -> Option<usize> {
        self.playlist_refreshes
            .iter()
            .position(|refresh| refresh.readback == PlaylistReadback::Queued)
    }

    pub(super) fn fail_playlist_reads(&mut self) {
        for refresh in &mut self.playlist_refreshes {
            if refresh.readback == PlaylistReadback::Queued {
                refresh.readback = PlaylistReadback::Failed;
            }
        }
    }

    pub(super) fn update_sidebar(
        &mut self,
        playlists: &mut Vec<Collection>,
        page: Page,
        append: bool,
        revalidate: bool,
    ) {
        let mut seen = HashSet::new();
        let mut has_saved_episodes = false;
        let choices = page
            .shelves
            .into_iter()
            .flat_map(|shelf| shelf.items)
            .filter_map(|item| match item {
                Item::Collection(collection) if collection.id == "VLSE" => {
                    has_saved_episodes = true;
                    None
                }
                Item::Collection(collection)
                    if collection.id != "VLLM" && seen.insert(collection.id.clone()) =>
                {
                    Some(Arc::unwrap_or_clone(collection))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        if append {
            self.has_saved_episodes |= has_saved_episodes;
            let mut loaded: HashSet<_> = playlists.iter().map(|item| item.id.clone()).collect();
            playlists.extend(
                choices
                    .into_iter()
                    .filter(|item| loaded.insert(item.id.clone())),
            );
            self.sidebar_coverage.continued = true;
            self.sidebar_continuation = page.continuation;
        } else {
            self.has_saved_episodes = has_saved_episodes;
            if !revalidate {
                self.sidebar_coverage = PageCoverage::default();
            }
            if !merge_first_page(
                playlists,
                choices,
                &mut self.sidebar_coverage,
                page.continuation.is_some(),
                |mut previous, mut tail, fresh| {
                    let ids = |collection: &Collection| collection.id.clone();
                    let pushed =
                        pushed_rows(previous.iter().map(ids), &seen, fresh.last().map(ids));
                    tail.retain(|collection| !seen.contains(&collection.id));
                    let mut kept = previous.split_off(previous.len() - pushed);
                    kept.append(&mut tail);
                    kept
                },
            ) {
                self.sidebar_continuation = page.continuation;
            }
        }
        for playlist in playlists {
            if let Some(change) = self
                .sidebar_changes
                .get(playlist.id.trim_start_matches("VL"))
            {
                change.apply(playlist);
            }
        }
        self.sidebar_changes.clear();
        self.sidebar_loaded = true;
    }
}

pub(super) fn matches_playlist(route: &Route, id: &str) -> bool {
    route
        .collection_browse_id(true)
        .is_some_and(|browse_id| browse_id.trim_start_matches("VL") == id.trim_start_matches("VL"))
}

pub(super) fn patch_page(page: &mut Page, route: &Route, mutation: &Mutation) -> bool {
    let patched = patch_rows(page, route, mutation);
    insert_saved_song(page, route, mutation);
    patched
}

/// Puts a newly liked or saved song at the top of the list it now belongs to.
fn insert_saved_song(page: &mut Page, route: &Route, mutation: &Mutation) {
    let liked = route.collection_browse_id(true) == Some("VLLM");
    let episodes = route.collection_browse_id(true) == Some("VLSE");
    let songs = matches!(route, Route::Library(Section::Songs));
    let added_song = match mutation {
        Mutation::RateSong {
            track,
            rating: Rating::Like,
        } if liked => Some(track),
        Mutation::SongLibrary { track, save: true }
            if (songs && track.details.episode.is_none())
                || (episodes && track.details.episode.is_some()) =>
        {
            Some(track)
        }
        Mutation::EpisodeForLater { track, save: true } if episodes => Some(track),
        _ => None,
    };
    if let Some(track) = added_song
        && !page
            .shelves
            .iter()
            .flat_map(|shelf| &shelf.items)
            .any(|item| matches!(item, Item::Track(current) if current.id == track.id))
    {
        if page.shelves.is_empty() {
            page.shelves.push(Shelf {
                rows_per_column: None,
                strapline: String::new(),
                link: None,
                title: String::new(),
                thumbnail: None,
                layout: ShelfLayout::Songs,
                more: None,
                items: Vec::new(),
            });
        }
        let mut track = track.clone();
        match mutation {
            Mutation::RateSong { rating, .. } => track.details.rating = Some(*rating),
            Mutation::SongLibrary { save, .. } => {
                track.details.in_library = Some(*save);
                if let Some(episode) = &mut track.details.episode {
                    episode.saved_for_later = Some(*save);
                }
            }
            Mutation::EpisodeForLater { save, .. } => {
                if let Some(episode) = &mut track.details.episode {
                    episode.saved_for_later = Some(*save);
                }
            }
            _ => {}
        }
        page.shelves[0].items.insert(0, Item::from(track));
    }
}

/// Shows a confirmed edit on a row or card, wherever it is listed.
fn patch_item(item: &mut Item, mutation: &Mutation) {
    match item {
        Item::Track(current) => match mutation {
            Mutation::RateSong { track, .. }
            | Mutation::SongLibrary { track, .. }
            | Mutation::EpisodeForLater { track, .. }
                if current.id == track.id =>
            {
                patch_track(Arc::make_mut(current), mutation)
            }
            Mutation::RemoveFromPlaylist { entries, .. }
                if entries.iter().any(|entry| entry.video_id == current.id) =>
            {
                patch_track(Arc::make_mut(current), mutation)
            }
            _ => {}
        },
        Item::Collection(current) => match mutation {
            Mutation::CollectionLibrary { collection, save } if current.id == collection.id => {
                Arc::make_mut(current).details.saved = Some(*save)
            }
            Mutation::EditPlaylist { id, title, .. }
                if current.id.trim_start_matches("VL") == id.trim_start_matches("VL") =>
            {
                Arc::make_mut(current).title = title.trim().into()
            }
            _ => {}
        },
        Item::Navigation(_) => {}
    }
}

fn patch_track(current: &mut Track, mutation: &Mutation) {
    let mut save_episode = |save| {
        if let Some(episode) = &mut current.details.episode {
            episode.saved_for_later = Some(save);
        }
    };
    match mutation {
        Mutation::RateSong { track, rating } if current.id == track.id => {
            current.details.rating = Some(*rating)
        }
        Mutation::SongLibrary { track, save } if current.id == track.id => {
            if track.details.episode.is_some() {
                save_episode(*save);
            }
            current
                .details
                .set_library_from(&track.details, Some(*save));
        }
        Mutation::EpisodeForLater { track, save } if current.id == track.id => save_episode(*save),
        Mutation::RemoveFromPlaylist { id, entries }
            if id.trim_start_matches("VL") == "SE"
                && entries.iter().any(|entry| entry.video_id == current.id) =>
        {
            save_episode(false)
        }
        _ => {}
    }
}

// A repaired removal is evidence that a playlist response is stale.
fn patch_rows(page: &mut Page, route: &Route, mutation: &Mutation) -> bool {
    let liked = route.collection_browse_id(true) == Some("VLLM");
    let episodes = route.collection_browse_id(true) == Some("VLSE");
    let songs = matches!(route, Route::Library(Section::Songs));
    match mutation {
        Mutation::RemoveFromPlaylist { id, entries } if matches_playlist(route, id) => {
            for entry in entries {
                page.playlist_edits.remove(entry.set_video_id.clone());
            }
            return remove_playlist_rows(&mut page.shelves, |id| {
                entries.iter().any(|entry| entry.set_video_id == id)
            });
        }
        Mutation::DeletePlaylist { id } if matches_playlist(route, id) => {
            page.playlist_edits = PlaylistEdits::default();
        }
        _ => {}
    }
    if let Mutation::RestoreCard { card, .. } = mutation
        && route.is_home()
        && let Some(shelf) = page
            .shelves
            .iter_mut()
            .find(|shelf| shelf.title == card.shelf)
        && !shelf.items.iter().any(|item| item.id() == card.item.id())
    {
        let index = card.index.min(shelf.items.len());
        shelf.items.insert(index, card.item.clone());
    }
    for shelf in &mut page.shelves {
        shelf.items.retain(|item| match (item, mutation) {
            (Item::Track(current), Mutation::RateSong { track, rating }) => {
                !(liked && current.id == track.id && *rating != Rating::Like)
            }
            (Item::Track(current), Mutation::SongLibrary { track, save }) => {
                let matches_view = if track.details.episode.is_some() {
                    episodes
                } else {
                    songs
                };
                !(matches_view && current.id == track.id && !save)
            }
            (Item::Track(current), Mutation::EpisodeForLater { track, save: false }) => {
                !(episodes && current.id == track.id)
            }
            (Item::Track(current), Mutation::RemoveHistory { token }) => {
                current.details.remove_history.as_ref() != Some(token)
            }
            (
                Item::Collection(current),
                Mutation::CollectionLibrary {
                    collection,
                    save: false,
                },
            ) if route.lists_saved_collections() => current.id != collection.id,
            (current, Mutation::DismissCard { dismissal }) => !current
                .dismissals()
                .iter()
                .any(|offered| offered.token == dismissal.token),
            (Item::Collection(current), Mutation::DeletePlaylist { id }) => {
                current.id.trim_start_matches("VL") != id.trim_start_matches("VL")
            }
            _ => true,
        });
        for item in &mut shelf.items {
            patch_item(item, mutation);
        }
    }
    if let Mutation::CollectionLibrary { collection, save } = mutation
        && route.collection_browse_id(true) == Some(collection.id.as_str())
        && let Some(header) = &mut page.header
    {
        header.collection.saved = Some(*save);
        if collection.id.starts_with("UC") {
            header.subscribed = Some(*save);
            header.subscription_label = if *save { "Subscribed" } else { "Subscribe" }.into();
        }
    }
    if let Mutation::EditPlaylist {
        id,
        title,
        description,
        privacy,
    } = mutation
        && matches_playlist(route, id)
    {
        page.title = title.trim().into();
        page.description = description.clone();
        page.privacy = Some(privacy.value().into());
    }
    if let Mutation::MoveInPlaylist {
        id,
        set_video_id,
        before,
    } = mutation
        && matches_playlist(route, id)
    {
        let position = |id: &str| {
            page.shelves.iter().flat_map(|shelf| &shelf.items).position(|item| matches!(item, Item::Track(track) if track.details.set_video_id.as_deref() == Some(id)))
        };
        let Some(from) = position(set_video_id) else {
            return false;
        };
        let target = match before {
            Some(before) => position(before),
            None if page.continuation.is_none() => {
                Some(page.shelves.iter().map(|shelf| shelf.items.len()).sum())
            }
            None => None,
        };
        let Some(to) = target else { return false };
        let sizes: Vec<_> = page.shelves.iter().map(|shelf| shelf.items.len()).collect();
        let mut items: Vec<_> = page
            .shelves
            .iter_mut()
            .flat_map(|shelf| shelf.items.drain(..))
            .collect();
        let moved = items.remove(from);
        items.insert(to - usize::from(to > from), moved);
        let mut items = items.into_iter();
        // Shelves are page boundaries. A cross-page move displaces a row into the next page.
        for (shelf, count) in page.shelves.iter_mut().zip(sizes) {
            shelf.items.extend(items.by_ref().take(count));
        }
    }
    false
}

impl PlaylistEdits {
    fn add(&mut self, sources: impl IntoIterator<Item = Arc<Track>>) {
        let count = self.additions.len();
        self.additions.extend(sources);
        if self.additions.len() == count {
            return;
        }
        let mut seen = HashSet::new();
        self.additions.retain(|track| {
            track.details.set_video_id.as_ref().is_some_and(|id| {
                self.removals.retain(|removed| removed != id);
                seen.insert(id.clone())
            })
        });
    }

    fn remove(&mut self, id: String) {
        self.additions
            .retain(|track| track.details.set_video_id.as_ref() != Some(&id));
        if !self.removals.contains(&id) {
            self.removals.push(id);
        }
    }

    pub(super) fn merge(&mut self, incoming: Self) {
        self.add(incoming.additions);
        for id in incoming.removals {
            self.remove(id);
        }
    }

    pub(super) fn addition_ids(&self) -> Vec<String> {
        self.additions
            .iter()
            .filter_map(|track| track.details.set_video_id.clone())
            .collect()
    }
}

fn keep_playlist_edits(page: &mut Page, retained: PlaylistEdits) {
    let incoming = std::mem::replace(&mut page.playlist_edits, retained);
    page.playlist_edits.merge(incoming);
}

fn replay_playlist_removals(page: &mut Page, first_shelf: usize) -> bool {
    let removals = &page.playlist_edits.removals;
    !removals.is_empty()
        && remove_playlist_rows(&mut page.shelves[first_shelf..], |id| {
            removals.iter().any(|removed| removed == id)
        })
}

fn remove_playlist_rows(shelves: &mut [Shelf], removed: impl Fn(&str) -> bool) -> bool {
    let mut changed = false;
    for shelf in shelves {
        let before = shelf.items.len();
        shelf.items.retain(|item| {
            !matches!(item, Item::Track(track)
            if track.details.set_video_id.as_deref().is_some_and(&removed))
        });
        changed |= before != shelf.items.len();
    }
    changed
}

fn append_added(page: &mut Page, route: &Route, id: &str, sources: &[Arc<Track>]) -> bool {
    if !matches_playlist(route, id) {
        return false;
    }
    page.playlist_edits.add(sources.iter().cloned());
    finish_playlist_edits(page, 0)
}

pub(super) fn finish_playlist_edits(page: &mut Page, first_shelf: usize) -> bool {
    let removed = replay_playlist_removals(page, first_shelf);
    if page.continuation.is_some() {
        return removed;
    }
    page.playlist_edits.removals.clear();
    removed | finish_playlist_additions(page)
}

fn finish_playlist_additions(page: &mut Page) -> bool {
    let sources = std::mem::take(&mut page.playlist_edits.additions);
    if sources.is_empty() {
        return false;
    }
    let mut existing = page
        .shelves
        .iter()
        .flat_map(|shelf| &shelf.items)
        .filter_map(|item| match item {
            Item::Track(track) => Some(&track.details.set_video_id),
            _ => None,
        });
    let mut pending = if let [track] = sources.as_slice() {
        if existing.any(|id| id == &track.details.set_video_id) {
            return false;
        }
        None
    } else {
        let mut pending: HashSet<&Option<String>> = sources
            .iter()
            .map(|track| &track.details.set_video_id)
            .collect();
        for id in existing {
            pending.remove(id);
        }
        if pending.is_empty() {
            return false;
        }
        Some(pending)
    };
    if page.shelves.is_empty() {
        page.shelves.push(Shelf {
            layout: ShelfLayout::Songs,
            ..Default::default()
        });
    }
    let Some(shelf) = page.shelves.last_mut() else {
        return false;
    };
    shelf.items.extend(
        sources
            .iter()
            .filter(|track| {
                pending
                    .as_mut()
                    .is_none_or(|ids| ids.remove(&track.details.set_video_id))
            })
            .cloned()
            .map(Item::Track),
    );
    true
}

impl Music {
    /// Every loaded copy of an artist's page, so reopening it shows the confirmed choice.
    pub(super) fn patch_artist_recommendations(&mut self, artist: &str, hidden: bool) {
        let signed_in = self.account.is_some();
        let patch = |page: &mut Page, route: &Route| {
            if route.collection_browse_id(signed_in) == Some(artist)
                && let Some(toggle) = page
                    .header
                    .as_mut()
                    .and_then(|header| header.recommendations.as_mut())
            {
                toggle.hidden = hidden;
            }
        };
        for (page, route) in self.visited_pages_mut() {
            patch(page, route);
        }
        self.forget_read_ahead();
        for entry in &mut self.page_cache {
            patch(Arc::make_mut(&mut entry.page), &entry.route);
        }
    }

    pub(super) fn patch_edited_header(&mut self, edited: EditedHeader) {
        for (page, route) in self.visited_pages_mut() {
            edited.apply(page, route);
        }
        if self.catalog_requests.is_loading(CatalogTarget::Page) {
            self.sync
                .page_changes
                .push(PageChange::EditedHeader(edited));
        }
    }

    fn visited_pages_mut(&mut self) -> impl Iterator<Item = (&mut Page, &Route)> {
        std::iter::once((&mut self.page, &self.route)).chain(
            self.back
                .iter_mut()
                .chain(&mut self.forward)
                .filter_map(|state| Some((Arc::make_mut(state.page.as_mut()?), &state.route))),
        )
    }

    fn playlist_pages<'a>(
        &'a self,
        id: &'a str,
    ) -> impl Iterator<Item = (&'a Page, PageCoverage)> + 'a {
        let id = id.trim_start_matches("VL");
        std::iter::once((&self.page, &self.route, self.sync.page_coverage))
            .chain(
                self.back
                    .iter()
                    .rev()
                    .chain(self.forward.iter().rev())
                    .filter_map(|state| {
                        Some((state.page.as_deref()?, &state.route, state.coverage))
                    }),
            )
            .filter_map(move |(page, route, coverage)| {
                (page.header.is_some() && matches_playlist(route, id)).then_some((page, coverage))
            })
    }

    pub(super) fn replay_playlist_edits(
        &mut self,
        page: &mut Page,
        first_page: bool,
        retained: &mut Option<PageCoverage>,
    ) -> bool {
        let Some(index) = self
            .sync
            .playlist_refreshes
            .iter()
            .position(|refresh| refresh.matches(&self.route))
        else {
            return false;
        };
        let refresh = &self.sync.playlist_refreshes[index];
        let received_first_page = first_page && refresh.readback == PlaylistReadback::AwaitingPage;
        let patched = refresh.apply(page, &self.route, first_page, retained);
        if received_first_page {
            self.sync.playlist_refreshes.remove(index);
        }
        patched
    }

    pub(super) fn update_playlist_rows_snapshot(&mut self) {
        let Some(browse_id) = self.route.collection_browse_id(self.account.is_some()) else {
            return;
        };
        let id = browse_id.trim_start_matches("VL");
        let coverage = self.sync.page_coverage;
        for refresh in &mut self.sync.playlist_refreshes {
            if refresh.id == id
                && let Some(order) = &mut refresh.rows
                && crate::catalog::playlist_order_visible(&self.page, &order.page) == Some(true)
            {
                *order = Arc::new(PlaylistRows {
                    page: self.page.clone(),
                    coverage,
                });
            }
        }
    }

    pub(super) fn page_anchor(&self) -> PageAnchor {
        let home = self.route.is_home() || matches!(self.route, Route::Explore);
        let detailed = home || self.grouped_rows();
        let top = self.detail_list.state.logical_scroll_top();
        let detail = if home {
            top.item_ix
                .checked_sub(1)
                .and_then(|index| self.page.shelves.get(index))
                .map(|shelf| RowAnchor::Shelf(shelf.title.clone(), shelf.layout))
        } else if detailed {
            top.item_ix
                .checked_sub(usize::from(self.detail_list.inline_header))
                .and_then(|index| self.list_rows.get(index))
                .map(|row| match *row {
                    ListRow::Item(index) => RowAnchor::Item(owned_item_key(self.row_at(index))),
                    ListRow::EmptyPlaylist => RowAnchor::EmptyPlaylist,
                    ListRow::EmptyPodcast => RowAnchor::EmptyPodcast,
                    ListRow::ArtistAbout => RowAnchor::ArtistAbout,
                    ListRow::SuggestionsHeading => RowAnchor::SuggestionsHeading,
                    ListRow::SuggestionsFooter => RowAnchor::SuggestionsFooter,
                    ListRow::Suggestion(index) => RowAnchor::Suggestion(
                        self.suggestions
                            .as_ref()
                            .map(|suggestions| suggestions.tracks[index].track.id.clone())
                            .unwrap_or_default(),
                    ),
                    ListRow::Related(index) => self.suggestions.as_ref().map_or(
                        RowAnchor::SuggestionsHeading,
                        |suggestions| {
                            let shelf = &suggestions.related[index];
                            RowAnchor::Shelf(shelf.title.clone(), shelf.layout)
                        },
                    ),
                    ListRow::Featured { shelf: index, .. }
                    | ListRow::Shelf(index)
                    | ListRow::Heading(index)
                    | ListRow::More(index) => {
                        let shelf = &self.page.shelves[index];
                        RowAnchor::Shelf(shelf.title.clone(), shelf.layout)
                    }
                })
        } else {
            None
        }
        .map(|anchor| (anchor, top));
        // Grids hold a row of cards in each list item, so only flat lists keep their place.
        let flat = self
            .row_item(top.item_ix)
            .filter(|_| self.flat_list())
            .map(|item| (owned_item_key(item), top.offset_in_item));
        let shelves = self
            .shelf_scroll
            .iter()
            .filter_map(|(index, scroll)| {
                let shelf = self.page.shelves.get(*index)?;
                Some((shelf.title.clone(), shelf.layout, scroll.clone()))
            })
            .collect();
        PageAnchor {
            detail,
            flat,
            shelves,
        }
    }

    pub(super) fn restore_page_anchor(&mut self, anchor: &PageAnchor) -> bool {
        self.shelf_scroll = anchor
            .shelves
            .iter()
            .filter_map(|(title, layout, scroll)| {
                self.page
                    .shelves
                    .iter()
                    .position(|shelf| shelf.title == *title && shelf.layout == *layout)
                    .map(|index| (index, scroll.clone()))
            })
            .collect();
        let mut found = true;
        if let Some((key, offset_in_item)) = &anchor.flat {
            found = false;
            if let Some(index) = self
                .row_items()
                .position(|item| item_key(item) == (key.0.as_str(), key.1.as_deref(), key.2))
            {
                self.detail_list.state.scroll_to(ListOffset {
                    item_ix: index,
                    offset_in_item: *offset_in_item,
                });
                found = true;
            }
        }
        let Some((anchor, old_top)) = &anchor.detail else {
            return found;
        };
        let mut top = *old_top;
        let home = self.route.is_home() || matches!(self.route, Route::Explore);
        let index = if home {
            self.detail_list.reset(self.page.shelves.len() + 1);
            self.page.shelves.iter().position(|shelf| matches!(&anchor, RowAnchor::Shelf(title, layout) if shelf.title == *title && shelf.layout == *layout)).map(|index| index + 1)
        } else {
            self.list_rows
                .iter()
                .position(|row| match (anchor, row) {
                    (RowAnchor::EmptyPlaylist, ListRow::EmptyPlaylist)
                    | (RowAnchor::EmptyPodcast, ListRow::EmptyPodcast)
                    | (RowAnchor::ArtistAbout, ListRow::ArtistAbout)
                    | (RowAnchor::SuggestionsHeading, ListRow::SuggestionsHeading)
                    | (RowAnchor::SuggestionsFooter, ListRow::SuggestionsFooter) => true,
                    (RowAnchor::Suggestion(id), ListRow::Suggestion(index)) => self
                        .suggestions
                        .as_ref()
                        .is_some_and(|suggestions| suggestions.tracks[*index].track.id == *id),
                    (RowAnchor::Shelf(title, layout), ListRow::Related(index)) => {
                        self.suggestions.as_ref().is_some_and(|suggestions| {
                            let shelf = &suggestions.related[*index];
                            shelf.title == *title && shelf.layout == *layout
                        })
                    }
                    (RowAnchor::Item(key), ListRow::Item(index)) => {
                        item_key(self.row_at(*index)) == (key.0.as_str(), key.1.as_deref(), key.2)
                    }
                    (
                        RowAnchor::Shelf(title, layout),
                        ListRow::Featured { shelf: index, .. }
                        | ListRow::Shelf(index)
                        | ListRow::Heading(index)
                        | ListRow::More(index),
                    ) => {
                        let shelf = &self.page.shelves[*index];
                        shelf.title == *title && shelf.layout == *layout
                    }
                    _ => false,
                })
                .map(|index| index + usize::from(self.detail_list.inline_header))
        };
        if let Some(index) = index {
            top.item_ix = index;
        }
        top.item_ix = top
            .item_ix
            .min(self.detail_list.state.item_count().saturating_sub(1));
        self.detail_list.state.scroll_to(top);
        index.is_some()
    }

    pub(in crate::app) fn reload_current_page(&mut self, cx: &mut Context<Self>) {
        if self.account.is_none() && self.route.library_section().is_some() {
            let anchor = self.page_anchor();
            self.refresh_local();
            self.restore_page_anchor(&anchor);
            cx.notify();
            return;
        }
        if let Some(active) = &mut self.forward_page {
            active.fetched_at = None;
        }
        if self.account.is_some() {
            self.refresh_remote(cx);
        } else {
            self.revalidate_page(cx);
        }
        if self.pending_navigation.is_none()
            && self.catalog_requests.is_loading(CatalogTarget::Page)
        {
            self.sync.page_reload = Some(PageReload {
                anchor: self.page_anchor(),
                rows: self.rows.len(),
            });
        } else {
            self.sync.page_reload = None;
        }
    }

    /// Reads the page on screen again, and drops every other read, under the Settings
    /// choices that change what YouTube lists. The queue and playback stay as they are.
    pub(in crate::app) fn apply_content_settings(&mut self, cx: &mut Context<Self>) {
        crate::catalog::set_content_settings(self.library.content_settings());
        self.catalog_requests.discard_prefetch();
        self.startup_cache = None;
        self.page_cache.clear();
        self.disk_page_cache.wipe();
        self.forward.clear();
        self.forward_page = None;
        for state in &mut self.back {
            state.page = None;
        }
        self.clear_suggestions();
        self.catalog_requests.cancel(CatalogTarget::Page);
        self.catalog_requests.cancel(CatalogTarget::HistoryPrefetch);
        self.catalog_requests.cancel(CatalogTarget::ReadAhead);
        self.read_ahead.clear();
        self.playback_jobs.forget_rested();
        match self.pending_navigation.take() {
            Some(PendingNavigation::Opening(route)) => self.navigate(route, cx),
            _ => self.reload_current_page(cx),
        }
        cx.notify();
    }

    pub(super) fn continue_page_reload(&mut self, cx: &mut Context<Self>) {
        let Some(reload) = self.sync.page_reload.take() else {
            return;
        };
        let found = self.restore_page_anchor(&reload.anchor);
        // Reload enough continuations to find the old visible occurrence. If it
        // was removed, stop at the previous depth rather than reading the whole list.
        if !found
            && self.rows.len() < reload.rows
            && let Some(token) = self.page.continuation.clone()
        {
            self.request(
                Query::More {
                    token,
                    search: match &self.route {
                        Route::Search(search) => Some(search.clone()),
                        _ => None,
                    },
                },
                cx,
            );
            if self.catalog_requests.is_loading(CatalogTarget::Page) {
                self.sync.page_reload = Some(reload);
            }
        }
    }

    pub(super) fn patch_added(&mut self, id: &str, sources: Vec<Track>, cx: &mut Context<Self>) {
        if sources.is_empty() {
            return;
        }
        let sources = sources.into_iter().map(Arc::new).collect::<Vec<_>>();
        let anchor = self.page_anchor();
        let changed = append_added(&mut self.page, &self.route, id, &sources);
        for (page, route) in self.visited_pages_mut().skip(1) {
            append_added(page, route, id, &sources);
        }
        for refresh in &mut self.sync.playlist_refreshes {
            if refresh.id == id.trim_start_matches("VL")
                && let Some(rows) = &mut refresh.rows
            {
                let route = Route::Browse(BrowseLink::new(format!("VL{}", refresh.id), "Playlist"));
                append_added(&mut Arc::make_mut(rows).page, &route, id, &sources);
            }
        }
        if changed {
            self.rebuild_rows();
            self.restore_page_anchor(&anchor);
            self.overlay_ratings();
        }
        self.refresh_playlist_metadata(id, sources, Vec::new(), None, cx);
    }

    fn playlist_rows_snapshot(&self, id: &str, moved: Option<&str>) -> Option<PlaylistRows> {
        self.playlist_pages(id)
            .filter(|(page, _)| moved.is_none_or(|id| {
                page.shelves.iter().flat_map(|shelf| &shelf.items).any(|item| {
                    matches!(item, Item::Track(track) if track.details.set_video_id.as_deref() == Some(id))
                })
            }))
            .max_by_key(|(page, _)| page.shelves.iter().map(|shelf| shelf.items.len()).sum::<usize>())
            .map(|(page, coverage)| PlaylistRows { page: page.clone(), coverage })
    }

    pub(super) fn refresh_playlist_metadata(
        &mut self,
        id: &str,
        additions: Vec<Arc<Track>>,
        removals: Vec<String>,
        moved: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let id = id.trim_start_matches("VL");
        let refreshes = &self.sync.playlist_refreshes;
        let existing = refreshes.iter().position(|refresh| refresh.id == id);
        let retaining_rows = !additions.is_empty()
            || moved.is_some()
            || existing.is_some_and(|index| refreshes[index].rows.is_some());
        let rows = retaining_rows
            .then(|| self.playlist_rows_snapshot(id, moved))
            .flatten();

        let refreshes = &mut self.sync.playlist_refreshes;
        let mut refresh = existing
            .and_then(|index| refreshes.remove(index))
            .unwrap_or_else(|| PlaylistRefresh::new(id, self.account_generation));
        let index = existing
            .filter(|_| refresh.readback == PlaylistReadback::Queued)
            .unwrap_or(refreshes.len());
        refresh.readback = PlaylistReadback::Queued;
        refresh.account_generation = self.account_generation;
        refresh.merge(additions, removals, rows, moved.is_some());
        refreshes.insert(index, refresh);
        self.request_playlist_metadata(cx);
    }

    fn request_playlist_metadata(&mut self, cx: &mut Context<Self>) {
        if !self
            .catalog_requests
            .is_loading(CatalogTarget::PlaylistMetadata)
            && let Some(index) = self.sync.next_playlist_read()
        {
            let refresh = self.sync.playlist_refreshes[index].clone();
            self.request(Query::PlaylistMetadata(refresh), cx);
        }
    }

    pub(super) fn playlist_metadata_result(
        &mut self,
        result: Result<Page, String>,
        account_generation: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.sync.next_playlist_read() else {
            return;
        };
        if self.sync.playlist_refreshes[index].account_generation > account_generation {
            self.request_playlist_metadata(cx);
            return;
        }
        let Some(mut refresh) = self.sync.playlist_refreshes.remove(index) else {
            return;
        };
        match result.and_then(|page| PlaylistMetadata::from_page(refresh.id.clone(), &page)) {
            Ok(metadata) => {
                self.clear_playlist_error(&refresh.id);
                // A destination that has not loaded a page has nowhere else to
                // retain the confirmed rows while the user opens it.
                let awaiting_page = !refresh.edits.additions.is_empty()
                    && self.playlist_pages(&refresh.id).next().is_none();
                self.publish_playlist_metadata(metadata, &refresh);
                if awaiting_page {
                    refresh.readback = PlaylistReadback::AwaitingPage;
                    refresh.rows = None;
                    refresh.moved = false;
                    refresh.edits.removals.clear();
                    self.sync.playlist_refreshes.push_back(refresh);
                }
            }
            Err(error) => {
                if self.error.is_none() {
                    self.sync.playlist_metadata_error = Some((refresh.id.clone(), error.clone()));
                    self.error = Some(error);
                }
                refresh.readback = PlaylistReadback::Failed;
                self.sync.playlist_refreshes.push_back(refresh);
            }
        }
        self.request_playlist_metadata(cx);
        cx.notify();
    }

    fn publish_playlist_metadata(&mut self, metadata: PlaylistMetadata, refresh: &PlaylistRefresh) {
        if self.catalog_requests.is_loading(CatalogTarget::Page) {
            self.sync.page_changes.push(PageChange::PlaylistEdits(
                refresh.clone(),
                Some(Box::new(metadata.clone())),
            ));
        }
        for (page, route) in self.visited_pages_mut() {
            metadata.apply(page, route);
        }
        self.forget_read_ahead();
        self.page_cache
            .retain(|entry| !matches_playlist(&entry.route, &metadata.id));
        self.disk_page_cache
            .invalidate(CacheKey::browse_id(&playlist_page_id(&metadata.id)));
        if matches_playlist(&self.route, &metadata.id)
            && let Some(active) = &mut self.forward_page
        {
            active.fetched_at = None;
        }
        self.patch_sidebar(
            &refresh.id,
            SidebarChange {
                metadata: Some(metadata),
                ..Default::default()
            },
        );
    }

    fn patch_sidebar(&mut self, id: &str, change: SidebarChange) {
        let id = id.trim_start_matches("VL");
        for playlist in &mut self.sidebar_playlists {
            if playlist.id.trim_start_matches("VL") == id {
                change.apply(playlist);
            }
        }
        if self.catalog_requests.is_loading(CatalogTarget::Sidebar) {
            let pending = self.sync.sidebar_changes.entry(id.into()).or_default();
            pending.title = change.title.or(pending.title.take());
            pending.metadata = change.metadata.or(pending.metadata.take());
        }
        if self.account.is_some() && self.sync.sidebar_loaded {
            self.persist_sidebar_cache();
        }
    }

    pub(super) fn playlist_reloaded(
        &mut self,
        page: &Page,
        account_generation: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(browse_id) = self.route.collection_browse_id(self.account.is_some()) else {
            return true;
        };
        let id = browse_id.trim_start_matches("VL");
        let Some(refresh) =
            self.sync.playlist_refreshes.iter().find(|refresh| {
                refresh.id == id && refresh.readback != PlaylistReadback::AwaitingPage
            })
        else {
            return true;
        };
        let pending = refresh.readback == PlaylistReadback::Queued;
        // Check the unpatched response. Replayed local removals cannot prove
        // that the service has caught up with the acknowledged edit.
        let order = refresh.order_page().map_or(Some(true), |order| {
            crate::catalog::playlist_order_visible(page, order)
        });
        let additions = refresh.edits.addition_ids();
        let strict = !(page.continuation.is_some() && !refresh.edits.removals.is_empty())
            && order == Some(true)
            && crate::catalog::playlist_occurrences_visible(
                page,
                &additions,
                &refresh.edits.removals,
            );
        let reflected = if pending {
            strict
        } else {
            crate::catalog::playlist_metadata_visible(page, &additions, &refresh.edits.removals)
        };
        if account_generation < refresh.account_generation || !reflected {
            return false;
        }
        let mut refresh = refresh.clone();
        if let Ok(metadata) = PlaylistMetadata::from_page(refresh.id.clone(), page) {
            self.cancel_playlist_refresh(&metadata.id, cx);
            // Failed readback recovers to the server order. Known additions still
            // need their rows through this same reply, before the record is retired.
            if !pending {
                refresh.moved = false;
            }
            self.sync
                .page_changes
                .push(PageChange::PlaylistEdits(refresh.clone(), None));
            self.publish_playlist_metadata(metadata, &refresh);
            return strict;
        }
        false
    }

    fn cancel_playlist_refresh(&mut self, id: &str, cx: &mut Context<Self>) {
        let id = id.trim_start_matches("VL");
        let active = self
            .sync
            .next_playlist_read()
            .is_some_and(|index| self.sync.playlist_refreshes[index].id == id);
        self.sync
            .playlist_refreshes
            .retain(|refresh| refresh.id != id);
        self.sync.page_changes.retain(
            |change| !matches!(change, PageChange::PlaylistEdits(refresh, _) if refresh.id == id),
        );
        self.clear_playlist_error(id);
        if active {
            self.catalog_requests
                .cancel(CatalogTarget::PlaylistMetadata);
            self.request_playlist_metadata(cx);
        }
    }

    fn clear_playlist_error(&mut self, id: &str) {
        if self
            .sync
            .playlist_metadata_error
            .as_ref()
            .is_some_and(|(playlist, _)| playlist == id)
            && let Some((_, error)) = self.sync.playlist_metadata_error.take()
            && self.error.as_ref() == Some(&error)
            && self.sync.page_error.as_ref() != Some(&error)
        {
            self.error = None;
        }
    }

    pub(super) fn revalidate_page(&mut self, cx: &mut Context<Self>) {
        // The page on screen is about to give way, and a read now would drop the navigation.
        if self.pending_navigation.is_some() {
            self.sync.page_reload = None;
            return;
        }
        let query = self.route.page_query(&self.page);
        self.request(Query::Revalidate(Box::new(query)), cx);
    }

    pub(super) fn patch_confirmed(&mut self, mutation: &Mutation, cx: &mut Context<Self>) {
        let anchor = self.page_anchor();
        if self.catalog_requests.is_loading(CatalogTarget::Page) {
            self.sync
                .page_changes
                .push(PageChange::Confirmed(Box::new(mutation.clone())));
        }
        for (page, route) in self.visited_pages_mut() {
            patch_page(page, route, mutation);
        }
        for track in &mut self.autoplay_tracks {
            patch_track(track, mutation);
        }
        let related = self.player_page.related_shelves_mut();
        let suggested = match &mut self.suggestions {
            Some(suggestions) => {
                for row in &mut suggestions.tracks {
                    patch_track(&mut row.track, mutation);
                }
                suggestions.related.as_mut_slice()
            }
            None => &mut [],
        };
        for item in related
            .iter_mut()
            .chain(suggested)
            .flat_map(|shelf| &mut shelf.items)
        {
            patch_item(item, mutation);
        }
        if let Mutation::RemoveFromPlaylist { id, entries } = mutation
            && matches_playlist(&self.route, id)
        {
            self.selected_songs.retain(|track| {
                !PlaylistEntry::of(track).is_some_and(|entry| entries.contains(&entry))
            });
        }
        for refresh in &mut self.sync.playlist_refreshes {
            if let Some(order) = &mut refresh.rows {
                let route = Route::Browse(BrowseLink::new(format!("VL{}", refresh.id), "Playlist"));
                patch_page(&mut Arc::make_mut(order).page, &route, mutation);
            }
        }
        if matches!(mutation, Mutation::EpisodeForLater { save: true, .. })
            || matches!(
                mutation,
                Mutation::SongLibrary { track, save: true } if track.details.episode.is_some()
            )
        {
            self.sync.has_saved_episodes = true;
        }
        if let Mutation::DeletePlaylist { id } = mutation {
            let id = id.trim_start_matches("VL");
            self.sync.deleted_playlists.insert(id.to_owned());
            self.cancel_playlist_refresh(id, cx);
            remove_sidebar_playlist_entry(
                &mut self.sidebar_playlists,
                &mut self.sync.sidebar_coverage.first_page_len,
                id,
            );
        }
        if let Mutation::CollectionLibrary { collection, save } = mutation
            && is_playlist_collection_id(&collection.id)
        {
            if *save {
                insert_sidebar_playlist_entry(
                    &mut self.sidebar_playlists,
                    &mut self.sync.sidebar_coverage.first_page_len,
                    collection,
                );
            } else {
                remove_sidebar_playlist_entry(
                    &mut self.sidebar_playlists,
                    &mut self.sync.sidebar_coverage.first_page_len,
                    &collection.id,
                );
            }
            // A guide read from before the change would undo it, so a new one replaces it.
            if self.catalog_requests.is_loading(CatalogTarget::Sidebar) {
                self.request(Query::Revalidate(Box::new(Query::SidebarPlaylists)), cx);
            }
        }
        if let Mutation::EditPlaylist { id, title, .. } = mutation {
            self.patch_sidebar(
                id,
                SidebarChange {
                    title: Some(title.trim().into()),
                    ..Default::default()
                },
            );
        }
        self.rebuild_rows();
        self.restore_page_anchor(&anchor);
        self.sync_disk_cache_after_mutation(mutation);
        self.sync.confirmed_edits.push(mutation.clone());
        cx.notify();
    }

    pub(super) fn sync_disk_cache_after_mutation(&mut self, mutation: &Mutation) {
        if self.account.is_none() || !self.disk_page_cache.is_enabled() {
            return;
        }
        // The page on screen already shows the change, so it can replace its entry. A
        // playlist whose songs changed waits for a read that confirms its order and totals.
        let songs_changed = matches!(
            mutation,
            Mutation::AddToPlaylist { id, .. }
                | Mutation::RemoveFromPlaylist { id, .. }
                | Mutation::MoveInPlaylist { id, .. }
                if matches_playlist(&self.route, id)
        );
        let shown = self.page_cache_key().filter(|_| {
            !songs_changed
                && !self.sync.page_custom_reload
                && !self.page_blank()
                && self.sync.page_error.is_none()
                && !self.sync.page_from_disk
                && !self.catalog_requests.is_loading(CatalogTarget::Page)
        });
        let targets = mutation_cache_targets(mutation);
        let mut keys: Vec<CacheKey> = targets
            .sections
            .into_iter()
            .map(CacheKey::Library)
            .collect();
        keys.extend(targets.pages.iter().map(|id| CacheKey::browse_id(id)));
        if targets.home {
            keys.push(CacheKey::Home);
        }
        // Confirmed changes patch the browse page on screen, whatever it shows.
        if let Some(key @ CacheKey::Browse(_)) = shown
            && !keys.contains(&key)
        {
            keys.push(key);
        }
        let deleted = match mutation {
            Mutation::DeletePlaylist { id } => Some(CacheKey::browse_id(&playlist_page_id(id))),
            _ => None,
        };
        for key in keys {
            if shown == Some(key) && deleted != Some(key) {
                self.save_page_cache(key);
            } else {
                self.disk_page_cache.invalidate(key);
            }
        }
        for section in targets.unpatched {
            self.disk_page_cache.invalidate(CacheKey::Library(section));
        }
        match targets.sidebar {
            SidebarCacheAction::Keep => {}
            SidebarCacheAction::Invalidate => {
                self.disk_page_cache.invalidate(CacheKey::Sidebar);
            }
            SidebarCacheAction::PersistOrInvalidate => {
                if self.sync.sidebar_loaded {
                    self.persist_sidebar_cache();
                } else {
                    self.disk_page_cache.invalidate(CacheKey::Sidebar);
                }
            }
        }
    }
}

pub(super) fn is_playlist_collection_id(id: &str) -> bool {
    !id.starts_with("MPRE") && !id.starts_with("UC") && !id.starts_with("MPSP")
}

fn insert_sidebar_playlist_entry(
    playlists: &mut Vec<Collection>,
    first_page_len: &mut usize,
    collection: &Collection,
) {
    let id = collection.id.trim_start_matches("VL");
    if id.is_empty()
        || playlists
            .iter()
            .any(|entry| entry.id.trim_start_matches("VL") == id)
    {
        return;
    }
    let mut entry = collection.clone();
    entry.details.saved = Some(true);
    playlists.insert(0, entry);
    *first_page_len += 1;
}

fn remove_sidebar_playlist_entry(
    playlists: &mut Vec<Collection>,
    first_page_len: &mut usize,
    id: &str,
) {
    let id = id.trim_start_matches("VL");
    let mut index = 0;
    let boundary = *first_page_len;
    playlists.retain(|collection| {
        let keep = collection.id.trim_start_matches("VL") != id;
        if !keep && index < boundary {
            *first_page_len = first_page_len.saturating_sub(1);
        }
        index += 1;
        keep
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarCacheAction {
    Keep,
    Invalidate,
    PersistOrInvalidate,
}

#[derive(Debug, PartialEq, Eq)]
struct MutationCacheTargets {
    sections: Vec<Section>,
    /// Library lists the change reaches that no patch can show, so their entries
    /// always go, even for the page on screen.
    unpatched: Vec<Section>,
    /// Browse IDs whose default page shows the change.
    pages: Vec<String>,
    home: bool,
    sidebar: SidebarCacheAction,
}

fn playlist_page_id(id: &str) -> String {
    format!("VL{}", id.trim_start_matches("VL"))
}

impl MutationCacheTargets {
    fn includes(&self, key: CacheKey) -> bool {
        match key {
            CacheKey::Library(section) => {
                self.sections.contains(&section) || self.unpatched.contains(&section)
            }
            CacheKey::Home => self.home,
            CacheKey::Browse(_) => self.pages.iter().any(|id| CacheKey::browse_id(id) == key),
            _ => false,
        }
    }
}

fn mutation_cache_targets(mutation: &Mutation) -> MutationCacheTargets {
    let mut sections = Vec::new();
    let mut unpatched = Vec::new();
    let mut pages = Vec::new();
    let mut home = false;
    let mut sidebar = SidebarCacheAction::Keep;
    match mutation {
        Mutation::RateSong { .. } => {
            sections.push(Section::Liked);
            // A like also adds the song, and with it its album and artist, to the Library.
            unpatched.extend([
                Section::Landing,
                Section::Songs,
                Section::Albums,
                Section::Artists,
            ]);
        }
        Mutation::SongLibrary { track, .. } => {
            if track.details.episode.is_some() {
                sections.push(Section::Episodes);
                sidebar = SidebarCacheAction::Invalidate;
            } else {
                sections.push(Section::Songs);
            }
            sections.push(Section::Landing);
        }
        Mutation::EpisodeForLater { .. } => {
            sections.push(Section::Episodes);
            sections.push(Section::Landing);
            sidebar = SidebarCacheAction::Invalidate;
        }
        Mutation::CollectionLibrary { collection, .. } => {
            sections.push(Section::Landing);
            pages.push(if is_playlist_collection_id(&collection.id) {
                playlist_page_id(&collection.id)
            } else {
                collection.id.clone()
            });
            if collection.id.starts_with("MPRE") {
                sections.push(Section::Albums);
            } else if collection.id.starts_with("UC") {
                sections.extend([
                    Section::Artists,
                    Section::Subscriptions,
                    Section::Profiles,
                    Section::Channels,
                ]);
            } else if collection.id.starts_with("MPSP") {
                sections.push(Section::Podcasts);
            } else {
                sections.push(Section::Playlists);
                sidebar = SidebarCacheAction::Invalidate;
            }
        }
        Mutation::DeletePlaylist { id } => {
            sections.push(Section::Landing);
            sections.push(Section::Playlists);
            pages.push(playlist_page_id(id));
            sidebar = SidebarCacheAction::PersistOrInvalidate;
        }
        Mutation::EditPlaylist { id, .. } => {
            sections.push(Section::Landing);
            sections.push(Section::Playlists);
            pages.push(playlist_page_id(id));
        }
        Mutation::RemoveFromPlaylist { id, .. }
        | Mutation::MoveInPlaylist { id, .. }
        | Mutation::AddToPlaylist { id, .. } => {
            sections.push(Section::Landing);
            sections.push(Section::Playlists);
            match id.trim_start_matches("VL") {
                "SE" => {
                    sections.push(Section::Episodes);
                    sidebar = SidebarCacheAction::Invalidate;
                }
                "LM" => {
                    sections.push(Section::Liked);
                }
                _ => pages.push(playlist_page_id(id)),
            }
        }
        Mutation::RemoveHistory { .. } => {
            sections.push(Section::History);
        }
        Mutation::DismissCard { .. } | Mutation::RestoreCard { .. } => home = true,
        Mutation::CreatePlaylist { .. }
        | Mutation::RemoveSearchHistory { .. }
        | Mutation::VoteComment { .. }
        | Mutation::PostComment { .. } => {}
    }
    MutationCacheTargets {
        sections,
        unpatched,
        pages,
        home,
        sidebar,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::{
        PageChange, PageCoverage, PlaylistMetadata, SidebarChange, SyncState, merge_page,
        needs_refresh, patch_page,
    };
    use crate::{
        account::{Mutation, PlaylistEntry},
        app::Route,
        catalog::{BrowseLink, Collection, Item, Page, Rating, Shelf, ShelfLayout, Track},
    };
    use serde_json::json;
    use std::time::{Duration, Instant};

    #[test]
    fn playlist_guide_keeps_its_owner_and_uses_tracks_instead_of_views() {
        for (stats, expected) in [
            ("3 views • 2 tracks • 5 minutes", "2 tracks"),
            ("3 views • 0 tracks", "0 tracks"),
            ("2 songs • 5 minutes", "2 songs"),
        ] {
            let page = crate::catalog::parse_page(
                &json!({"header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"Playlist"}, "secondSubtitle":{"simpleText":stats},
                "facepile":{"avatarStackViewModel":{"text":{"content":"Different header owner"}}}
            }},"contents":[]}),
                "Playlist",
            )
            .unwrap();
            let metadata = PlaylistMetadata::from_page("playlist".into(), &page).unwrap();
            let mut playlist = Collection {
                id: "VLplaylist".into(),
                title: "Playlist".into(),
                subtitle: "Original service owner • 3 tracks".into(),
                thumbnail: None,
                details: Default::default(),
            };
            SidebarChange {
                metadata: Some(metadata),
                ..Default::default()
            }
            .apply(&mut playlist);
            assert_eq!(
                playlist.subtitle,
                format!("Original service owner • {expected}")
            );
        }
    }

    pub(in crate::app) fn page(count: usize, continuation: bool) -> Page {
        let mut page = crate::catalog::parse_page(&json!({"contents":[],"nextContinuationData":if continuation { json!({"continuation":"next"}) } else { serde_json::Value::Null }}), "Playlist").unwrap();
        page.shelves.push(Shelf { rows_per_column: None, strapline: String::new(), link: None, title: "Songs".into(), thumbnail: None, layout: ShelfLayout::Songs, more: None, items:(0..count).map(|index| {
            let mut track: Track = serde_json::from_value(json!({"id":format!("{index:011}"),"title":format!("Song {}",index+1),"artist":"Synthetic artist"})).unwrap();
            track.details.set_video_id = Some(format!("occurrence-{index}")); Item::from(track)
        }).collect() });
        page
    }

    #[test]
    fn batch_append_keeps_distinct_occurrences_and_ignores_replayed_ids() {
        let mut destination = page(1, false);
        let route = Route::Browse(BrowseLink::new("VLPLtest", "Playlist"));
        let source = destination.tracks().remove(0);
        let mut second = source.clone();
        second.details.set_video_id = Some("second".into());
        let mut third = source.clone();
        third.details.set_video_id = Some("third".into());
        let batch = [source, second.clone(), second, third].map(std::sync::Arc::new);

        assert!(super::append_added(
            &mut destination,
            &route,
            "PLtest",
            &batch,
        ));
        assert!(!super::append_added(
            &mut destination,
            &route,
            "PLtest",
            &batch,
        ));
        let occurrences: Vec<_> = destination
            .tracks()
            .into_iter()
            .map(|track| track.details.set_video_id.unwrap())
            .collect();
        assert_eq!(occurrences, ["occurrence-0", "second", "third"]);
    }

    #[test]
    fn focus_refresh_waits_three_minutes() {
        let now = Instant::now();
        assert!(!needs_refresh(
            Some(now.checked_sub(Duration::from_secs(179)).unwrap()),
            now
        ));
        assert!(needs_refresh(
            Some(now.checked_sub(Duration::from_secs(180)).unwrap()),
            now
        ));
        assert!(needs_refresh(None, now));
    }

    #[test]
    fn confirmed_collection_save_updates_header_without_changing_subscriptions() {
        let mut page = crate::catalog::parse_page(
            &json!({"header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"Album"},
                "buttons":[{"toggleButtonRenderer":{
                    "defaultIcon":{"iconType":"BOOKMARK_BORDER"},"isToggled":false
                }}]
            }},"contents":[]}),
            "Album",
        )
        .unwrap();
        let collection = Collection {
            id: "MPREalbum".into(),
            title: "Album".into(),
            subtitle: String::new(),
            thumbnail: None,
            details: Default::default(),
        };
        let route = Route::Browse(BrowseLink::new(&collection.id, &collection.title));
        for save in [true, false] {
            patch_page(
                &mut page,
                &route,
                &Mutation::CollectionLibrary {
                    collection: collection.clone(),
                    save,
                },
            );
            let header = page.header.as_ref().unwrap();
            assert_eq!(header.collection.saved, Some(save));
            assert_eq!(header.subscribed, None);
        }
    }

    pub(in crate::app) fn response(
        shelves: &[(&str, Vec<usize>)],
        token: Option<&str>,
        occurrences: bool,
    ) -> Page {
        let contents: Vec<_> = shelves.iter().map(|(title, rows)| json!({
            "musicShelfRenderer": {
                "title": {"runs": [{"text": title}]},
                "contents": rows.iter().map(|index| json!({
                    "musicResponsiveListItemRenderer": {
                        "playlistItemData": {
                            "videoId": format!("{index:011}"),
                            "setVideoId": occurrences.then(|| format!("occurrence-{index}"))
                        },
                        "flexColumns": [
                            {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": format!("Song {}", index+1)}]}}},
                            {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Synthetic artist"}]}}}
                        ]
                    }
                })).collect::<Vec<_>>()
            }
        })).collect();
        crate::catalog::parse_page(&json!({
            "continuationContents": {"sectionListContinuation": {
                "contents": contents,
                "continuations": token.map(|token| vec![json!({"nextContinuationData": {"continuation": token}})]).unwrap_or_default()
            }}
        }), "Synthetic library").unwrap()
    }

    fn sidebar_page(ids: &[&str], token: Option<&str>) -> Page {
        let mut page = response(&[("Playlists", vec![0])], token, false);
        page.shelves[0].items = ids
            .iter()
            .map(|id| {
                Item::Collection(
                    serde_json::from_value(
                        json!({"id":id,"title":id,"subtitle":"Synthetic playlist"}),
                    )
                    .unwrap(),
                )
            })
            .collect();
        page
    }

    /// Edits persist the sidebar to disk only once it has loaded, so a renewal that cancels the
    /// first sidebar read must not let the next edit overwrite the cache with an empty sidebar.
    #[test]
    fn cancelling_sidebar_work_keeps_an_unloaded_sidebar_unloaded() {
        let mut sync = SyncState::default();
        sync.cancel_playlist_refreshes();
        assert!(!sync.sidebar_loaded);

        let mut playlists = Vec::new();
        sync.update_sidebar(&mut playlists, sidebar_page(&["VLa"], None), false, false);
        sync.cancel_playlist_refreshes();
        assert!(sync.sidebar_loaded);
    }

    #[test]
    fn sidebar_refresh_replaces_first_page_order_and_deduplicates_loaded_continuations() {
        let mut sync = SyncState::default();
        let mut playlists = Vec::new();
        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLa", "VLb", "VLc"], Some("first-tail")),
            false,
            false,
        );
        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLc", "VLd", "VLe"], Some("loaded-tail")),
            true,
            false,
        );
        assert_eq!(
            playlists
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["VLa", "VLb", "VLc", "VLd", "VLe"]
        );
        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLd", "VLb", "VLd", "VLLM", "VLSE"], Some("fresh-tail")),
            false,
            true,
        );
        assert_eq!(
            playlists
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["VLd", "VLb", "VLc", "VLe"]
        );
        assert_eq!(
            sync.sidebar_continuation.as_ref().unwrap().token(),
            "loaded-tail"
        );
        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLb"], Some("fresh-tail-2")),
            false,
            true,
        );
        assert_eq!(
            playlists
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["VLb", "VLc", "VLe"]
        );
    }

    #[test]
    fn complete_sidebar_refresh_adopts_server_order_and_removals() {
        let mut sync = SyncState::default();
        let mut playlists = Vec::new();
        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLa", "VLb", "VLc"], Some("tail")),
            false,
            false,
        );
        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLc", "VLb"], None),
            false,
            true,
        );
        assert_eq!(
            playlists
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["VLc", "VLb"]
        );
        assert!(sync.sidebar_continuation.is_none());
        sync.update_sidebar(&mut playlists, sidebar_page(&[], None), false, true);
        assert!(playlists.is_empty());
    }

    #[test]
    fn sidebar_refresh_without_loaded_continuations_replaces_the_whole_old_first_page() {
        let mut sync = SyncState::default();
        let mut playlists = Vec::new();
        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLa", "VLb"], Some("stale-tail")),
            false,
            false,
        );
        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLb"], Some("new-tail")),
            false,
            true,
        );
        assert_eq!(
            playlists
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["VLb"]
        );
        assert_eq!(
            sync.sidebar_continuation.as_ref().unwrap().token(),
            "new-tail"
        );
    }

    fn ids(page: &Page) -> Vec<String> {
        page.shelves
            .iter()
            .flat_map(|shelf| &shelf.items)
            .map(|item| item.id().to_owned())
            .collect()
    }

    #[test]
    fn first_page_refresh_adopts_order_removals_and_new_likes_preserving_450_deeper_rows() {
        let mut loaded = response(&[("Songs", (0..50).collect())], Some("page-2"), true);
        for start in (50..500).step_by(50) {
            loaded.shelves.extend(
                response(
                    &[("Songs", (start..start + 50).collect())],
                    Some("page-11"),
                    true,
                )
                .shelves,
            );
        }
        loaded.continuation = response(&[], Some("page-11"), true).continuation;
        let mut coverage = PageCoverage {
            first_page_len: 1,
            continued: true,
        };
        // A new like arrives first and pushes the old last row off the page. All other
        // first-page songs are reversed. None of the loaded tail is covered.
        let mut fresh_rows = vec![900];
        fresh_rows.extend((0..49).rev());
        let fresh = response(&[("Songs", fresh_rows)], Some("fresh-page-2"), true);
        let expected_prefix = ids(&fresh);
        let expected_tail = ids(&response(&[("Songs", (49..500).collect())], None, true));
        merge_page(&mut loaded, fresh, &mut coverage);
        let actual = ids(&loaded);
        assert_eq!(&actual[..50], expected_prefix);
        assert_eq!(&actual[50..], expected_tail);
        assert_eq!(loaded.continuation.as_ref().unwrap().token(), "page-11");
        assert!(loaded.retained_previous_tail);

        // A shorter first response still replaces the entire previous span.
        merge_page(
            &mut loaded,
            response(&[("Songs", vec![900, 48])], Some("next"), true),
            &mut coverage,
        );
        assert_eq!(loaded.tracks().len(), 453);
        assert_eq!(&ids(&loaded)[2..], expected_tail);
    }

    #[test]
    fn podcast_revalidation_replays_the_filtered_view_and_keeps_only_its_pages() {
        use crate::{
            app::Query,
            catalog::{
                parse_page,
                tests::{episode, podcast_reload_fixture},
            },
        };

        let podcast = |sort: &str, selected, id, next| {
            let mut payload = podcast_reload_fixture(sort, selected);
            payload["continuationContents"]["musicShelfContinuation"]["contents"] =
                json!([episode(&format!("{id:011}"), &format!("Episode {id}"))]);
            payload["continuationContents"]["sectionListContinuation"]["continuations"] =
                json!([{"nextContinuationData":{"continuation":next}}]);
            parse_page(&payload, "Podcast").unwrap()
        };
        let all_episodes = podcast("Oldest", false, 0, "all-next");
        let route = Route::Browse(BrowseLink::new("MPSPPLshow", "Podcast"));
        assert!(matches!(route.page_query(&all_episodes), Query::Browse(_)));
        let apply_filter = &all_episodes.podcast.as_ref().unwrap().chips[0]
            .reload
            .as_ref()
            .unwrap();
        let mut loaded = podcast("Oldest", true, 1, "filtered-next").with_reload(apply_filter);
        let tail = podcast("Oldest", true, 2, "filtered-tail");
        loaded.shelves.extend(tail.shelves);
        loaded.continuation = tail.continuation;
        let mut coverage = PageCoverage {
            first_page_len: 1,
            continued: true,
        };

        let Query::Reload(reload) = route.page_query(&loaded) else {
            panic!("Back must request the restored podcast view");
        };
        assert_eq!(reload.token(), "apply-filter");
        merge_page(
            &mut loaded,
            podcast("Oldest", true, 3, "new-next").with_reload(&reload),
            &mut coverage,
        );
        assert_eq!(ids(&loaded), [3, 2].map(|id| format!("{id:011}")));
        assert_eq!(
            loaded.continuation.as_ref().unwrap().token(),
            "filtered-tail"
        );

        for fresh in [all_episodes, podcast("Newest", true, 4, "newest-next")] {
            let mut page = loaded.clone();
            let mut coverage = coverage;
            let expected = ids(&fresh);
            let next = fresh.continuation.as_ref().unwrap().token().to_owned();
            merge_page(&mut page, fresh, &mut coverage);
            assert_eq!(ids(&page), expected);
            assert_eq!(page.continuation.as_ref().unwrap().token(), next);
            assert!(!coverage.continued);
        }
    }

    #[test]
    fn refreshed_occurrences_are_removed_from_deeper_pages_without_removing_repeated_songs() {
        let mut loaded = response(
            &[("Songs", vec![0, 1]), ("Songs", vec![2, 3, 4])],
            Some("tail"),
            true,
        );
        let repeated = loaded.shelves[1].items[2]
            .track_mut()
            .expect("track fixture");
        repeated.id = format!("{:011}", 3);
        let mut coverage = PageCoverage {
            first_page_len: 1,
            continued: true,
        };
        merge_page(
            &mut loaded,
            response(&[("Songs", vec![3, 1])], Some("next"), true),
            &mut coverage,
        );
        assert_eq!(ids(&loaded), [3, 1, 2, 3].map(|id| format!("{id:011}")));
        assert_eq!(
            loaded.tracks()[3].details.set_video_id.as_deref(),
            Some("occurrence-4")
        );
    }

    #[test]
    fn history_replay_moves_into_today_and_drops_its_old_day_bucket_occurrence() {
        let mut loaded = response(
            &[
                ("Today", vec![0, 1]),
                ("Yesterday", vec![2, 3]),
                ("Last week", vec![4, 5]),
            ],
            Some("older"),
            false,
        );
        let mut coverage = PageCoverage {
            first_page_len: 1,
            continued: true,
        };
        merge_page(
            &mut loaded,
            response(
                &[("Today", vec![2, 0, 1]), ("Yesterday", vec![3])],
                Some("next"),
                false,
            ),
            &mut coverage,
        );
        assert_eq!(
            loaded
                .shelves
                .iter()
                .map(|shelf| shelf.title.as_str())
                .collect::<Vec<_>>(),
            ["Today", "Yesterday", "Last week"]
        );
        assert_eq!(
            ids(&loaded),
            [2, 0, 1, 3, 4, 5].map(|id| format!("{id:011}"))
        );
        assert_eq!(loaded.continuation.as_ref().unwrap().token(), "older");
        assert_eq!(coverage.first_page_len, 2);
    }

    #[test]
    fn a_first_page_refresh_keeps_rows_pushed_off_its_end_but_not_removed_ones() {
        let cases: [(&[usize], &[usize]); 4] = [
            // Two new songs push two known ones down to the second page.
            (&[8, 9, 0, 1], &[8, 9, 0, 1, 2, 3, 4, 5]),
            // The app had already added the first song itself, so its page was longer.
            (&[0, 1, 2], &[0, 1, 2, 3, 4, 5]),
            // The last song was removed elsewhere, so the second page moved up.
            (&[0, 1, 2, 4], &[0, 1, 2, 4, 5]),
            // Nothing in common: the rows between the two are unknown.
            (&[6, 7, 8, 9], &[6, 7, 8, 9, 4, 5]),
        ];
        for (fresh, expected) in cases {
            let mut loaded = response(
                &[
                    ("Today", vec![0, 1]),
                    ("Yesterday", vec![2, 3]),
                    ("Older", vec![4, 5]),
                ],
                Some("tail"),
                false,
            );
            let mut coverage = PageCoverage {
                first_page_len: 2,
                continued: true,
            };
            let fresh = response(&[("Today", fresh.to_vec())], Some("next"), false);
            merge_page(&mut loaded, fresh, &mut coverage);
            let expected: Vec<_> = expected.iter().map(|id| format!("{id:011}")).collect();
            assert_eq!(ids(&loaded), expected);
            assert_eq!(coverage.first_page_len, 1);
        }
    }

    #[test]
    fn complete_responses_are_authoritative_without_a_collection_header() {
        let mut loaded = response(
            &[("Today", vec![0, 1]), ("Yesterday", vec![2, 3])],
            Some("next"),
            false,
        );
        let mut coverage = PageCoverage {
            first_page_len: 1,
            continued: true,
        };
        merge_page(
            &mut loaded,
            response(&[("Today", vec![3, 0])], None, false),
            &mut coverage,
        );
        assert_eq!(ids(&loaded), [3, 0].map(|id| format!("{id:011}")));
        assert!(loaded.continuation.is_none());
        assert!(!coverage.continued);
        merge_page(&mut loaded, response(&[], None, false), &mut coverage);
        assert!(loaded.shelves.is_empty());
    }

    #[test]
    fn a_first_page_without_loaded_continuations_adopts_the_new_continuation() {
        let mut loaded = response(&[("Songs", vec![0, 1])], Some("stale"), true);
        let mut coverage = PageCoverage {
            first_page_len: 1,
            continued: false,
        };
        merge_page(
            &mut loaded,
            response(&[("Songs", vec![1, 2])], Some("fresh"), true),
            &mut coverage,
        );
        assert_eq!(ids(&loaded), [1, 2].map(|id| format!("{id:011}")));
        assert_eq!(loaded.continuation.as_ref().unwrap().token(), "fresh");
    }

    #[test]
    fn a_song_liked_while_more_songs_load_joins_the_list_once() {
        let route = Route::Browse(BrowseLink::new("VLLM", "Liked Music"));
        let song = |id: &str| {
            crate::queue_source::tests::watch(&[id], None, None)
                .queue
                .remove(0)
        };
        let rate =
            |track, rating| PageChange::Confirmed(Box::new(Mutation::RateSong { track, rating }));
        let mut next = response(&[("Songs", vec![1, 2])], None, false);

        rate(song("newlikesong"), Rating::Like).apply(&mut next, &route, false, &mut None);
        assert_eq!(ids(&next), [1, 2].map(|id| format!("{id:011}")));

        rate(song("00000000002"), Rating::Indifferent).apply(&mut next, &route, false, &mut None);
        assert_eq!(ids(&next), ["00000000001"]);
    }

    #[test]
    fn confirmed_removal_and_move_patch_only_the_requested_occurrence() {
        let mut loaded = page(500, false);
        let route = Route::Browse(BrowseLink::new("VLplaylist", "Playlist"));
        patch_page(
            &mut loaded,
            &route,
            &Mutation::RemoveFromPlaylist {
                id: "playlist".into(),
                entries: vec![PlaylistEntry {
                    video_id: "00000000000".into(),
                    set_video_id: "occurrence-400".into(),
                }],
            },
        );
        assert_eq!(loaded.tracks().len(), 499);
        assert!(
            !loaded
                .tracks()
                .iter()
                .any(|track| track.details.set_video_id.as_deref() == Some("occurrence-400"))
        );
        patch_page(
            &mut loaded,
            &route,
            &Mutation::MoveInPlaylist {
                id: "playlist".into(),
                set_video_id: "occurrence-499".into(),
                before: Some("occurrence-1".into()),
            },
        );
        assert_eq!(
            loaded.tracks()[1].details.set_video_id.as_deref(),
            Some("occurrence-499")
        );
        assert_eq!(
            loaded.tracks()[2].details.set_video_id.as_deref(),
            Some("occurrence-1")
        );
    }

    #[test]
    fn sidebar_tracks_saved_episodes_presence_and_owner_only_subtitles() {
        let mut sync = SyncState::default();
        let mut playlists = Vec::new();
        assert!(!sync.has_saved_episodes);

        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLLM", "VLa"], None),
            false,
            false,
        );
        assert!(
            !sync.has_saved_episodes,
            "Episodes for Later stays hidden when VLSE is absent"
        );
        assert_eq!(playlists.len(), 1);

        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLLM", "VLSE", "VLa"], Some("tail")),
            false,
            true,
        );
        assert!(
            sync.has_saved_episodes,
            "VLSE in the guide response enables Episodes for Later"
        );
        assert_eq!(
            playlists.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["VLa"]
        );

        sync.update_sidebar(&mut playlists, sidebar_page(&["VLb"], None), true, false);
        assert!(
            sync.has_saved_episodes,
            "Appending continuations preserves has_saved_episodes"
        );

        sync.update_sidebar(
            &mut playlists,
            sidebar_page(&["VLLM", "VLa"], None),
            false,
            true,
        );
        assert!(
            !sync.has_saved_episodes,
            "Refreshing without VLSE hides Episodes for Later again"
        );

        for (raw, expected) in [
            ("nymadeap • 2,538 tracks", "nymadeap"),
            ("nymadeap • 1 track", "nymadeap"),
            ("nymadeap • 42 songs", "nymadeap"),
            ("nymadeap • 1 song", "nymadeap"),
            ("nymadeap • No tracks", "nymadeap"),
            ("Auto playlist", "Auto playlist"),
            ("YouTube Music", "YouTube Music"),
            ("0 tracks", "0 tracks"),
            ("Album • Artist", "Album • Artist"),
        ] {
            assert_eq!(
                crate::app::sidebar::sidebar_subtitle(raw),
                expected,
                "sidebar_subtitle({raw:?})"
            );
        }
    }

    #[test]
    fn rate_song_patches_all_liked_music_route_variants() {
        use crate::{account::Section, catalog::Rating};

        let sample = page(1, false).tracks().remove(0);
        for route in [
            Route::Liked,
            Route::Library(Section::Liked),
            Route::Browse(BrowseLink::new("VLLM", "Liked Music")),
        ] {
            let mut liked_page = page(1, false);
            patch_page(
                &mut liked_page,
                &route,
                &Mutation::RateSong {
                    track: sample.clone(),
                    rating: Rating::Indifferent,
                },
            );
            assert!(liked_page.tracks().is_empty());

            patch_page(
                &mut liked_page,
                &route,
                &Mutation::RateSong {
                    track: sample.clone(),
                    rating: Rating::Like,
                },
            );
            assert_eq!(liked_page.tracks().len(), 1);
            assert_eq!(liked_page.tracks()[0].id, sample.id);
        }
    }

    #[test]
    fn playlist_sort_and_reload_chips_keep_only_matching_partial_views() {
        use crate::catalog::{Continuation, LibraryFilters, SortChoice};

        let sort_choice = |label: &str, selected: bool, token: &str| SortChoice {
            label: label.into(),
            selected,
            reload: Some(Continuation::from_response(token, &json!({}), None).unwrap()),
        };

        // Sorted playlist keeps its pagination tail only when the fresh page has the
        // same selected `playlist_sort` label.
        let mut sorted_loaded = response(&[("Songs", vec![0, 1])], Some("sorted-next"), true);
        sorted_loaded.playlist_sort = vec![
            sort_choice("Default ordering", false, "default-tok"),
            sort_choice("Title", true, "title-tok"),
        ];
        sorted_loaded
            .shelves
            .extend(response(&[("Songs", vec![2, 3])], Some("sorted-tail"), true).shelves);
        sorted_loaded.continuation = response(&[], Some("sorted-tail"), true).continuation;
        let mut coverage = PageCoverage {
            first_page_len: 1,
            continued: true,
        };

        let mut matching_fresh = response(&[("Songs", vec![10, 11])], Some("fresh-next"), true);
        matching_fresh.playlist_sort = vec![
            sort_choice("Default ordering", false, "default-tok"),
            sort_choice("Title", true, "title-tok"),
        ];
        let mut matched = sorted_loaded.clone();
        let mut matched_cov = coverage;
        merge_page(&mut matched, matching_fresh, &mut matched_cov);
        assert_eq!(ids(&matched), [10, 11, 2, 3].map(|id| format!("{id:011}")));
        assert_eq!(
            matched.continuation.as_ref().unwrap().token(),
            "sorted-tail"
        );
        assert!(matched_cov.continued);

        let mut mismatched_fresh = response(&[("Songs", vec![20, 21])], Some("default-next"), true);
        mismatched_fresh.playlist_sort = vec![
            sort_choice("Default ordering", true, "default-tok"),
            sort_choice("Title", false, "title-tok"),
        ];
        merge_page(&mut sorted_loaded, mismatched_fresh, &mut coverage);
        assert_eq!(ids(&sorted_loaded), [20, 21].map(|id| format!("{id:011}")));
        assert_eq!(
            sorted_loaded.continuation.as_ref().unwrap().token(),
            "default-next"
        );
        assert!(!coverage.continued);

        // Reload-chip filtered pages (e.g. discography Albums vs Singles) keep tails
        // only when the selected `reload_chips` labels match.
        let mut chip_loaded = response(&[("Albums", vec![0])], Some("albums-next"), false);
        chip_loaded.library = Some(LibraryFilters {
            reload_chips: vec![
                sort_choice("Albums", true, "all-tok"),
                sort_choice("Singles & EPs", false, "singles-tok"),
            ],
            ..Default::default()
        });
        chip_loaded
            .shelves
            .extend(response(&[("Albums", vec![1])], Some("albums-tail"), false).shelves);
        chip_loaded.continuation = response(&[], Some("albums-tail"), false).continuation;
        let mut chip_cov = PageCoverage {
            first_page_len: 1,
            continued: true,
        };

        let mut same_chip_fresh = response(&[("Albums", vec![5])], Some("fresh-albums"), false);
        same_chip_fresh.library = Some(LibraryFilters {
            reload_chips: vec![
                sort_choice("Albums", true, "all-tok"),
                sort_choice("Singles & EPs", false, "singles-tok"),
            ],
            ..Default::default()
        });
        let mut kept = chip_loaded.clone();
        let mut kept_cov = chip_cov;
        merge_page(&mut kept, same_chip_fresh, &mut kept_cov);
        assert_eq!(ids(&kept), [5, 1].map(|id| format!("{id:011}")));
        assert_eq!(kept.continuation.as_ref().unwrap().token(), "albums-tail");

        let mut unfiltered_fresh = response(&[("All", vec![9])], Some("all-next"), false);
        unfiltered_fresh.library = Some(LibraryFilters {
            reload_chips: vec![
                sort_choice("Albums", false, "albums-tok"),
                sort_choice("Singles & EPs", false, "singles-tok"),
            ],
            ..Default::default()
        });
        merge_page(&mut chip_loaded, unfiltered_fresh, &mut chip_cov);
        assert_eq!(ids(&chip_loaded), [9].map(|id| format!("{id:011}")));
        assert_eq!(
            chip_loaded.continuation.as_ref().unwrap().token(),
            "all-next"
        );
        assert!(!chip_cov.continued);
    }

    #[test]
    fn mutation_cache_targets_name_the_browse_pages_that_show_the_change() {
        use super::mutation_cache_targets;
        let song = page(1, false).tracks().remove(0);
        let collection = |id: &str| Collection {
            id: id.into(),
            title: "Saved".into(),
            subtitle: String::new(),
            thumbnail: None,
            details: Default::default(),
        };
        let pages = |mutation: Mutation| mutation_cache_targets(&mutation).pages;
        for id in ["PLmine", "VLPLmine"] {
            assert_eq!(
                pages(Mutation::RemoveFromPlaylist {
                    id: id.into(),
                    entries: vec![PlaylistEntry {
                        video_id: song.id.clone(),
                        set_video_id: "occ-1".into()
                    }]
                }),
                ["VLPLmine"]
            );
            assert_eq!(
                pages(Mutation::DeletePlaylist { id: id.into() }),
                ["VLPLmine"]
            );
        }
        assert_eq!(
            pages(Mutation::CollectionLibrary {
                collection: collection("MPREalbum"),
                save: true,
            }),
            ["MPREalbum"]
        );
        assert_eq!(
            pages(Mutation::CollectionLibrary {
                collection: collection("PLpublic"),
                save: true,
            }),
            ["VLPLpublic"]
        );
        // Liked Music has its own Library entry.
        assert!(
            pages(Mutation::AddToPlaylist {
                id: "LM".into(),
                tracks: crate::library::shared_tracks([song.clone()]),
                duplicates: false,
            })
            .is_empty()
        );
        assert!(
            pages(Mutation::SongLibrary {
                track: song,
                save: true
            })
            .is_empty()
        );
    }

    #[test]
    fn mutation_cache_targets_cover_episodes_liked_and_saved_playlists() {
        use super::{SidebarCacheAction, mutation_cache_targets, remove_sidebar_playlist_entry};
        use crate::{account::Section, catalog::EpisodeContext};

        let song = page(1, false).tracks().remove(0);
        let mut episode = song.clone();
        episode.details.episode = Some(Box::new(EpisodeContext::default()));

        let song_targets = mutation_cache_targets(&Mutation::SongLibrary {
            track: song.clone(),
            save: true,
        });
        assert_eq!(song_targets.sections, [Section::Songs, Section::Landing]);
        assert_eq!(song_targets.sidebar, SidebarCacheAction::Keep);

        let ep_targets = mutation_cache_targets(&Mutation::SongLibrary {
            track: episode.clone(),
            save: true,
        });
        assert_eq!(ep_targets.sections, [Section::Episodes, Section::Landing]);
        assert_eq!(ep_targets.sidebar, SidebarCacheAction::Invalidate);

        for id in ["SE", "VLSE"] {
            for mutation in [
                Mutation::RemoveFromPlaylist {
                    id: id.into(),
                    entries: vec![PlaylistEntry {
                        video_id: song.id.clone(),
                        set_video_id: "occ-1".into(),
                    }],
                },
                Mutation::MoveInPlaylist {
                    id: id.into(),
                    set_video_id: "occ-1".into(),
                    before: None,
                },
                Mutation::AddToPlaylist {
                    id: id.into(),
                    tracks: crate::library::shared_tracks([episode.clone()]),
                    duplicates: false,
                },
            ] {
                let targets = mutation_cache_targets(&mutation);
                assert_eq!(
                    targets.sections,
                    [Section::Landing, Section::Playlists, Section::Episodes]
                );
                assert_eq!(targets.sidebar, SidebarCacheAction::Invalidate);
            }
        }

        for id in ["LM", "VLLM"] {
            for mutation in [
                Mutation::RemoveFromPlaylist {
                    id: id.into(),
                    entries: vec![PlaylistEntry {
                        video_id: song.id.clone(),
                        set_video_id: "occ-1".into(),
                    }],
                },
                Mutation::MoveInPlaylist {
                    id: id.into(),
                    set_video_id: "occ-1".into(),
                    before: None,
                },
                Mutation::AddToPlaylist {
                    id: id.into(),
                    tracks: crate::library::shared_tracks([song.clone()]),
                    duplicates: false,
                },
            ] {
                let targets = mutation_cache_targets(&mutation);
                assert_eq!(
                    targets.sections,
                    [Section::Landing, Section::Playlists, Section::Liked]
                );
                assert_eq!(targets.sidebar, SidebarCacheAction::Keep);
            }
        }

        // Unsaving a saved playlist immediately drops it from sidebar_playlists and adjusts
        // first_page_len so stale entries cannot be written back to sidebar.json.
        let mut playlists = vec![
            Collection {
                id: "VLPLsaved".into(),
                title: "Saved".into(),
                subtitle: String::new(),
                thumbnail: None,
                details: Default::default(),
            },
            Collection {
                id: "VLPLkeep".into(),
                title: "Keep".into(),
                subtitle: String::new(),
                thumbnail: None,
                details: Default::default(),
            },
        ];
        let mut first_page_len = 2;
        remove_sidebar_playlist_entry(&mut playlists, &mut first_page_len, "VLPLsaved");
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].id, "VLPLkeep");
        assert_eq!(first_page_len, 1);

        // SongLibrary for an episode patches Section::Episodes in place.
        let mut ep_page = page(0, false);
        let ep_route = Route::Library(Section::Episodes);
        patch_page(
            &mut ep_page,
            &ep_route,
            &Mutation::SongLibrary {
                track: episode.clone(),
                save: true,
            },
        );
        assert_eq!(ep_page.tracks().len(), 1);
        patch_page(
            &mut ep_page,
            &ep_route,
            &Mutation::SongLibrary {
                track: episode,
                save: false,
            },
        );
        assert!(ep_page.tracks().is_empty());
    }

    #[test]
    fn episode_for_later_patches_episode_and_vlse_pages_and_cache_targets() {
        use super::{SidebarCacheAction, mutation_cache_targets};
        use crate::{account::Section, catalog::EpisodeContext};

        let mut episode = page(1, false).tracks().remove(0);
        episode.details.episode = Some(Box::new(EpisodeContext {
            saved_for_later: Some(false),
            ..Default::default()
        }));

        let save = Mutation::EpisodeForLater {
            track: episode.clone(),
            save: true,
        };
        let remove = Mutation::EpisodeForLater {
            track: episode.clone(),
            save: false,
        };

        for mutation in [&save, &remove] {
            let targets = mutation_cache_targets(mutation);
            assert_eq!(targets.sections, [Section::Episodes, Section::Landing]);
            assert_eq!(targets.sidebar, SidebarCacheAction::Invalidate);
        }

        // MPED detail page updates saved_for_later in place.
        let mped_route = Route::Browse(BrowseLink::new(format!("MPED{}", episode.id), "Episode"));
        let mut mped_page = Page {
            shelves: vec![Shelf {
                layout: ShelfLayout::Songs,
                items: vec![Item::from(episode.clone())],
                ..Default::default()
            }],
            ..Default::default()
        };
        patch_page(&mut mped_page, &mped_route, &save);
        assert_eq!(
            mped_page.tracks()[0]
                .details
                .episode
                .as_ref()
                .unwrap()
                .saved_for_later,
            Some(true)
        );
        patch_page(&mut mped_page, &mped_route, &remove);
        assert_eq!(
            mped_page.tracks()[0]
                .details
                .episode
                .as_ref()
                .unwrap()
                .saved_for_later,
            Some(false)
        );

        // SongLibrary (episode) and RemoveFromPlaylist on SE/VLSE also keep MPED pages in sync.
        patch_page(
            &mut mped_page,
            &mped_route,
            &Mutation::SongLibrary {
                track: episode.clone(),
                save: true,
            },
        );
        assert_eq!(
            mped_page.tracks()[0]
                .details
                .episode
                .as_ref()
                .unwrap()
                .saved_for_later,
            Some(true)
        );
        for se_id in ["SE", "VLSE"] {
            patch_page(
                &mut mped_page,
                &mped_route,
                &Mutation::RemoveFromPlaylist {
                    id: se_id.into(),
                    entries: vec![PlaylistEntry {
                        video_id: episode.id.clone(),
                        set_video_id: "occ-1".into(),
                    }],
                },
            );
            assert_eq!(
                mped_page.tracks()[0]
                    .details
                    .episode
                    .as_ref()
                    .unwrap()
                    .saved_for_later,
                Some(false)
            );
            patch_page(&mut mped_page, &mped_route, &save);
        }

        // Both VLSE browse route and Library(Section::Episodes) prepend on save and remove on unsave.
        for route in [
            Route::Library(Section::Episodes),
            Route::Browse(BrowseLink::new("VLSE", "Episodes for Later")),
        ] {
            let mut vlse_page = page(0, false);
            patch_page(&mut vlse_page, &route, &save);
            assert_eq!(vlse_page.tracks().len(), 1);
            assert_eq!(vlse_page.tracks()[0].id, episode.id);
            assert_eq!(
                vlse_page.tracks()[0]
                    .details
                    .episode
                    .as_ref()
                    .unwrap()
                    .saved_for_later,
                Some(true)
            );
            // Saving again does not duplicate the episode.
            patch_page(&mut vlse_page, &route, &save);
            assert_eq!(vlse_page.tracks().len(), 1);

            patch_page(&mut vlse_page, &route, &remove);
            assert!(vlse_page.tracks().is_empty());
        }
    }
}
