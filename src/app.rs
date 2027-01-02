//! Shared Music state and module wiring.

use crate::{
    account::{self, Connection, Effect, Mutation, PlaylistEntry, Privacy, Section},
    artwork::Artwork,
    assets::roboto,
    auth::{self, Operation, Session, SharedSession},
    catalog::{
        BrowseLink, Catalog, Collection, Continuation, Item, LOCATIONS, Location, Page, PastedLink,
        PlaylistTarget, Rating, Row, Shelf, ShelfLayout, ShelfMore, Track, WatchTarget,
    },
    country_picker::{CountryPicker, CountryPickerEvent, PICKER_WIDTH},
    library::{LastPosition, Library, LibraryWriter, Queue, QueuePlace, Repeat, Store},
    media_controls,
    page_cache::{self, CacheKey, CacheScope, CachedSidebar, PageCache},
    player::{
        AudioDevice, AudioQuality, Equalizer, PlayOptions, PlaybackSpeed, Player, PlayerEvent,
        PlayerOptions, VideoAttachment, VideoQuality, VideoStatus,
    },
    playlist_form::{PlaylistForm, PlaylistFormEvent},
    queue_source::{self, PageRequest, PlaybackOrder},
    screen_awake::ScreenAwake,
    search::{Search, SearchFilter, SearchScope},
    search_box::{SearchBox, SearchBoxEvent},
    song_text::{self, Content as SongText, Query as TextQuery},
    theme::Theme,
    track_state,
    updates::{self, InstallKind, UpdateStatus},
    watch::{MediaPair, QueueChip, Watch, WatchContinuation, WatchMode, WatchPage},
};
use gpui::{prelude::*, *};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

mod account_state;
mod bootstrap;
mod components;
mod dialogs;
mod header;
mod interaction;
mod library_actions;
mod lifecycle;
#[cfg(target_os = "macos")]
mod menu_bar;
mod mini_player;
mod motion;
mod navigation;
mod pages;
mod play_count;
mod playback;
mod player_bar;
mod player_page;
mod queue_panel;
mod read_ahead;
mod right_to_left;
mod scrolling;
mod selection;
mod sidebar;
mod stats;
mod suggestions;
mod sync;
mod touch;
mod video;
mod window;
#[cfg(target_os = "linux")]
mod zoom;

use account_state::*;
pub use bootstrap::StartupData;
use components::*;
pub(crate) use components::{Hinted, KeyboardControl, OneLine, icon, left_to_right};
use dialogs::settings::{SettingMenu, SettingsSection};
use dialogs::*;
use interaction::Drag;
use library_actions::is_disliked;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub(crate) use lifecycle::close_window;
pub use lifecycle::launch;
#[cfg(target_os = "macos")]
pub use lifecycle::{MenuCommand, menu_command, reopen};
use lifecycle::{show_window, window_should_close};
use navigation::*;
pub(crate) use pages::is_offline;
#[cfg(test)]
use pages::shelves::{carousel_page, visible_cards};
use pages::{DetailList, ListRow};
pub(crate) use play_count::{ColumnWidths, whole_play_count, without_play_count};
#[cfg(test)]
use playback::queue::adopt_watch_queue;
use playback::*;
use player_bar::PlayerBar;
use player_page::{PlayerPage, VideoCoverSlot};
use read_ahead::{Destination, ReadAhead};
use right_to_left::*;
pub(crate) use right_to_left::{direction_mark, editor_rows};
pub(crate) use scrolling::keep_menu_focus;
use scrolling::{RowEstimate, ScrollAreas, Scrollbars, Scroller};
use touch::TouchDrag;
use window::{MusicContent, Network, NetworkBanner, PageProgress, PlayerSlide, Slide, ToastView};

pub(crate) const HEADER_HEIGHT: f32 = 64.;
/// The web's breakpoint below which the guide shrinks to its mini form and
/// opens in full only as a drawer.
const GUIDE_DRAWER_BELOW: f32 = 936.;
/// Below this width the web hides even the mini guide, and pages span the window.
const MINI_GUIDE_FROM: f32 = 616.;
/// Below this width the web swaps in its mobile player bar and full-window player page.
const MOBILE_BELOW: f32 = 616.;
#[cfg(target_os = "macos")]
const WINDOW_BUTTONS_WIDTH: f32 = 72.;
#[cfg(target_os = "macos")]
const WINDOW_BUTTONS_ORIGIN: Point<Pixels> = point(px(20.), px((HEADER_HEIGHT - 14.) / 2.));
const CARD_GAP: f32 = 24.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    Restore,
    Connect,
    Guest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateCheckMode {
    Automatic,
    Manual,
}

pub struct Music {
    #[cfg(test)]
    renders: usize,
    #[cfg(test)]
    row_rebuilds: usize,
    #[cfg(test)]
    focus_restores: usize,
    #[cfg(test)]
    shelf_render_times: Vec<std::time::Duration>,
    #[cfg(test)]
    transport_calls: Cell<usize>,
    content_view: Entity<MusicContent>,
    player_bar: Entity<PlayerBar>,
    player_slide_view: Entity<PlayerSlide>,
    dragged_row: Entity<queue_panel::DraggedRow>,
    network_banner: Entity<NetworkBanner>,
    page_progress: Entity<PageProgress>,
    toast_view: Entity<ToastView>,
    stats_view: Entity<stats::StatsView>,
    scrollbars: Entity<Scrollbars>,
    theme: Theme,
    session: SharedSession,
    account: Option<Connection>,
    account_commands: async_channel::Sender<account::Command>,
    account_worker: Option<account::Worker>,
    account_operation: Option<AccountOperation>,
    next_session_refresh: Option<Instant>,
    restore_retries: u32,
    /// Each key with an in-flight edit owns the edits waiting to be sent.
    pending_mutations: HashMap<String, VecDeque<Mutation>>,
    ratings: HashMap<String, Rating>,
    account_revision: u64,
    account_generation: u64,
    history_generation: u64,
    sync: sync::SyncState,
    track_state: track_state::Worker,
    track_state_pending: Option<PendingSongRead<u64>>,
    focus: FocusHandle,
    /// Marks the top of the page's content in the Tab order.
    page_start: FocusHandle,
    /// A key went down since the last mouse press, the web's "keyboard in use".
    keyboard_in_use: bool,
    /// Like the web, a page reached while the keyboard is in use takes focus to its
    /// first control, or search results to the start of their first result, once it
    /// has drawn.
    focus_page: bool,
    /// The card a shelf arrow pressed from the keyboard brought in, to focus once drawn.
    card_focus: Option<usize>,
    sidebar_focus: VirtualListFocus,
    queue_focus: VirtualListFocus,
    search: Entity<SearchBox>,
    /// Below 936px, whether the search button has opened its field.
    search_open: bool,
    route: Route,
    page: Page,
    rows: pages::Rows,
    list_rows: Vec<ListRow>,
    suggestions: Option<suggestions::Suggestions>,
    shelf_scroll: HashMap<usize, ScrollHandle>,
    shelf_heights: Vec<Option<pages::shelves::ShelfHeight>>,
    /// The artist heading height the hero photo was last sized from.
    hero_heading: Option<Pixels>,
    detail_list: DetailList,
    pending_detail_tabs: Option<PendingDetailTabs>,
    scroll_areas: ScrollAreas,
    /// The wide guide's mini state. Below 936px the guide is always mini.
    sidebar_collapsed: bool,
    /// Below 936px, the full guide opens as a drawer over the dimmed window.
    guide_drawer: bool,
    guide_focus: FocusHandle,
    guide_toggle: FocusHandle,
    header_logo_focus: FocusHandle,
    header_account_focus: FocusHandle,
    sidebar_playlists: Vec<Collection>,
    /// Normalized playlist IDs shown under "Recent" before the picker's service reply arrives.
    recent_playlists: Vec<String>,
    /// Playlists saved to locally in this session that have not yet led a server Recent shelf.
    recent_save_ids: Vec<String>,
    sidebar_error: Option<String>,
    sidebar_scroll: UniformListScrollHandle,
    /// Keep scrolling the guide after the focused playlist leaves the viewport.
    /// Wayland can send mouse motion at the same position between keystrokes.
    guide_scroll_origin: Option<Point<Pixels>>,
    back: Vec<NavigationState>,
    forward: Vec<NavigationState>,
    page_cache: VecDeque<CachedPage>,
    read_ahead: ReadAhead,
    disk_page_cache: PageCache,
    pressed_playlist: Option<page_cache::PlaylistPress>,
    startup_cache: Option<StartupPageCache>,
    forward_page: Option<ForwardPage>,
    /// A route waiting for its first read while the previous page stays on screen.
    pending_navigation: Option<PendingNavigation>,
    /// Finds the page or song behind a pasted link; going anywhere else drops it.
    opening_link: Option<LinkLookup>,
    /// A link to follow once the account at startup has settled.
    held_link: Option<String>,
    list_id: usize,
    error: Option<String>,
    notice: Option<String>,
    toast: Option<Toast>,
    autoplay_notice_open: bool,
    stats_open: bool,
    network: Network,
    /// While offline, the check that clears the banner once YouTube Music answers again.
    network_recheck: Option<Task<()>>,
    catalog_requests: CatalogRequests,
    playback_jobs: PlaybackJobs,
    playback_generation: Arc<AtomicU64>,
    now_playing: Option<Watch>,
    media_pair: Option<Box<MediaPair>>,
    radio: Option<WatchContinuation>,
    radio_generation: Arc<AtomicU64>,
    radio_request: Option<RadioRequest>,
    autoplay_seeded: bool,
    /// Whether autoplay already asked for the songs that follow the queue's album or playlist.
    autoplay_playlist_asked: bool,
    pending_advance: Option<PendingAdvance>,
    queue_source: queue_source::Worker,
    shuffle_checkpoint: Option<Task<()>>,
    autoplay_tracks: VecDeque<Track>,
    /// Filters for the autoplay songs of a song played on its own.
    autoplay_chips: Vec<QueueChip>,
    go_chord: interaction::GoChord,
    watch_pending: Option<PendingSongRead<PlaybackQuery>>,
    song_text: song_text::Worker,
    artwork: Artwork,
    library: Library,
    store: Option<LibraryWriter>,
    library_error: Option<String>,
    player: Option<Player>,
    player_startup_error: Option<String>,
    media_controls: Option<media_controls::MediaControls>,
    discord: Option<crate::discord::Presence>,
    seekable: bool,
    /// The playing track, when its video has captions.
    captions_track: Option<u64>,
    caption_tracks: Vec<crate::player::CaptionTrack>,
    active_caption: Option<usize>,
    live_track: Option<u64>,
    applied_speed: PlaybackSpeed,
    video: Option<VideoAttachment>,
    video_release: Option<Task<()>>,
    screen_awake: Option<ScreenAwake>,
    /// The full-window player page, showing artwork or video beside its tabs.
    player_open: bool,
    /// Open the player page once a queue replacement requested on an empty queue succeeds.
    open_player_on_queue: bool,
    /// Whether the player page was open at the last frame, to see when it opens or closes.
    player_page_shown: bool,
    player_slide: Option<Slide>,
    /// Whether the last frame mounted the player bar, so volume changes can redraw only it.
    player_bar_shown: bool,
    /// Whether the last frame was narrower than [`MOBILE_BELOW`], where the player page
    /// covers the window and shows the song's progress itself.
    mobile_layout: bool,
    sort_focus: FocusHandle,
    /// A playlist's Find in playlist bar, which filters its loaded rows.
    playlist_find: Option<pages::PlaylistFind>,
    /// Album and playlist songs ticked for the selection toolbar, in the order chosen.
    selected_songs: Vec<Track>,
    video_fullscreen: VideoFullscreen,
    fullscreen_controls: Option<video::FullscreenControls>,
    video_transparent: bool,
    /// What the window is titled, "Song | YouTube Music" while a song plays, as the web's tab.
    window_title: String,
    window_buttons: f32,
    #[cfg(target_os = "macos")]
    window_drag: bool,
    video_error: Option<video::VideoError>,
    /// Whether the last click was on the player's video or cover, so a second one is a
    /// double click on it.
    media_clicked: Option<Instant>,
    active_id: Option<u64>,
    interruption_retry: Option<(u64, f64)>,
    outage: Option<Outage>,
    stall_check: Option<(u64, Task<()>)>,
    /// The stream reopened because mpv lost the audio output.
    audio_output_reopen: Option<u64>,
    /// The sound outputs connected now, once mpv has listed them.
    audio_devices: Vec<AudioDevice>,
    /// The output mpv was last told to use, or its default.
    active_audio_device: Option<String>,
    sleep_timer: Option<playback::sleep::SleepTimer>,
    /// The first page has loaded, so playback lookups no longer compete with startup.
    startup_settled: bool,
    /// When a moving pointer last had the connections a click uses reopened.
    reconnected: Option<Instant>,
    history_track: Option<u64>,
    listening: playback::listening::ListeningState,
    playback: Playback,
    position: f64,
    pending_seek: Option<SeekIntent>,
    /// The player's length for the video it measured last, by video ID.
    measured_duration: Option<(String, f64)>,
    /// The video YouTube asked this guest to sign in for, to confirm their age.
    age_restricted: Option<String>,
    /// How far mpv has downloaded the playback it names, for the seek bar.
    buffered: Option<(u64, f64)>,
    /// A pending redraw of the seek bar for a buffering change, at most one a second.
    buffered_redraw: Option<Task<()>>,
    player_page: PlayerPage,
    overlay: Option<OpenOverlay>,
    settings_section: SettingsSection,
    /// Below 616px Settings opens on its list of sections, as on the web, until one is picked.
    settings_listed: bool,
    /// One handle per section in the category list, which is a single Tab stop.
    settings_categories: [FocusHandle; dialogs::settings::SECTIONS.len()],
    /// The category Up or Down last moved focus to. Shift+Tab from the section returns
    /// there, as on the web; Tab into the list lands on the selected section.
    settings_category_stop: Option<SettingsSection>,
    /// About's update action, its two toggles and Project website, so Tab can bring the
    /// focused one into view.
    about_controls: [FocusHandle; 6],
    overlay_focus: FocusHandle,
    menu_scroll: ScrollHandle,
    /// The open dialog's scrolling body.
    overlay_scroll: ScrollHandle,
    collection_header_scroll: ScrollHandle,
    picker_focus: VirtualListFocus<crate::playlist_choices::Destination>,
    picker_scroll: UniformListScrollHandle,
    settings_focus: FocusHandle,
    settings_selection_focus: FocusHandle,
    /// A click opened the menu that just closed and handed focus back to its More button.
    /// The web shows no focus ring there, so More buttons hide theirs until Tab moves on.
    quiet_menu_button: bool,
    drag: Option<Drag>,
    seek_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The player bar's Like and Dislike pair, empty while it is hidden.
    rating_bounds: Rc<Cell<Bounds<Pixels>>>,
    volume_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The window showing Music. Music outlives it: closing the window can keep
    /// playing, and the next window shows the same state.
    window_handle: Option<AnyWindowHandle>,
    window_visible: bool,
    /// Reopen the main window as soon as the closing window finishes detaching video.
    reopen_after_close: bool,
    /// Where the last window was, for the next one.
    window_bounds: Option<WindowBounds>,
    /// The window shown in place of the main one while it is shrunk to the mini player.
    mini_player: Option<mini_player::OpenMiniPlayer>,
    opening_mini: Option<Task<()>>,
    /// Quits a windowless app that has stopped playing; see `lifecycle`.
    idle_quit: Option<Task<()>>,
    /// Keeps a windowless player reachable on Windows; see `lifecycle`.
    #[cfg(windows)]
    notification_icon: Option<crate::notification_area::NotificationIcon>,
    /// Keeps the macOS menu bar icon's playback items current.
    #[cfg(target_os = "macos")]
    menu_bar: Option<menu_bar::MenuBarControls>,
    update_install_kind: InstallKind,
    update_status: UpdateStatus,
    update_dismissed: Option<updates::Version>,
    update_failures: u32,
    update_check_in_flight: Option<UpdateCheckMode>,
    update_timer: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

#[cfg(test)]
mod tests;

// These need an isolated Linux desktop session; see CONTRIBUTING.md.
#[cfg(test)]
#[cfg(unix)]
mod native_tests;
