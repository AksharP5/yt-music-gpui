use crate::{
    auth::{self, Operation, Session, SharedSession},
    catalog::{
        Account, ArtistSubscription, Catalog, Collection, Continuation, Dismissal, DismissalUndo,
        Item, Page, Rating, Track, find, parse_page, valid_video_id,
    },
    comments::{MaybePosted, Thread, Vote, posted_comment},
    library::SharedTracks,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Condvar, Mutex, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// The library's landing grid of saved collections.
    Landing,
    Songs,
    Albums,
    Artists,
    Subscriptions,
    Profiles,
    Playlists,
    Liked,
    History,
    Podcasts,
    Channels,
    Episodes,
    Uploads,
    UploadAlbums,
    UploadArtists,
}
impl Section {
    const ALL: [Self; 15] = [
        Self::Landing,
        Self::Songs,
        Self::Albums,
        Self::Artists,
        Self::Subscriptions,
        Self::Profiles,
        Self::Playlists,
        Self::Liked,
        Self::History,
        Self::Podcasts,
        Self::Channels,
        Self::Episodes,
        Self::Uploads,
        Self::UploadAlbums,
        Self::UploadArtists,
    ];
    pub fn title(self) -> &'static str {
        match self {
            Self::Landing => "Library",
            Self::Songs => "Songs",
            Self::Albums => "Albums",
            Self::Artists => "Artists",
            Self::Subscriptions => "Subscriptions",
            Self::Profiles => "Profiles",
            Self::Playlists => "Playlists",
            Self::Liked => "Liked songs",
            Self::History => "History",
            Self::Podcasts => "Podcasts",
            Self::Channels => "Channels",
            Self::Episodes => "Episodes",
            Self::Uploads => "Uploaded songs",
            Self::UploadAlbums => "Uploaded albums",
            Self::UploadArtists => "Uploaded artists",
        }
    }
    fn browse_id(self) -> &'static str {
        match self {
            Self::Landing => "FEmusic_library_landing",
            Self::Songs => "FEmusic_liked_videos",
            Self::Albums => "FEmusic_liked_albums",
            Self::Artists => "FEmusic_library_corpus_track_artists",
            Self::Subscriptions => "FEmusic_library_corpus_artists",
            Self::Profiles => "FEmusic_library_user_profile_channels_list",
            Self::Playlists => "FEmusic_liked_playlists",
            Self::Liked => "VLLM",
            Self::History => "FEmusic_history",
            Self::Podcasts => "FEmusic_library_non_music_audio_list",
            Self::Channels => "FEmusic_library_non_music_audio_channels_list",
            Self::Episodes => "VLSE",
            Self::Uploads => "FEmusic_library_privately_owned_tracks",
            Self::UploadAlbums => "FEmusic_library_privately_owned_releases",
            Self::UploadArtists => "FEmusic_library_privately_owned_artists",
        }
    }
    /// The parameters the web's library chips send with these pages.
    fn params(self) -> Option<&'static str> {
        match self {
            Self::Subscriptions => Some("ggMCCAU%3D"),
            Self::Profiles => Some("ggMCCAc%3D"),
            Self::Channels => Some("ggMCCAQ%3D"),
            _ => None,
        }
    }
    pub fn link(self) -> crate::catalog::BrowseLink {
        let mut link = crate::catalog::BrowseLink::new(self.browse_id(), self.title());
        link.params = self.params().map(str::to_owned);
        link
    }
    /// The library section a library chip opens, if this app knows it.
    pub fn from_browse_id(id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|section| section.browse_id() == id)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Privacy {
    Private,
    Unlisted,
    Public,
}
impl Privacy {
    pub fn value(self) -> &'static str {
        match self {
            Self::Private => "PRIVATE",
            Self::Unlisted => "UNLISTED",
            Self::Public => "PUBLIC",
        }
    }
}

#[derive(Clone)]
pub enum Mutation {
    RateSong {
        track: Track,
        rating: Rating,
    },
    SongLibrary {
        track: Track,
        save: bool,
    },
    EpisodeForLater {
        track: Track,
        save: bool,
    },
    CollectionLibrary {
        collection: Collection,
        save: bool,
    },
    CreatePlaylist {
        title: String,
        description: String,
        privacy: Privacy,
        initial_video_ids: Vec<String>,
    },
    EditPlaylist {
        id: String,
        title: String,
        description: String,
        privacy: Privacy,
    },
    DeletePlaylist {
        id: String,
    },
    AddToPlaylist {
        id: String,
        tracks: SharedTracks,
        duplicates: bool,
    },
    RemoveFromPlaylist {
        id: String,
        entries: Vec<PlaylistEntry>,
    },
    MoveInPlaylist {
        id: String,
        set_video_id: String,
        before: Option<String>,
    },
    RemoveHistory {
        token: String,
    },
    /// Takes a card off Home.
    DismissCard {
        dismissal: Dismissal,
    },
    /// Undoes a dismissal, putting the card back where it was.
    RestoreCard {
        undo: DismissalUndo,
        card: Box<HomeCard>,
    },
    /// One recent search, removed from the account's search history.
    RemoveSearchHistory {
        token: String,
    },
    /// A like or dislike on a comment, or taking one back.
    VoteComment {
        video_id: String,
        comment_id: String,
        action: String,
        /// The vote the comment showed before, for when YouTube refuses this one.
        previous: Vote,
    },
    /// A new comment on the video, or with `parent` a reply to that comment.
    PostComment {
        video_id: String,
        params: String,
        text: String,
        parent: Option<String>,
    },
}

/// A card and its place on Home.
#[derive(Clone)]
pub struct HomeCard {
    pub item: Item,
    pub shelf: String,
    pub index: usize,
}

/// One copy of a song in a playlist, which can hold the same song more than once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistEntry {
    pub video_id: String,
    pub set_video_id: String,
}

impl PlaylistEntry {
    pub fn of(track: &Track) -> Option<Self> {
        Some(Self {
            video_id: track.id.clone(),
            set_video_id: track.details.set_video_id.clone()?,
        })
    }
}

impl Mutation {
    pub fn key(&self) -> String {
        match self {
            Self::RateSong { track, .. }
            | Self::SongLibrary { track, .. }
            | Self::EpisodeForLater { track, .. } => track.id.clone(),
            Self::CollectionLibrary { collection, .. } => playlist_id(&collection.id).to_owned(),
            Self::CreatePlaylist { .. } => "create-playlist".into(),
            Self::EditPlaylist { id, .. }
            | Self::DeletePlaylist { id }
            | Self::AddToPlaylist { id, .. }
            | Self::RemoveFromPlaylist { id, .. }
            | Self::MoveInPlaylist { id, .. } => playlist_id(id).to_owned(),
            Self::RemoveHistory { token } | Self::RemoveSearchHistory { token } => token.clone(),
            Self::DismissCard { dismissal } => dismissal.token.clone(),
            Self::RestoreCard { undo, .. } => undo.token.clone(),
            Self::VoteComment { comment_id, .. } => format!("comment:{comment_id}"),
            Self::PostComment {
                video_id, parent, ..
            } => format!("post:{video_id}:{}", parent.as_deref().unwrap_or_default()),
        }
    }
}

pub enum Effect {
    Changed,
    CreatedPlaylist {
        id: String,
        /// Missing when YouTube made the playlist but does not show it yet.
        page: Option<Box<Page>>,
    },
    /// The playlist as YouTube shows it after the edit.
    EditedPlaylist(Box<Page>),
    PlaylistAdded {
        additions: Vec<Track>,
        /// The confirmation YouTube Music shows for this save, such as "Saved to Road trip".
        toast: Option<String>,
    },
    EpisodeForLater {
        toast: Option<String>,
    },
    AlreadyAdded,
    /// The comment as YouTube shows it back.
    CommentPosted(Box<Thread>),
}
#[derive(Clone)]
pub struct Connection {
    pub account: Account,
    pub session: Arc<Session>,
}

impl Connection {
    fn verify(session: impl Into<Arc<Session>>, catalog: &Catalog) -> Result<Self> {
        let session = session.into();
        session.validate_playback_identity()?;
        let account = catalog.for_session(Some(session.clone())).account()?;
        Ok(Self { account, session })
    }

    pub fn activate(
        self,
        shared: &SharedSession,
        operation: &Operation,
        playback: Result<(), String>,
    ) -> Result<Self> {
        playback.map_err(anyhow::Error::msg)?;
        let mut current = shared
            .write()
            .map_err(|_| anyhow::anyhow!("Account connection is unavailable"))?;
        ensure!(!operation.is_cancelled(), "Account connection cancelled");
        *current = Some(self.session.clone());
        Ok(self)
    }
}

fn restore_connection(
    candidate: impl Into<Arc<Session>>,
    operation: &Operation,
    verify: impl Fn(Arc<Session>) -> Result<Connection>,
    read_profile: impl FnOnce(&auth::BrowserProfile) -> Result<Session>,
) -> Result<(Connection, bool)> {
    ensure!(!operation.is_cancelled(), "Account connection cancelled");
    let candidate = candidate.into();
    let rejected = match verify(candidate.clone()) {
        Ok(connection) => {
            ensure!(!operation.is_cancelled(), "Account connection cancelled");
            return Ok((connection, false));
        }
        Err(error) if auth::session_was_rejected(&error) => error,
        Err(error) => return Err(error),
    };
    ensure!(!operation.is_cancelled(), "Account connection cancelled");
    let source = candidate.source_profile.as_ref().ok_or_else(|| {
        rejected.context(
            "The saved session expired. Reconnect once to enable automatic refresh from your browser profile.",
        )
    })?;
    let refreshed = read_profile(source)
        .context("Could not refresh the saved account. Your saved connection has been kept.")?;
    ensure!(!operation.is_cancelled(), "Account connection cancelled");
    candidate.require_same_account(&refreshed)?;
    let connection = verify(refreshed.into())?;
    ensure!(!operation.is_cancelled(), "Account connection cancelled");
    Ok((connection, true))
}

fn refresh_connection(
    shared: &SharedSession,
    expected: &Arc<Session>,
    operation: &Operation,
    verify: impl Fn(Arc<Session>) -> Result<Connection>,
    read_profile: impl FnOnce(&auth::BrowserProfile) -> Result<Session>,
) -> Result<(Connection, bool)> {
    require_current_session(shared, expected)?;
    let (mut connection, renewed) = restore_connection(
        expected.clone(),
        operation,
        |candidate| {
            require_current_session(shared, expected)?;
            let result = verify(candidate);
            require_current_session(shared, expected)?;
            result
        },
        |profile| {
            require_current_session(shared, expected)?;
            let result = read_profile(profile);
            require_current_session(shared, expected)?;
            result
        },
    )?;
    require_current_session(shared, expected)?;
    let renewed = renewed && !connection.session.same_credentials(expected);
    if !renewed {
        connection.session = expected.clone();
    }
    Ok((connection, renewed))
}

fn browser_event(operation: Operation, opened: Result<auth::BrowserHandoff>) -> Event {
    let result = match opened {
        Ok(auth::BrowserHandoff::Offer(offer)) => {
            return Event::BrowserOffered { operation, offer };
        }
        Ok(auth::BrowserHandoff::Opened(profile)) => Ok(profile),
        Err(error) => Err(format!("{error:#}")),
    };
    Event::BrowserReady { operation, result }
}

pub enum Command {
    Connect(Operation),
    /// Connect with the browser the user accepted instead of the default.
    ConnectOffered {
        operation: Operation,
        offer: auth::BrowserOffer,
    },
    ReadBrowser {
        operation: Operation,
        profile: auth::BrowserProfile,
    },
    Apply {
        session: Arc<Session>,
        mutation: Box<Mutation>,
    },
    Restore(Operation),
    Refresh {
        operation: Operation,
        expected: Arc<Session>,
    },
    Disconnect {
        operation: Operation,
        playback: Result<Option<async_channel::Receiver<Result<(), String>>>, String>,
    },
    Persist(Arc<Session>),
    /// The user chose an owner-only session file because no keyring is running.
    SaveWithoutKeyring(Arc<Session>),
    ReportPlayback {
        session: Arc<Session>,
        video_id: String,
        playback_id: u64,
    },
    ReportWatchtime {
        session: Arc<Session>,
        report: crate::history::Watchtime,
    },
}
pub enum Event {
    RestoreLoaded {
        operation: Operation,
        session: Arc<Session>,
    },
    /// YouTube could not be reached, or could not answer, while restoring the saved account.
    RestoreUnreachable { operation: Operation, error: String },
    BrowserReady {
        operation: Operation,
        result: Result<auth::BrowserProfile, String>,
    },
    /// The default browser can't be read, but this one can.
    BrowserOffered {
        operation: Operation,
        offer: auth::BrowserOffer,
    },
    AccountPreview {
        operation: Operation,
        result: Result<Connection, String>,
    },
    Connected {
        operation: Operation,
        result: Result<Option<Connection>, String>,
        save_session: bool,
    },
    Disconnected {
        operation: Operation,
        result: Result<(), String>,
    },
    Applied {
        session: Arc<Session>,
        mutation: Box<Mutation>,
        result: Result<Effect, String>,
        session_rejected: bool,
    },
    Persisted {
        session: Arc<Session>,
        result: Result<(), String>,
        keyring_unavailable: bool,
    },
    PlaybackReported {
        session: Arc<Session>,
        video_id: String,
        result: Result<(), String>,
        session_rejected: bool,
        watchtime: bool,
        resume_seconds: Option<f64>,
    },
}

/// A saved keyring session whose load started before GPUI opened the window.
pub struct SessionPrefetch {
    operation: Operation,
    session: mpsc::Receiver<Result<Option<Arc<Session>>>>,
    consumed: bool,
}

impl SessionPrefetch {
    pub(crate) fn start(
        on_session: impl FnOnce(Arc<Session>, Operation) + Send + 'static,
    ) -> Option<Self> {
        let operation = Operation::default();
        let load_op = operation.clone();
        let (sender, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("session-prefetch".into())
            .spawn(move || {
                let loaded = Session::load(&load_op).map(|session| session.map(Arc::new));
                let candidate = loaded.as_ref().ok().and_then(Option::clone);
                if sender.send(loaded).is_ok()
                    && let Some(session) = candidate
                    && !load_op.is_cancelled()
                {
                    on_session(session, load_op);
                }
            })
            .ok()?;
        Some(Self::new(operation, receiver))
    }

    fn new(operation: Operation, session: mpsc::Receiver<Result<Option<Arc<Session>>>>) -> Self {
        Self {
            operation,
            session,
            consumed: false,
        }
    }

    pub(crate) fn operation(&self) -> Operation {
        self.operation.clone()
    }

    fn take(mut self) -> Result<Option<Arc<Session>>> {
        self.consumed = true;
        self.session
            .recv()
            .map_err(|_| anyhow::anyhow!("Could not read the saved account"))?
    }
}

impl Drop for SessionPrefetch {
    fn drop(&mut self) {
        if !self.consumed {
            self.operation.cancel();
        }
    }
}

pub struct Worker {
    commands: async_channel::Sender<Command>,
    thread: thread::JoinHandle<Result<()>>,
}

impl Worker {
    /// Finish accepted account changes and cleanup before the process can exit.
    pub fn finish(self) -> Result<()> {
        self.commands.close();
        self.thread
            .join()
            .map_err(|_| anyhow::anyhow!("The account worker stopped unexpectedly"))?
    }
}

enum MutationOutcome {
    Ready(Effect),
    WaitForPlaylist { id: String },
}

enum TelemetryCommand {
    ReportPlayback {
        session: Arc<Session>,
        video_id: String,
        playback_id: u64,
    },
    ReportWatchtime {
        session: Arc<Session>,
        report: crate::history::Watchtime,
    },
    Reset,
}

struct PlaylistReadbackJob {
    session: Arc<Session>,
    id: String,
    mutation: Box<Mutation>,
}

#[derive(Default)]
struct ReadbackWakeState {
    generation: u64,
    closed: bool,
}

#[derive(Default)]
struct ReadbackWake {
    state: Mutex<ReadbackWakeState>,
    changed: Condvar,
}

impl ReadbackWake {
    fn notify(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.generation = state.generation.wrapping_add(1);
        self.changed.notify_all();
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        self.changed.notify_all();
    }

    fn snapshot(&self) -> (u64, bool) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        (state.generation, state.closed)
    }

    fn sleep(&self, duration: Duration, generation: u64) -> bool {
        let deadline = Instant::now() + duration;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while !state.closed && state.generation == generation {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return true;
            };
            let (guard, timeout) = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
            if timeout.timed_out() {
                break;
            }
        }
        !state.closed && state.generation == generation
    }
}

trait AccountBackend: Clone + Send + 'static {
    fn catalog(&self) -> Result<Catalog>;

    fn submit_mutation(
        &self,
        expected: &Arc<Session>,
        mutation: &Mutation,
        shared: &SharedSession,
    ) -> Result<MutationOutcome> {
        self.catalog()?
            .for_session(Some(expected.clone()))
            .submit_mutation(mutation, shared)
    }

    fn finish_playlist_readback(
        &self,
        expected: &Arc<Session>,
        id: &str,
        mutation: &Mutation,
        shared: &SharedSession,
        wake: &ReadbackWake,
    ) -> Result<Effect> {
        self.catalog()?
            .for_session(Some(expected.clone()))
            .finish_playlist_readback(id, shared, mutation, wake)
    }

    fn report_playback(
        &self,
        expected: &Arc<Session>,
        video_id: &str,
        shared: &SharedSession,
    ) -> Result<crate::history::PlaybackTracking> {
        self.catalog()?
            .for_session(Some(expected.clone()))
            .report_playback(video_id, shared)
    }

    fn report_watchtime(
        &self,
        expected: &Arc<Session>,
        tracking: &crate::history::PlaybackTracking,
        report: &crate::history::Watchtime,
        shared: &SharedSession,
    ) -> Result<()> {
        self.catalog()?
            .for_session(Some(expected.clone()))
            .report_watchtime(tracking, report, shared)
    }

    fn disconnect(
        &self,
        playback: Result<Option<async_channel::Receiver<Result<(), String>>>, String>,
    ) -> Result<(), String> {
        finish_disconnect(playback, auth::Session::disconnect)
    }
}

#[derive(Clone)]
struct LiveBackend;

impl AccountBackend for LiveBackend {
    fn catalog(&self) -> Result<Catalog> {
        Catalog::new()
    }
}

/// How long quitting waits for the last history reports, short enough that a slow connection
/// never holds up a restart into an update.
const HISTORY_LIMIT: Duration = Duration::from_secs(2);

struct TelemetryWorker {
    sender: async_channel::Sender<TelemetryCommand>,
    /// Disconnects once the worker has stopped.
    running: mpsc::Receiver<()>,
}

impl TelemetryWorker {
    #[expect(
        clippy::expect_used,
        reason = "the app cannot run without this worker, and spawning one fails only when the OS is out of threads"
    )]
    fn start(
        backend: impl AccountBackend,
        session: SharedSession,
        events: async_channel::Sender<Event>,
    ) -> Self {
        let (sender, commands) = async_channel::bounded::<TelemetryCommand>(64);
        let (stopped, running) = mpsc::channel();
        thread::Builder::new()
            .name("account-telemetry".into())
            .spawn(move || {
                let _stopped = stopped;
                let mut playback_tracking: Option<(
                    std::sync::Weak<Session>,
                    u64,
                    crate::history::PlaybackTracking,
                )> = None;
                while let Ok(command) = commands.recv_blocking() {
                    let event = match command {
                        TelemetryCommand::Reset => {
                            playback_tracking = None;
                            continue;
                        }
                        TelemetryCommand::ReportPlayback {
                            session: expected,
                            video_id,
                            playback_id,
                        } => {
                            playback_tracking = None;
                            let result = backend.report_playback(&expected, &video_id, &session);
                            let session_rejected =
                                result.as_ref().is_err_and(auth::session_was_rejected);
                            let mut resume_seconds = None;
                            let result = result
                                .map(|tracking| {
                                    resume_seconds = tracking.resume_seconds;
                                    playback_tracking =
                                        Some((Arc::downgrade(&expected), playback_id, tracking));
                                })
                                .map_err(|error| format!("{error:#}"));
                            Event::PlaybackReported {
                                session: expected,
                                video_id,
                                result,
                                session_rejected,
                                watchtime: false,
                                resume_seconds,
                            }
                        }
                        TelemetryCommand::ReportWatchtime {
                            session: expected,
                            report,
                        } => {
                            let result = (|| {
                                require_current_session(&session, &expected)?;
                                let (owner, id, tracking) = playback_tracking.as_ref().context(
                                    "Playback history was not started for this listening session",
                                )?;
                                ensure!(
                                    owner
                                        .upgrade()
                                        .is_some_and(|owner| Arc::ptr_eq(&owner, &expected))
                                        && *id == report.playback_id,
                                    "The listening session changed"
                                );
                                backend.report_watchtime(&expected, tracking, &report, &session)
                            })();
                            let session_rejected =
                                result.as_ref().is_err_and(auth::session_was_rejected);
                            let result =
                                result.map_err(|error: anyhow::Error| format!("{error:#}"));
                            Event::PlaybackReported {
                                session: expected,
                                video_id: report.video_id,
                                result,
                                session_rejected,
                                watchtime: true,
                                resume_seconds: None,
                            }
                        }
                    };
                    let _ = events.send_blocking(event);
                }
            })
            .expect("start account telemetry worker");
        Self { sender, running }
    }

    fn finish(self) {
        drop(self.sender);
        let _ = self.running.recv_timeout(HISTORY_LIMIT);
    }
}

struct ReadbackWorker {
    sender: async_channel::Sender<PlaylistReadbackJob>,
    wake: Arc<ReadbackWake>,
    thread: thread::JoinHandle<()>,
}

impl ReadbackWorker {
    #[expect(
        clippy::expect_used,
        reason = "the app cannot run without this worker, and spawning one fails only when the OS is out of threads"
    )]
    fn start(
        backend: impl AccountBackend,
        session: SharedSession,
        events: async_channel::Sender<Event>,
    ) -> Self {
        let (sender, jobs) = async_channel::unbounded::<PlaylistReadbackJob>();
        let wake = Arc::new(ReadbackWake::default());
        let worker_wake = wake.clone();
        let thread = thread::Builder::new()
            .name("account-readback".into())
            .spawn(move || {
                while let Ok(job) = jobs.recv_blocking() {
                    let result = backend.finish_playlist_readback(
                        &job.session,
                        &job.id,
                        &job.mutation,
                        &session,
                        &worker_wake,
                    );
                    let session_rejected = result.as_ref().is_err_and(auth::session_was_rejected);
                    let result = result.map_err(|error| format!("{error:#}"));
                    let _ = events.send_blocking(Event::Applied {
                        session: job.session,
                        mutation: job.mutation,
                        result,
                        session_rejected,
                    });
                }
            })
            .expect("start account readback worker");
        Self {
            sender,
            wake,
            thread,
        }
    }

    fn finish(self) {
        drop(self.sender);
        self.wake.close();
        let _ = self.thread.join();
    }
}

#[cfg(test)]
pub fn start(
    session: SharedSession,
) -> (
    async_channel::Sender<Command>,
    async_channel::Receiver<Event>,
    Worker,
) {
    start_with_prefetch(session, None)
}

pub fn start_with_prefetch(
    session: SharedSession,
    prefetch: Option<SessionPrefetch>,
) -> (
    async_channel::Sender<Command>,
    async_channel::Receiver<Event>,
    Worker,
) {
    start_with_backend(session, prefetch, LiveBackend)
}

#[expect(
    clippy::expect_used,
    reason = "the app cannot run without this worker, and spawning one fails only when the OS is out of threads"
)]
fn start_with_backend(
    session: SharedSession,
    mut prefetched: Option<SessionPrefetch>,
    backend: impl AccountBackend,
) -> (
    async_channel::Sender<Command>,
    async_channel::Receiver<Event>,
    Worker,
) {
    let (requests, commands) = async_channel::bounded(64);
    let (events, completed) = async_channel::unbounded();
    let worker = thread::Builder::new()
        .name("account-sync".into())
        .spawn(move || -> Result<()> {
            let mut cleanup_error = None;
            let mut telemetry: Option<TelemetryWorker> = None;
            let mut readback: Option<ReadbackWorker> = None;
            while let Ok(command) = commands.recv_blocking() {
                let event = match command {
                    Command::Connect(operation) => {
                        let opened = auth::BrowserProfile::open(&operation, None);
                        browser_event(operation, opened)
                    }
                    Command::ConnectOffered { operation, offer } => {
                        let opened = auth::BrowserProfile::open(&operation, Some(&offer));
                        browser_event(operation, opened)
                    }
                    Command::ReadBrowser { operation, profile } => {
                        let result = (|| {
                            let candidate = profile.read_session(&operation)?;
                            let catalog = backend.catalog()?;
                            let connection = Connection::verify(candidate, &catalog)?;
                            ensure!(!operation.is_cancelled(), "Account connection cancelled");
                            Ok(connection)
                        })().map_err(|error: anyhow::Error| format!("{error:#}"));
                        Event::AccountPreview { operation, result }
                    }
                    Command::Restore(operation) => {
                        let mut refreshed = false;
                        let result = (|| {
                            ensure!(auth::ACCOUNT_LOGIN_ENABLED, "Account connection is disabled until the security review is complete.");
                            ensure!(!operation.is_cancelled(), "Account connection cancelled");
                            let candidate = match prefetched
                                .take()
                                .filter(|prefetch| prefetch.operation.matches(&operation))
                            {
                                Some(prefetch) => prefetch.take()?,
                                None => Session::load(&operation)?.map(Arc::new),
                            };
                            ensure!(!operation.is_cancelled(), "Account connection cancelled");
                            candidate.map(|candidate| {
                                let _ = events.send_blocking(Event::RestoreLoaded { operation: operation.clone(), session: candidate.clone() });
                                let catalog = backend.catalog()?;
                                let (connection, renewed) = restore_connection(
                                    candidate,
                                    &operation,
                                    |candidate| Connection::verify(candidate, &catalog),
                                    |profile| profile.read_session(&operation),
                                )?;
                                refreshed = renewed;
                                Ok(connection)
                            }).transpose()
                        })();
                        match result {
                            Err(error) if auth::could_not_check(&error) => Event::RestoreUnreachable { operation, error: format!("{error:#}") },
                            result => Event::Connected { operation, result: result.map_err(|error| format!("{error:#}")), save_session: refreshed },
                        }
                    }
                    Command::Refresh { operation, expected } => {
                        let mut refreshed = false;
                        let result = (|| {
                            ensure!(auth::ACCOUNT_LOGIN_ENABLED, "Account connection is unavailable");
                            let catalog = backend.catalog()?;
                            let (connection, renewed) = refresh_connection(
                                &session,
                                &expected,
                                &operation,
                                |candidate| Connection::verify(candidate, &catalog),
                                |profile| profile.read_session(&operation),
                            )?;
                            refreshed = renewed;
                            Ok(Some(connection))
                        })();
                        Event::Connected { operation, result: result.map_err(|error: anyhow::Error| format!("{error:#}")), save_session: refreshed }
                    }
                    Command::Disconnect { operation, playback } => {
                        // End in-memory authority even if keyring removal needs another attempt.
                        if let Ok(mut current) = session.write() { *current = None; }
                        if let Some(worker) = &telemetry {
                            let _ = worker.sender.force_send(TelemetryCommand::Reset);
                        }
                        if let Some(worker) = &readback {
                            worker.wake.notify();
                        }
                        let result = backend.disconnect(playback);
                        cleanup_error = result.as_ref().err().cloned();
                        Event::Disconnected { operation, result }
                    }
                    Command::Apply { session: expected, mutation } => {
                        match backend.submit_mutation(&expected, &mutation, &session) {
                            Ok(MutationOutcome::Ready(effect)) => Event::Applied {
                                session: expected,
                                mutation,
                                result: Ok(effect),
                                session_rejected: false,
                            },
                            Ok(MutationOutcome::WaitForPlaylist { id }) => {
                                let worker = readback.get_or_insert_with(|| {
                                    ReadbackWorker::start(
                                        backend.clone(),
                                        session.clone(),
                                        events.clone(),
                                    )
                                });
                                let _ = worker.sender.send_blocking(PlaylistReadbackJob {
                                    session: expected,
                                    id,
                                    mutation,
                                });
                                continue;
                            }
                            Err(error) => {
                                let session_rejected = auth::session_was_rejected(&error);
                                Event::Applied {
                                    session: expected,
                                    mutation,
                                    result: Err(format!("{error:#}")),
                                    session_rejected,
                                }
                            }
                        }
                    }
                    Command::Persist(expected) | Command::SaveWithoutKeyring(expected) if !auth::ACCOUNT_LOGIN_ENABLED => {
                        Event::Persisted { session: expected, result: Err("Account connection is disabled until the security review is complete.".into()), keyring_unavailable: false }
                    }
                    Command::Persist(expected) => {
                        let result = persist_current_session(&session, &expected, || expected.save(), Session::disconnect);
                        let keyring_unavailable = result.as_ref().is_err_and(|error| error.is::<auth::KeyringUnavailable>());
                        Event::Persisted { session: expected, result: result.map_err(|error| format!("{error:#}")), keyring_unavailable }
                    }
                    Command::SaveWithoutKeyring(expected) => {
                        let result = persist_current_session(&session, &expected, || expected.save_without_keyring(), Session::disconnect);
                        Event::Persisted { session: expected, result: result.map_err(|error| format!("{error:#}")), keyring_unavailable: false }
                    }
                    Command::ReportPlayback { session: expected, video_id, playback_id } => {
                        let worker = telemetry.get_or_insert_with(|| {
                            TelemetryWorker::start(backend.clone(), session.clone(), events.clone())
                        });
                        if let Err(error) = worker.sender.try_send(TelemetryCommand::ReportPlayback {
                            session: expected.clone(),
                            video_id: video_id.clone(),
                            playback_id,
                        }) {
                            let message = match error {
                                async_channel::TrySendError::Full(_) => {
                                    "Too many pending playback history reports."
                                }
                                async_channel::TrySendError::Closed(_) => {
                                    "The playback history worker stopped."
                                }
                            };
                            Event::PlaybackReported {
                                session: expected,
                                video_id,
                                result: Err(message.into()),
                                session_rejected: false,
                                watchtime: false,
                                resume_seconds: None,
                            }
                        } else {
                            continue;
                        }
                    }
                    Command::ReportWatchtime { session: expected, report } => {
                        let worker = telemetry.get_or_insert_with(|| {
                            TelemetryWorker::start(backend.clone(), session.clone(), events.clone())
                        });
                        let video_id = report.video_id.clone();
                        if let Err(error) = worker.sender.try_send(TelemetryCommand::ReportWatchtime {
                            session: expected.clone(),
                            report,
                        }) {
                            let message = match error {
                                async_channel::TrySendError::Full(_) => {
                                    "Too many pending listening time reports."
                                }
                                async_channel::TrySendError::Closed(_) => {
                                    "The playback history worker stopped."
                                }
                            };
                            Event::PlaybackReported {
                                session: expected,
                                video_id,
                                result: Err(message.into()),
                                session_rejected: false,
                                watchtime: true,
                                resume_seconds: None,
                            }
                        } else {
                            continue;
                        }
                    }
                };
                // Closing the UI must not discard a queued sign-out behind this event.
                let _ = events.send_blocking(event);
            }
            drop(prefetched);
            if let Some(worker) = readback {
                worker.finish();
            }
            if let Some(worker) = telemetry {
                worker.finish();
            }
            if let Some(error) = cleanup_error {
                anyhow::bail!(error);
            }
            Ok(())
        })
        .expect("start account sync worker");
    let worker = Worker {
        commands: requests.clone(),
        thread: worker,
    };
    (requests, completed, worker)
}

fn finish_disconnect(
    playback: Result<Option<async_channel::Receiver<Result<(), String>>>, String>,
    remove_saved: impl FnOnce() -> Result<()>,
) -> Result<(), String> {
    let saved = remove_saved().map_err(|error| format!("{error:#}"));
    let playback = playback.and_then(|response| match response {
        Some(response) => response.recv_blocking().unwrap_or_else(|_| {
            Err("The player stopped before confirming credential cleanup. Restart the app.".into())
        }),
        None => Ok(()),
    });
    match (saved, playback) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(saved), Err(playback)) => Err(format!("{saved}. {playback}")),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

fn persist_current_session(
    shared: &SharedSession,
    expected: &Arc<Session>,
    save: impl FnOnce() -> Result<()>,
    clear: impl FnOnce() -> Result<()>,
) -> Result<()> {
    require_current_session(shared, expected)?;
    let saved = save();
    if let Err(revoked) = require_current_session(shared, expected) {
        clear().context("Could not remove a revoked account from the keyring")?;
        return Err(revoked);
    }
    saved
}

pub(crate) fn require_current_session(
    shared: &SharedSession,
    expected: &Arc<Session>,
) -> Result<()> {
    let current = shared
        .read()
        .map_err(|_| anyhow::anyhow!("Account connection is unavailable"))?;
    ensure!(
        current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, expected)),
        "The connected account changed. Refresh and try again."
    );
    Ok(())
}

impl Catalog {
    pub fn library(&self, section: Section) -> Result<Page> {
        self.require_account()?;
        let mut page = self.browse(&section.link())?;
        if section == Section::Liked {
            for shelf in &mut page.shelves {
                for item in &mut shelf.items {
                    if let Some(track) = item.track_mut() {
                        track.details.rating = Some(Rating::Like);
                    }
                }
            }
        }
        Ok(page)
    }
    fn require_account(&self) -> Result<()> {
        ensure!(self.session.is_some(), "Connect your Google account first");
        Ok(())
    }
    fn submit_mutation(
        &self,
        mutation: &Mutation,
        current: &SharedSession,
    ) -> Result<MutationOutcome> {
        let expected = self
            .session
            .as_ref()
            .context("Connect your Google account first")?;
        if let Mutation::PostComment { parent, .. } = mutation {
            let thread = send_post(
                current,
                expected,
                || self.mutation_request(mutation),
                |endpoint, body| self.request(endpoint, body),
                parent.is_some(),
            )?;
            return Ok(MutationOutcome::Ready(Effect::CommentPosted(Box::new(
                thread,
            ))));
        }
        let response = send_current_mutation(
            current,
            expected,
            || self.mutation_request(mutation),
            |endpoint, body| self.request(endpoint, body),
        )?;
        match mutation {
            Mutation::CreatePlaylist { .. } => {
                let id = created_playlist_id(&response)?;
                Ok(MutationOutcome::WaitForPlaylist {
                    id: playlist_id(id).to_owned(),
                })
            }
            Mutation::EditPlaylist { id, .. } => Ok(MutationOutcome::WaitForPlaylist {
                id: playlist_id(id).to_owned(),
            }),
            _ => Ok(MutationOutcome::Ready(mutation_effect(
                mutation, &response,
            )?)),
        }
    }

    fn finish_playlist_readback(
        &self,
        id: &str,
        current: &SharedSession,
        mutation: &Mutation,
        wake: &ReadbackWake,
    ) -> Result<Effect> {
        let expected = self
            .session
            .as_ref()
            .context("Connect your Google account first")?;
        let page = self.wait_for_playlist(id, current, expected, mutation, wake);
        if matches!(mutation, Mutation::CreatePlaylist { .. }) {
            require_current_session(current, expected)?;
            Ok(Effect::CreatedPlaylist {
                id: playlist_id(id).to_owned(),
                page: page.ok().map(Box::new),
            })
        } else {
            page.map(|page| Effect::EditedPlaylist(Box::new(page)))
        }
    }

    fn wait_for_playlist(
        &self,
        id: &str,
        current: &SharedSession,
        expected: &Arc<Session>,
        mutation: &Mutation,
        wake: &ReadbackWake,
    ) -> Result<Page> {
        let (generation, closed) = wake.snapshot();
        // Playlist reads can lag an acknowledged write. Retry reads, never the write.
        for attempt in 0..5 {
            require_current_session(current, expected)?;
            ensure!(!closed, "The account worker stopped.");
            let response = self.request("browse", json!({"browseId":format!("VL{}",playlist_id(id))}))
                .context("YouTube accepted the change, but refreshing the playlist failed. Refresh the playlist.")?;
            require_current_session(current, expected)?;
            if response.get("contents").is_some() {
                let page = self.bind_page(parse_page(&response, "Playlist")?, &response, None)?;
                if playlist_metadata_visible(mutation, &page) {
                    let tracks_visible = match mutation {
                        Mutation::CreatePlaylist {
                            initial_video_ids, ..
                        } => playlist_tracks_visible(initial_video_ids, &page, |continuation| {
                            require_current_session(current, expected)?;
                            let page = self.more(continuation).context(
                                    "YouTube accepted the change, but refreshing the rest of the playlist failed. Refresh the playlist.",
                                )?;
                            require_current_session(current, expected)?;
                            Ok(page)
                        })?,
                        _ => true,
                    };
                    if tracks_visible {
                        return Ok(page);
                    }
                }
            }
            if attempt < 4 && !wake.sleep(Duration::from_millis(500), generation) {
                require_current_session(current, expected)?;
                anyhow::bail!("The account worker stopped.");
            }
        }
        anyhow::bail!(
            "YouTube accepted the change, but the updated playlist is not available yet. Refresh the playlist."
        )
    }

    fn mutation_request(&self, mutation: &Mutation) -> Result<(&'static str, Value)> {
        Ok(match mutation {
            Mutation::RateSong { track, rating } => {
                (rating.endpoint(), json!({"target":{"videoId":track.id}}))
            }
            Mutation::SongLibrary { track, save } => {
                let token = if *save {
                    &track.details.add_library
                } else {
                    &track.details.remove_library
                };
                let token = token
                    .as_ref()
                    .context("Refresh this song before changing its library status")?;
                ("feedback", json!({"feedbackTokens":[token]}))
            }
            Mutation::EpisodeForLater { track, save } => {
                ensure!(
                    valid_video_id(&track.id),
                    "This episode has an invalid YouTube ID. Refresh and try again."
                );
                let body = if *save {
                    json!({
                        "playlistId": "SE",
                        "actions": [{"action": "ACTION_ADD_VIDEO", "addedVideoId": track.id}],
                    })
                } else {
                    json!({
                        "playlistId": "SE",
                        "actions": [
                            {"action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID", "removedVideoId": track.id},
                            {"action": "ACTION_REMOVE_WATCHED_VIDEOS", "suppressSuccessToast": true},
                        ],
                        "params": "cGQ%3D",
                    })
                };
                ("browse/edit_playlist", body)
            }
            Mutation::CollectionLibrary { collection, save } => {
                if collection.id.starts_with("UC") {
                    // An artist browse ID can differ from its subscribable channel.
                    let data = self.request("browse", json!({"browseId":collection.id}))?;
                    let subscription = ArtistSubscription::from_response(&data)?;
                    (
                        if *save {
                            "subscription/subscribe"
                        } else {
                            "subscription/unsubscribe"
                        },
                        json!({"channelIds":[subscription.channel_id]}),
                    )
                } else {
                    let playlist = match collection
                        .id
                        .strip_prefix("VL")
                        .or(collection.details.playlist_id.as_deref())
                        .or_else(|| collection.id.strip_prefix("MPSP"))
                    {
                        Some(id) => id.to_owned(),
                        None => {
                            let data = self.request("browse", json!({"browseId":collection.id}))?;
                            parse_page(&data, &collection.title)?
                                .header
                                .and_then(|header| header.collection.playlist_id)
                                .context("YouTube did not provide this collection's library ID")?
                        }
                    };
                    (
                        if *save {
                            "like/like"
                        } else {
                            "like/removelike"
                        },
                        json!({"target":{"playlistId":playlist}}),
                    )
                }
            }
            Mutation::CreatePlaylist {
                title,
                description,
                privacy,
                initial_video_ids,
            } => {
                ensure!(!title.trim().is_empty(), "Enter a playlist name");
                ensure!(
                    initial_video_ids.iter().all(|id| valid_video_id(id)),
                    "A song has an invalid YouTube ID. Refresh and try again."
                );
                let mut body = json!({"title":title.trim(),"description":description,"privacyStatus":privacy.value()});
                if !initial_video_ids.is_empty() {
                    body["videoIds"] = json!(initial_video_ids);
                }
                ("playlist/create", body)
            }
            Mutation::EditPlaylist {
                id,
                title,
                description,
                privacy,
            } => {
                ensure!(!title.trim().is_empty(), "Enter a playlist name");
                (
                    "browse/edit_playlist",
                    json!({"playlistId":playlist_id(id),"actions":[{"action":"ACTION_SET_PLAYLIST_NAME","playlistName":title.trim()},{"action":"ACTION_SET_PLAYLIST_DESCRIPTION","playlistDescription":description},{"action":"ACTION_SET_PLAYLIST_PRIVACY","playlistPrivacy":privacy.value()}]}),
                )
            }
            Mutation::DeletePlaylist { id } => {
                ("playlist/delete", json!({"playlistId":playlist_id(id)}))
            }
            Mutation::AddToPlaylist {
                id,
                tracks,
                duplicates,
            } => {
                let actions: Vec<_> = tracks
                    .iter()
                    .map(|track| {
                        let mut action =
                            json!({"action":"ACTION_ADD_VIDEO","addedVideoId":track.id});
                        if *duplicates {
                            action["dedupeOption"] = json!("DEDUPE_OPTION_SKIP");
                        }
                        action
                    })
                    .collect();
                (
                    "browse/edit_playlist",
                    json!({"playlistId":playlist_id(id),"actions":actions}),
                )
            }
            Mutation::RemoveFromPlaylist { id, entries } => {
                let actions: Vec<_> = entries
                    .iter()
                    .map(|entry| {
                        json!({"action":"ACTION_REMOVE_VIDEO","removedVideoId":entry.video_id,"setVideoId":entry.set_video_id})
                    })
                    .collect();
                (
                    "browse/edit_playlist",
                    json!({"playlistId":playlist_id(id),"actions":actions}),
                )
            }
            Mutation::MoveInPlaylist {
                id,
                set_video_id,
                before,
            } => {
                let mut action =
                    json!({"action":"ACTION_MOVE_VIDEO_BEFORE","setVideoId":set_video_id});
                if let Some(before) = before {
                    action["movedSetVideoIdSuccessor"] = json!(before);
                }
                (
                    "browse/edit_playlist",
                    json!({"playlistId":playlist_id(id),"actions":[action]}),
                )
            }
            Mutation::RemoveHistory { token }
            | Mutation::RemoveSearchHistory { token }
            | Mutation::DismissCard {
                dismissal: Dismissal { token, .. },
            }
            | Mutation::RestoreCard {
                undo: DismissalUndo { token, .. },
                ..
            } => ("feedback", json!({"feedbackTokens":[token]})),
            Mutation::VoteComment { action, .. } => (
                "comment/perform_comment_action",
                json!({"actions":[action]}),
            ),
            Mutation::PostComment {
                params,
                text,
                parent: None,
                ..
            } => (
                "comment/create_comment",
                json!({"createCommentParams":params,"commentText":text}),
            ),
            Mutation::PostComment {
                params,
                text,
                parent: Some(_),
                ..
            } => (
                "comment/create_comment_reply",
                json!({"createReplyParams":params,"commentText":text}),
            ),
        })
    }
}

fn playlist_metadata_visible(mutation: &Mutation, page: &Page) -> bool {
    match mutation {
        Mutation::CreatePlaylist {
            title,
            description,
            privacy,
            ..
        }
        | Mutation::EditPlaylist {
            title,
            description,
            privacy,
            ..
        } => {
            same_words(&page.title, title)
                && same_words(&page.description, description)
                && page.privacy.as_deref() == Some(privacy.value())
        }
        _ => false,
    }
}

/// YouTube need not keep the spaces and line breaks around what it saves.
fn same_words(saved: &str, sent: &str) -> bool {
    saved.split_whitespace().eq(sent.split_whitespace())
}

fn playlist_tracks_visible(
    video_ids: &[String],
    first: &Page,
    mut more: impl FnMut(&Continuation) -> Result<Page>,
) -> Result<bool> {
    let mut confirmed = 0;
    let mut continuations = HashSet::new();
    let mut tail = None;
    while confirmed < video_ids.len() {
        let page = tail.as_ref().unwrap_or(first);
        let before = confirmed;
        for track in page.tracks() {
            if track.id != video_ids[confirmed] {
                return Ok(false);
            }
            confirmed += 1;
            if confirmed == video_ids.len() {
                return Ok(true);
            }
        }
        let Some(continuation) = &page.continuation else {
            return Ok(false);
        };
        if confirmed == before || !continuations.insert(continuation.token().to_owned()) {
            return Ok(false);
        }
        tail = Some(more(continuation)?);
    }
    Ok(true)
}

fn created_playlist_id(response: &Value) -> Result<&str> {
    response["playlistId"]
        .as_str()
        .context("YouTube did not return the new playlist")
}

fn mutation_effect(mutation: &Mutation, response: &Value) -> Result<Effect> {
    if let Mutation::AddToPlaylist {
        tracks, duplicates, ..
    } = mutation
    {
        if !duplicates && duplicate_response(response) {
            return Ok(Effect::AlreadyAdded);
        }
        let mut requested = tracks.iter().map(Arc::as_ref).peekable();
        let mut reordered: HashMap<&str, VecDeque<&Track>> = HashMap::new();
        let mut occurrences = HashSet::with_capacity(tracks.len());
        let mut additions = Vec::with_capacity(tracks.len());
        for result in response["playlistEditResults"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let added = &result["playlistEditVideoAddedResultData"];
            let (Some(video), Some(occurrence)) =
                (added["videoId"].as_str(), added["setVideoId"].as_str())
            else {
                continue;
            };
            ensure!(
                !occurrence.is_empty(),
                "YouTube returned an empty playlist occurrence. Refresh the playlist."
            );
            ensure!(
                occurrences.insert(occurrence),
                "YouTube returned repeated playlist occurrences. Refresh the playlist."
            );
            let source = if let Some(track) = requested.next_if(|track| track.id == video) {
                track
            } else {
                // Index the remaining songs only on the first out-of-order reply.
                // Copies of one video keep their original order and metadata.
                for track in requested.by_ref() {
                    reordered.entry(&track.id).or_default().push_back(track);
                }
                reordered
                    .get_mut(video)
                    .and_then(VecDeque::pop_front)
                    .context(
                        "YouTube returned unexpected playlist additions. Refresh the playlist.",
                    )?
            };
            let mut track = source.clone();
            track.details.set_video_id = Some(occurrence.to_owned());
            additions.push(track);
        }
        ensure!(
            !additions.is_empty() && additions.len() == tracks.len(),
            "YouTube accepted the request but did not confirm every added song. Refresh the playlist before retrying."
        );
        return Ok(Effect::PlaylistAdded {
            additions,
            toast: response_toast(response),
        });
    }
    if let Mutation::EpisodeForLater { .. } = mutation {
        return Ok(Effect::EpisodeForLater {
            toast: response_toast(response),
        });
    }
    Ok(Effect::Changed)
}

fn response_toast(response: &Value) -> Option<String> {
    find(response, "notificationActionRenderer")
        .map(|renderer| crate::catalog::text(&renderer["responseText"]))
        .or_else(|| {
            find(response, "notificationTextRenderer")
                .map(|renderer| crate::catalog::text(&renderer["successResponseText"]))
        })
        .filter(|text| !text.is_empty())
}

fn duplicate_response(response: &Value) -> bool {
    let notification = find(response, "notificationActionRenderer")
        .map(|renderer| crate::catalog::text(&renderer["responseText"]));
    let dialog = find(response, "confirmDialogRenderer")
        .map(|renderer| crate::catalog::text(&renderer["title"]));
    notification.into_iter().chain(dialog).any(|text| {
        matches!(
            text.as_str(),
            "This track is already in the playlist"
                | "Song already in playlist"
                | "Already in playlist"
        )
    })
}

fn confirm_mutation(endpoint: &str, response: &Value, playlist_id: Option<&str>) -> Result<()> {
    if endpoint == "feedback" {
        crate::catalog::confirm_feedback(response)?;
    }
    if endpoint == "comment/perform_comment_action" {
        let results = response["actionResults"]
            .as_array()
            .filter(|results| !results.is_empty());
        ensure!(
            results.is_some_and(|results| results
                .iter()
                .all(|result| result["status"] == "STATUS_SUCCEEDED")),
            "YouTube did not confirm your vote on the comment"
        );
    }
    if endpoint == "browse/edit_playlist" {
        ensure!(
            response["status"] == "STATUS_SUCCEEDED",
            "YouTube did not confirm the playlist change"
        );
    }
    if endpoint == "playlist/delete" {
        let deleted = response
            .pointer("/command/commandExecutorCommand/commands")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|command| command.pointer("/handlePlaylistDeletionCommand/playlistId"))
            .any(|id| id.as_str().is_some_and(|id| Some(id) == playlist_id));
        ensure!(
            response["status"] == "STATUS_SUCCEEDED" || deleted,
            "YouTube did not confirm the playlist deletion"
        );
    }
    if let Some(status) = response["status"].as_str() {
        ensure!(
            status == "STATUS_SUCCEEDED",
            "YouTube did not save the change ({status})"
        );
    }
    Ok(())
}

fn send_current_mutation(
    current: &SharedSession,
    expected: &Arc<Session>,
    prepare: impl FnOnce() -> Result<(&'static str, Value)>,
    send: impl FnOnce(&str, Value) -> Result<Value>,
) -> Result<Value> {
    require_current_session(current, expected)?;
    let (endpoint, body) = prepare()?;
    // Resolving an artist or album can outlive the connected session.
    require_current_session(current, expected)?;
    let playlist_id = body
        .get("playlistId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let adding_without_duplicates = endpoint == "browse/edit_playlist"
        && body["actions"].as_array().is_some_and(|actions| {
            !actions.is_empty()
                && actions.iter().all(|action| {
                    action["action"] == "ACTION_ADD_VIDEO" && action.get("dedupeOption").is_none()
                })
        });
    let response = send(endpoint, body)?;
    require_current_session(current, expected)?;
    if adding_without_duplicates && duplicate_response(&response) {
        return Ok(response);
    }
    confirm_mutation(endpoint, &response, playlist_id.as_deref())?;
    Ok(response)
}

/// Sends a comment or reply once, never again on its own. Only YouTube showing the new
/// comment back is success. Past the send, a failure that is not a plain refusal, such as
/// a timeout or a server error, may still have posted it, and says so.
fn send_post(
    current: &SharedSession,
    expected: &Arc<Session>,
    prepare: impl FnOnce() -> Result<(&'static str, Value)>,
    send: impl FnOnce(&str, Value) -> Result<Value>,
    reply: bool,
) -> Result<Thread> {
    require_current_session(current, expected)?;
    let (endpoint, body) = prepare()?;
    let response = send(endpoint, body).map_err(|error| {
        let refused = auth::session_was_rejected(&error)
            || error.chain().any(|cause| {
                cause.downcast_ref::<reqwest::Error>().is_some_and(|error| {
                    error.is_connect()
                        || error.is_builder()
                        || error
                            .status()
                            .is_some_and(|status| status.is_client_error())
                })
            });
        if refused {
            error.context("It was not posted")
        } else {
            MaybePosted.into()
        }
    })?;
    require_current_session(current, expected).map_err(|_| MaybePosted)?;
    posted_comment(&response, reply)
}

pub(crate) fn playlist_id(id: &str) -> &str {
    id.strip_prefix("VL").unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist_page(occurrences: &[&str]) -> Page {
        Page {
            title: "Renamed".into(),
            description: "Updated description".into(),
            privacy: Some("PRIVATE".into()),
            shelves: vec![crate::catalog::Shelf {
                rows_per_column: None,
                strapline: String::new(),
                link: None,
                layout: crate::catalog::ShelfLayout::Songs,
                title: "Songs".into(),
                thumbnail: None,
                more: None,
                items: occurrences
                    .iter()
                    .map(|id| {
                        let mut track: Track = serde_json::from_value(json!({
                            "id":"abcdefghijk", "title":"Repeated song", "artist":"Artist"
                        }))
                        .unwrap();
                        track.details.set_video_id = Some((*id).into());
                        crate::catalog::Item::from(track)
                    })
                    .collect(),
            }],
            editable: true,
            ..Default::default()
        }
    }

    #[test]
    fn playlist_metadata_refresh_waits_for_the_acknowledged_values() {
        let ready = playlist_page(&["first"]);
        for mutation in [
            Mutation::CreatePlaylist {
                title: " Renamed ".into(),
                description: "Updated description".into(),
                privacy: Privacy::Private,
                initial_video_ids: vec!["abcdefghijk".into()],
            },
            Mutation::EditPlaylist {
                id: "PLedited".into(),
                title: " Renamed ".into(),
                description: "Updated  description \n".into(),
                privacy: Privacy::Private,
            },
        ] {
            assert!(playlist_metadata_visible(&mutation, &ready));
            for stale in [
                Page {
                    title: "Old name".into(),
                    ..ready.clone()
                },
                Page {
                    description: "Old description".into(),
                    ..ready.clone()
                },
                Page {
                    privacy: Some("PUBLIC".into()),
                    ..ready.clone()
                },
            ] {
                assert!(!playlist_metadata_visible(&mutation, &stale));
            }
        }
    }

    #[test]
    fn playlist_occurrence_edits_require_server_acknowledgement_without_a_partial_readback() {
        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let catalog = Catalog::new().unwrap().for_session(Some(expected.clone()));
        for (mutation, actions) in [
            (
                Mutation::RemoveFromPlaylist {
                    id: "PLedited".into(),
                    entries: ["first", "second"]
                        .map(|copy| PlaylistEntry {
                            video_id: "abcdefghijk".into(),
                            set_video_id: copy.into(),
                        })
                        .into(),
                },
                json!([
                    {"action":"ACTION_REMOVE_VIDEO","removedVideoId":"abcdefghijk","setVideoId":"first"},
                    {"action":"ACTION_REMOVE_VIDEO","removedVideoId":"abcdefghijk","setVideoId":"second"}
                ]),
            ),
            (
                Mutation::MoveInPlaylist {
                    id: "PLedited".into(),
                    set_video_id: "later-occurrence".into(),
                    before: Some("another-later-occurrence".into()),
                },
                json!([{
                    "action":"ACTION_MOVE_VIDEO_BEFORE",
                    "setVideoId":"later-occurrence",
                    "movedSetVideoIdSuccessor":"another-later-occurrence"
                }]),
            ),
        ] {
            for status in [
                Value::Null,
                json!("STATUS_FAILED"),
                json!("STATUS_SUCCEEDED"),
            ] {
                let result = send_current_mutation(
                    &shared,
                    &expected,
                    || catalog.mutation_request(&mutation),
                    |endpoint, body| {
                        assert_eq!(endpoint, "browse/edit_playlist");
                        assert_eq!(body["playlistId"], "PLedited");
                        assert_eq!(body["actions"], actions);
                        Ok(json!({"status":status}))
                    },
                );
                assert_eq!(result.is_ok(), status == "STATUS_SUCCEEDED");
            }
        }
    }

    #[test]
    fn playlist_additions_follow_server_order_and_keep_metadata_for_repeated_songs() {
        let mut tracks = playlist_page(&["old-a", "old-b", "old-c"]).tracks();
        tracks[1].id = "other012345".into();
        tracks[1].title = "Other song".into();
        tracks[2].title = "Second copy".into();
        let mutation = Mutation::AddToPlaylist {
            id: "PLedited".into(),
            tracks: crate::library::shared_tracks(tracks),
            duplicates: true,
        };
        let mut response = json!({"playlistEditResults":[
            {"playlistEditVideoAddedResultData":{"videoId":"other012345","setVideoId":"b"}},
            {"playlistEditVideoAddedResultData":{"videoId":"abcdefghijk","setVideoId":"a"}},
            {"playlistEditVideoAddedResultData":{"videoId":"abcdefghijk","setVideoId":"c"}}
        ]});
        let Effect::PlaylistAdded { additions, .. } =
            mutation_effect(&mutation, &response).unwrap()
        else {
            panic!("Expected confirmed additions");
        };
        assert_eq!(
            additions
                .iter()
                .map(|t| (t.title.as_str(), t.details.set_video_id.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("Other song", Some("b")),
                ("Repeated song", Some("a")),
                ("Second copy", Some("c"))
            ]
        );
        for (video, occurrence) in [
            ("abcdefghijk", json!("b")),
            ("abcdefghijk", json!("")),
            ("abcdefghijk", Value::Null),
            ("other012345", json!("c")),
        ] {
            response["playlistEditResults"][2]["playlistEditVideoAddedResultData"] =
                json!({"videoId":video, "setVideoId":occurrence});
            assert!(mutation_effect(&mutation, &response).is_err());
        }
    }

    #[test]
    fn playlist_additions_require_each_returned_video_and_occurrence() {
        let mut tracks = playlist_page(&["old-first", "old-second"]).tracks();
        tracks[1].title = "Second source title".into();
        let mutation = Mutation::AddToPlaylist {
            id: "PLedited".into(),
            tracks: crate::library::shared_tracks(tracks),
            duplicates: true,
        };
        for results in [
            json!([]),
            json!([{"playlistEditVideoAddedResultData":{"videoId":"abcdefghijk","setVideoId":"first"}}]),
            json!([{"playlistEditVideoAddedResultData":{"videoId":"wrong-video","setVideoId":"first"}}]),
        ] {
            assert!(mutation_effect(&mutation, &json!({"playlistEditResults":results})).is_err());
        }
        let effect = mutation_effect(
            &mutation,
            &json!({"playlistEditResults":[
                {"playlistEditVideoAddedResultData":{"videoId":"abcdefghijk","setVideoId":"first"}},
                {"playlistEditVideoAddedResultData":{"videoId":"abcdefghijk","setVideoId":"second"}}
            ]}),
        )
        .unwrap();
        assert!(
            matches!(effect, Effect::PlaylistAdded { additions, toast: None }
                if additions.len() == 2
                    && additions[0].details.set_video_id.as_deref() == Some("first")
                    && additions[1].details.set_video_id.as_deref() == Some("second")
                    && additions[0].title == "Repeated song"
                    && additions[1].title == "Second source title")
        );
        let effect = mutation_effect(
            &mutation,
            &json!({
                "playlistEditResults":[
                    {"playlistEditVideoAddedResultData":{"videoId":"abcdefghijk","setVideoId":"first"}},
                    {"playlistEditVideoAddedResultData":{"videoId":"abcdefghijk","setVideoId":"second"}}
                ],
                "actions":[{"addToToastAction":{"item":{"notificationActionRenderer":{"responseText":{"runs":[{"text":"Saved to "},{"text":"Road trip"}]}}}}}]
            }),
        )
        .unwrap();
        assert!(
            matches!(effect, Effect::PlaylistAdded { toast: Some(toast), .. } if toast == "Saved to Road trip")
        );
    }

    #[test]
    fn duplicate_addition_prompts_without_retrying_and_generic_failure_stays_an_error() {
        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let catalog = Catalog::new().unwrap().for_session(Some(expected.clone()));
        let mutation = Mutation::AddToPlaylist {
            id: "PLedited".into(),
            tracks: crate::library::shared_tracks(playlist_page(&["old"]).tracks()),
            duplicates: false,
        };
        let response = json!({"status":"STATUS_FAILED","actions":[{"addToToastAction":{"item":{"notificationActionRenderer":{"responseText":{"runs":[{"text":"This track is already in the playlist"}]}}}}}]});
        let returned = send_current_mutation(
            &shared,
            &expected,
            || catalog.mutation_request(&mutation),
            |endpoint, body| {
                assert_eq!(endpoint, "browse/edit_playlist");
                assert_eq!(body, json!({"playlistId":"PLedited","actions":[{"action":"ACTION_ADD_VIDEO","addedVideoId":"abcdefghijk"}]}));
                Ok(response.clone())
            },
        )
        .unwrap();
        assert!(matches!(
            mutation_effect(&mutation, &returned).unwrap(),
            Effect::AlreadyAdded
        ));
        assert!(
            send_current_mutation(
                &shared,
                &expected,
                || catalog.mutation_request(&mutation),
                |_, _| Ok(json!({"status":"STATUS_FAILED"}))
            )
            .is_err()
        );
        let anyway = Mutation::AddToPlaylist {
            id: "PLedited".into(),
            tracks: crate::library::shared_tracks(playlist_page(&["old"]).tracks()),
            duplicates: true,
        };
        let (_, body) = catalog.mutation_request(&anyway).unwrap();
        assert_eq!(
            body,
            json!({"playlistId":"PLedited","actions":[{"action":"ACTION_ADD_VIDEO","addedVideoId":"abcdefghijk","dedupeOption":"DEDUPE_OPTION_SKIP"}]})
        );
    }

    #[test]
    fn episode_for_later_sends_se_edit_payloads_and_parses_toasts() {
        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let catalog = Catalog::new().unwrap().for_session(Some(expected.clone()));
        let track = playlist_page(&["ep-1"]).tracks().remove(0);

        let save = Mutation::EpisodeForLater {
            track: track.clone(),
            save: true,
        };
        assert_eq!(save.key(), track.id);
        let save_response = send_current_mutation(
            &shared,
            &expected,
            || catalog.mutation_request(&save),
            |endpoint, body| {
                assert_eq!(endpoint, "browse/edit_playlist");
                assert_eq!(
                    body,
                    json!({
                        "playlistId": "SE",
                        "actions": [{"action": "ACTION_ADD_VIDEO", "addedVideoId": "abcdefghijk"}]
                    })
                );
                Ok(json!({
                    "status": "STATUS_SUCCEEDED",
                    "actions": [{"addToToastAction": {"item": {"notificationActionRenderer": {
                        "responseText": {"runs": [{"text": "Saved to Episodes for Later"}]}
                    }}}}]
                }))
            },
        )
        .unwrap();
        assert!(matches!(
            mutation_effect(&save, &save_response).unwrap(),
            Effect::EpisodeForLater { toast: Some(toast) } if toast == "Saved to Episodes for Later"
        ));

        let remove = Mutation::EpisodeForLater {
            track: track.clone(),
            save: false,
        };
        assert_eq!(remove.key(), track.id);
        let remove_response = send_current_mutation(
            &shared,
            &expected,
            || catalog.mutation_request(&remove),
            |endpoint, body| {
                assert_eq!(endpoint, "browse/edit_playlist");
                assert_eq!(
                    body,
                    json!({
                        "playlistId": "SE",
                        "actions": [
                            {"action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID", "removedVideoId": "abcdefghijk"},
                            {"action": "ACTION_REMOVE_WATCHED_VIDEOS", "suppressSuccessToast": true}
                        ],
                        "params": "cGQ%3D"
                    })
                );
                Ok(json!({"status": "STATUS_SUCCEEDED"}))
            },
        )
        .unwrap();
        assert!(matches!(
            mutation_effect(&remove, &remove_response).unwrap(),
            Effect::EpisodeForLater { toast: None }
        ));

        let mut invalid = track;
        invalid.id = "bad id".into();
        assert!(
            catalog
                .mutation_request(&Mutation::EpisodeForLater {
                    track: invalid,
                    save: true,
                })
                .is_err()
        );
    }

    #[test]
    fn a_comment_vote_sends_its_action_and_succeeds_only_when_youtube_confirms() {
        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let catalog = Catalog::new().unwrap().for_session(Some(expected.clone()));
        let vote = Mutation::VoteComment {
            video_id: "abcdefghijk".into(),
            comment_id: "Ugcomment".into(),
            action: "like-token".into(),
            previous: Vote::None,
        };
        let send = |response: Value| {
            send_current_mutation(
                &shared,
                &expected,
                || catalog.mutation_request(&vote),
                |endpoint, body| {
                    assert_eq!(endpoint, "comment/perform_comment_action");
                    assert_eq!(body, json!({"actions":["like-token"]}));
                    Ok(response)
                },
            )
        };
        assert!(send(json!({"actionResults":[{"status":"STATUS_SUCCEEDED"}]})).is_ok());
        for unconfirmed in [
            json!({}),
            json!({"actionResults":[]}),
            json!({"actionResults":[{"status":"STATUS_FAILED"}]}),
        ] {
            assert!(send(unconfirmed).is_err());
        }
    }

    #[test]
    fn a_post_is_sent_once_and_counts_only_when_youtube_shows_the_comment_back() {
        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let catalog = Catalog::new().unwrap().for_session(Some(expected.clone()));
        let shown = |action: &str, contents: Value| {
            json!({
                "actionResults": [{"status": "STATUS_SUCCEEDED"}],
                "actions": [{action: {"contents": contents}}],
                "frameworkUpdates": {"entityBatchUpdate": {"mutations": [{
                    "entityKey": "posted",
                    "payload": {"commentEntityPayload": {
                        "properties": {"commentId": "Ugposted", "content": {"content": "Shown by YouTube"}}
                    }}
                }]}}
            })
        };
        let view = json!({"commentViewModel": {"commentKey": "posted"}});
        let comment = shown(
            "createCommentAction",
            json!({"commentThreadRenderer": {"commentViewModel": view}}),
        );
        let reply = shown("createCommentReplyAction", view.clone());
        let post = |parent: Option<&str>, answer: Result<Value>| {
            let mutation = Mutation::PostComment {
                video_id: "abcdefghijk".into(),
                params: "params".into(),
                text: "Great song".into(),
                parent: parent.map(str::to_owned),
            };
            let sends = std::cell::Cell::new(0);
            let result = send_post(
                &shared,
                &expected,
                || catalog.mutation_request(&mutation),
                |endpoint, body| {
                    sends.set(sends.get() + 1);
                    match parent {
                        None => {
                            assert_eq!(endpoint, "comment/create_comment");
                            assert_eq!(
                                body,
                                json!({"createCommentParams":"params","commentText":"Great song"})
                            );
                        }
                        Some(_) => {
                            assert_eq!(endpoint, "comment/create_comment_reply");
                            assert_eq!(
                                body,
                                json!({"createReplyParams":"params","commentText":"Great song"})
                            );
                        }
                    }
                    answer
                },
                parent.is_some(),
            );
            assert_eq!(sends.get(), 1, "a post is never sent twice");
            result
        };
        for (parent, answer) in [(None, comment.clone()), (Some("Ugparent"), reply)] {
            let thread = post(parent, Ok(answer)).unwrap();
            assert_eq!(thread.comment.id, "Ugposted");
            assert_eq!(thread.comment.text, "Shown by YouTube");
        }
        let maybe = |result: Result<Thread>| result.unwrap_err().is::<MaybePosted>();
        assert!(maybe(post(
            None,
            Err(anyhow::anyhow!("operation timed out"))
        )));
        assert!(maybe(post(None, Ok(json!({})))));
        assert!(maybe(post(Some("Ugparent"), Ok(comment))));
        let mut failed = shown("createCommentAction", json!({}));
        failed["actionResults"][0]["status"] = json!("STATUS_FAILED");
        let refused = post(None, Ok(failed)).unwrap_err();
        assert!(!refused.is::<MaybePosted>() && refused.to_string().contains("did not post"));
        let unsent = reqwest::blocking::Client::new()
            .get("not a url")
            .send()
            .unwrap_err();
        for refusal in [anyhow::Error::new(auth::RejectedSession), unsent.into()] {
            let error = post(None, Err(refusal)).unwrap_err();
            assert_eq!(error.to_string(), "It was not posted");
        }
    }

    #[test]
    fn playlist_deletion_confirmation_requires_the_requested_id() {
        let confirmed = json!({"command":{"commandExecutorCommand":{"commands":[
            {"handlePlaylistDeletionCommand":{"playlistId":"PLdeleted"}},
            {"removeFromGuideSectionAction":{"guideEntryId":"unrelated"}}
        ]}}});
        assert!(confirm_mutation("playlist/delete", &confirmed, Some("PLdeleted")).is_ok());
        assert!(confirm_mutation("playlist/delete", &confirmed, Some("PLother")).is_err());
        assert!(confirm_mutation("playlist/delete", &confirmed, None).is_err());
        assert!(confirm_mutation("playlist/delete", &json!({}), Some("PLdeleted")).is_err());
        assert!(
            confirm_mutation(
                "playlist/delete",
                &json!({"status":"STATUS_SUCCEEDED"}),
                Some("PLdeleted")
            )
            .is_ok()
        );
        let mut failed = confirmed;
        failed["status"] = json!("STATUS_FAILED");
        assert!(confirm_mutation("playlist/delete", &failed, Some("PLdeleted")).is_err());
    }

    #[test]
    #[ignore = "requires a public YouTube Music artist read; sends no account mutation"]
    fn live_artist_subscription_request_uses_the_canonical_channel() {
        let catalog = Catalog::new().unwrap();
        let artist = Collection {
            id: "UCmMUZbaYdNH0bEd1PAlAqsA".into(),
            title: "Oasis".into(),
            subtitle: String::new(),
            thumbnail: None,
            details: Default::default(),
        };
        for (save, expected_endpoint) in [
            (true, "subscription/subscribe"),
            (false, "subscription/unsubscribe"),
        ] {
            let (endpoint, body) = catalog
                .mutation_request(&Mutation::CollectionLibrary {
                    collection: artist.clone(),
                    save,
                })
                .unwrap();
            assert_eq!(endpoint, expected_endpoint);
            assert_eq!(body, json!({"channelIds":["UCUDVBtnOQi4c7E8jebpjc9Q"]}));
        }
    }

    #[test]
    #[ignore = "requires public YouTube Music album and podcast reads; sends no account mutation"]
    fn live_library_requests_find_an_album_and_a_show_without_a_playlist_id() {
        let catalog = Catalog::new().unwrap();
        for (id, playlist) in [
            ("MPREb_K8qWMWVqXGi", "OLAK5uy_"),
            (
                "MPSPPLrAXtmErZgOdP_8GztsuKi9nrraNbKKp4",
                "PLrAXtmErZgOdP_8GztsuKi9nrraNbKKp4",
            ),
        ] {
            let (endpoint, body) = catalog
                .mutation_request(&Mutation::CollectionLibrary {
                    collection: Collection {
                        id: id.into(),
                        title: String::new(),
                        subtitle: String::new(),
                        thumbnail: None,
                        details: Default::default(),
                    },
                    save: true,
                })
                .unwrap();
            assert_eq!(endpoint, "like/like");
            let target = body["target"]["playlistId"].as_str().unwrap();
            assert!(target.starts_with(playlist), "{id} gave {target}");
        }
    }

    #[test]
    fn playlist_creation_preserves_submitted_songs_in_order_with_duplicates() {
        let catalog = Catalog::new().unwrap();
        for (ids, expected) in [
            (vec![], None),
            (vec!["abcdefghijk"], Some(json!(["abcdefghijk"]))),
            (
                vec!["abcdefghijk", "lmnopqrstuv", "abcdefghijk"],
                Some(json!(["abcdefghijk", "lmnopqrstuv", "abcdefghijk"])),
            ),
        ] {
            let submitted = Mutation::CreatePlaylist {
                title: " First playlist ".into(),
                description: "Description".into(),
                privacy: Privacy::Unlisted,
                initial_video_ids: ids.into_iter().map(str::to_owned).collect(),
            };
            let (endpoint, body) = catalog.mutation_request(&submitted).unwrap();
            assert_eq!(endpoint, "playlist/create");
            assert_eq!(body["title"], "First playlist");
            assert_eq!(body["description"], "Description");
            assert_eq!(body["privacyStatus"], "UNLISTED");
            match expected {
                Some(expected) => assert_eq!(body["videoIds"], expected),
                None => assert!(body.get("videoIds").is_none()),
            }
        }
        assert_eq!(
            created_playlist_id(&json!({"playlistId":"PLcreated"})).unwrap(),
            "PLcreated"
        );
        assert!(created_playlist_id(&json!({})).is_err());
        for invalid in 0..3 {
            let mut initial_video_ids = vec!["abcdefghijk".into(); 3];
            initial_video_ids[invalid] = "invalid".into();
            assert!(
                catalog
                    .mutation_request(&Mutation::CreatePlaylist {
                        title: "First playlist".into(),
                        description: String::new(),
                        privacy: Privacy::Private,
                        initial_video_ids,
                    })
                    .is_err(),
                "Every submitted song ID must be validated"
            );
        }
    }

    #[test]
    fn playlist_creation_readback_checks_the_complete_ordered_queue() {
        let page = |ids: &[&str], continuation: Option<&str>| {
            let mut page = playlist_page(&[]);
            page.shelves[0].items = ids
                .iter()
                .map(|id| {
                    crate::catalog::Item::Track(
                        serde_json::from_value(json!({
                            "id":id, "title":"Song", "artist":"Artist"
                        }))
                        .unwrap(),
                    )
                })
                .collect();
            page.continuation = continuation
                .map(|token| Continuation::from_response(token, &json!({}), None).unwrap());
            page
        };
        let ids = ["abcdefghijk", "lmnopqrstuv", "abcdefghijk"].map(str::to_owned);
        let mut reads = 0;
        assert!(
            playlist_tracks_visible(&ids, &page(&["abcdefghijk"], Some("tail")), |token| {
                reads += 1;
                assert_eq!(token.token(), "tail");
                Ok(page(&["lmnopqrstuv", "abcdefghijk"], Some("unused")))
            })
            .unwrap()
        );
        assert_eq!(reads, 1, "Read only until every submitted song is verified");

        for tail in [
            page(&["lmnopqrstuv"], None),
            page(&["lmnopqrstuv", "lmnopqrstuv"], None),
            page(&["lmnopqrstuv"], Some("tail")),
            page(&[], Some("another-tail")),
        ] {
            let mut reads = 0;
            assert!(
                !playlist_tracks_visible(&ids, &page(&["abcdefghijk"], Some("tail")), |_| {
                    reads += 1;
                    assert_eq!(reads, 1, "Repeated or empty pages must not keep loading");
                    Ok(tail.clone())
                })
                .unwrap(),
                "A prefix, missing duplicate, wrong order or looping continuation is not confirmation"
            );
        }
        let failed = playlist_tracks_visible(&ids, &page(&["abcdefghijk"], Some("tail")), |_| {
            anyhow::bail!("Synthetic continuation failure")
        });
        assert!(
            failed
                .unwrap_err()
                .to_string()
                .contains("Synthetic continuation failure")
        );
    }
    fn synthetic_session() -> Session {
        serde_json::from_value(json!({
            "cookie":"SAPISID=synthetic-test-value",
            "playback_cookie":"# Netscape HTTP Cookie File\n",
            "authuser":"0", "delegated_session_id":null, "client_version":"test",
            "data_sync_id":"synthetic-user||"
        }))
        .unwrap()
    }

    fn sourced_session() -> Session {
        let mut saved = synthetic_session();
        saved.source_profile = Some(
            serde_json::from_value(json!({
                "browser":"Zen", "name":"Confirmed profile", "path":"/synthetic/confirmed-profile"
            }))
            .unwrap(),
        );
        saved
    }

    fn synthetic_connection(session: impl Into<Arc<Session>>) -> Connection {
        Connection {
            session: session.into(),
            account: Account {
                thumbnail: None,
                name: "Synthetic account".into(),
                handle: String::new(),
            },
        }
    }

    #[test]
    fn active_recheck_keeps_the_verified_session_without_browser_access() {
        let shared = auth::shared(Some(sourced_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let (connection, renewed) = refresh_connection(
            &shared,
            &expected,
            &Operation::default(),
            |candidate| Ok(synthetic_connection(candidate)),
            |_| panic!("A valid current session must not read browser cookies"),
        )
        .unwrap();
        assert!(!renewed);
        assert!(Arc::ptr_eq(&connection.session, &expected));
        assert!(require_current_session(&shared, &expected).is_ok());
    }

    #[test]
    fn unchanged_profile_credentials_do_not_restart_active_renewal() {
        let shared = auth::shared(Some(sourced_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let checks = std::cell::Cell::new(0);
        let reads = std::cell::Cell::new(0);
        let (connection, renewed) = refresh_connection(
            &shared,
            &expected,
            &Operation::default(),
            |candidate| {
                checks.set(checks.get() + 1);
                if checks.get() == 1 {
                    return Err(auth::RejectedSession.into());
                }
                Ok(synthetic_connection(candidate))
            },
            |_| {
                reads.set(reads.get() + 1);
                Ok((*expected).clone())
            },
        )
        .unwrap();
        assert_eq!(checks.get(), 2);
        assert_eq!(reads.get(), 1);
        assert!(!renewed);
        assert!(Arc::ptr_eq(&connection.session, &expected));
        assert!(require_current_session(&shared, &expected).is_ok());
    }

    #[test]
    fn active_renewal_is_verified_once_without_publishing_credentials() {
        let shared = auth::shared(Some(sourced_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let checks = std::cell::Cell::new(0);
        let reads = std::cell::Cell::new(0);
        let (connection, renewed) = refresh_connection(
            &shared,
            &expected,
            &Operation::default(),
            |candidate| {
                checks.set(checks.get() + 1);
                if checks.get() == 1 {
                    return Err(auth::RejectedSession.into());
                }
                assert_eq!(candidate.client_version, "renewed");
                Ok(synthetic_connection(candidate))
            },
            |source| {
                reads.set(reads.get() + 1);
                assert_eq!(source.name, "Confirmed profile");
                let mut candidate = (*expected).clone();
                candidate.client_version = "renewed".into();
                Ok(candidate)
            },
        )
        .unwrap();
        assert!(renewed);
        assert_eq!(checks.get(), 2);
        assert_eq!(reads.get(), 1);
        assert!(!Arc::ptr_eq(&connection.session, &expected));
        assert!(require_current_session(&shared, &expected).is_ok());
        assert!(require_current_session(&shared, &connection.session).is_err());
    }

    #[test]
    fn cancelled_active_rechecks_cannot_read_the_profile_or_publish() {
        for during_verification in [false, true] {
            let shared = auth::shared(Some(sourced_session()));
            let expected = shared.read().unwrap().clone().unwrap();
            let operation = Operation::default();
            if !during_verification {
                operation.cancel();
            }
            let checks = std::cell::Cell::new(0);
            let result = refresh_connection(
                &shared,
                &expected,
                &operation,
                |_| {
                    checks.set(checks.get() + 1);
                    operation.cancel();
                    Err(auth::RejectedSession.into())
                },
                |_| panic!("A cancelled recheck must not read the browser profile"),
            );
            assert!(result.err().unwrap().to_string().contains("cancelled"));
            assert_eq!(checks.get(), usize::from(during_verification));
            assert!(require_current_session(&shared, &expected).is_ok());
        }
    }

    #[test]
    fn active_renewal_rejects_replacement_at_every_io_boundary() {
        for replaced_at in ["before", "verification", "profile", "renewal"] {
            let shared = auth::shared(Some(sourced_session()));
            let expected = shared.read().unwrap().clone().unwrap();
            // Byte-identical credentials still belong to a different connection.
            let replacement = Arc::new((*expected).clone());
            let replace = || *shared.write().unwrap() = Some(replacement.clone());
            if replaced_at == "before" {
                replace();
            }
            let checks = std::cell::Cell::new(0);
            let reads = std::cell::Cell::new(0);
            let result = refresh_connection(
                &shared,
                &expected,
                &Operation::default(),
                |candidate| {
                    checks.set(checks.get() + 1);
                    if checks.get() == 1 {
                        if replaced_at == "verification" {
                            replace();
                        }
                        return Err(auth::RejectedSession.into());
                    }
                    if replaced_at == "renewal" {
                        replace();
                    }
                    Ok(synthetic_connection(candidate))
                },
                |_| {
                    reads.set(reads.get() + 1);
                    if replaced_at == "profile" {
                        replace();
                    }
                    Ok((*expected).clone())
                },
            );
            assert!(
                format!("{:#}", result.err().unwrap()).contains("account changed"),
                "{replaced_at}"
            );
            assert_eq!(
                reads.get(),
                usize::from(matches!(replaced_at, "profile" | "renewal")),
                "{replaced_at}"
            );
            assert_eq!(
                checks.get(),
                match replaced_at {
                    "before" => 0,
                    "renewal" => 2,
                    _ => 1,
                },
                "{replaced_at}"
            );
            assert!(require_current_session(&shared, &replacement).is_ok());
        }
    }

    #[test]
    fn valid_saved_sessions_restore_without_reading_the_browser() {
        let saved = Arc::new(sourced_session());
        let (connection, save_session) = restore_connection(
            saved.clone(),
            &Operation::default(),
            |candidate| Ok(synthetic_connection(candidate)),
            |_| panic!("A valid saved session must not read browser cookies"),
        )
        .unwrap();
        assert!(!save_session);
        assert_eq!(connection.account.name, "Synthetic account");
        assert!(Arc::ptr_eq(&connection.session, &saved));
    }

    #[test]
    fn rejected_sessions_refresh_only_the_confirmed_profile() {
        let saved = sourced_session();
        let checks = std::cell::Cell::new(0);
        let operation = Operation::default();
        let (_, save_session) = restore_connection(
            saved.clone(),
            &operation,
            |candidate| {
                checks.set(checks.get() + 1);
                if checks.get() == 1 {
                    return Err(auth::RejectedSession.into());
                }
                assert_eq!(candidate.client_version, "refreshed");
                Ok(synthetic_connection(candidate))
            },
            |source| {
                assert_eq!(
                    serde_json::to_value(source).unwrap(),
                    serde_json::to_value(saved.source_profile.as_ref().unwrap()).unwrap()
                );
                let mut refreshed = saved.clone();
                refreshed.client_version = "refreshed".into();
                // Account order can change while the full primary/brand identity stays the same.
                refreshed.authuser = "2".into();
                Ok(refreshed)
            },
        )
        .unwrap();
        assert!(save_session);
        assert_eq!(checks.get(), 2);
    }

    #[test]
    fn refresh_rejects_other_primary_and_brand_accounts() {
        for (identity, delegated, other, other_delegated) in [
            ("synthetic-user||", None, "other-user||", None),
            (
                "brand||user",
                Some("brand"),
                "other-brand||user",
                Some("other-brand"),
            ),
            (
                "brand||user",
                Some("brand"),
                "brand||other-user",
                Some("brand"),
            ),
        ] {
            let mut stored = serde_json::to_value(sourced_session()).unwrap();
            stored["data_sync_id"] = json!(identity);
            stored["delegated_session_id"] = json!(delegated);
            let saved: Session = serde_json::from_value(stored.clone()).unwrap();
            let checks = std::cell::Cell::new(0);
            let result = restore_connection(
                saved,
                &Operation::default(),
                |_| {
                    checks.set(checks.get() + 1);
                    Err(auth::RejectedSession.into())
                },
                |_| {
                    stored["data_sync_id"] = json!(other);
                    stored["delegated_session_id"] = json!(other_delegated);
                    Ok(serde_json::from_value(stored).unwrap())
                },
            );
            assert!(
                result
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("different YouTube account")
            );
            assert_eq!(checks.get(), 1);
        }
    }

    #[test]
    fn failed_and_cancelled_refreshes_do_not_connect() {
        for cancel in [false, true] {
            let saved = sourced_session();
            let operation = Operation::default();
            let result = restore_connection(
                saved.clone(),
                &operation,
                |_| Err(auth::RejectedSession.into()),
                |_| {
                    if cancel {
                        operation.cancel();
                        return Ok(saved);
                    }
                    anyhow::bail!("Browser profile unavailable")
                },
            );
            assert!(result.is_err());
        }
        let saved = sourced_session();
        let checks = std::cell::Cell::new(0);
        let reads = std::cell::Cell::new(0);
        let result = restore_connection(
            saved.clone(),
            &Operation::default(),
            |_| {
                checks.set(checks.get() + 1);
                Err(auth::RejectedSession.into())
            },
            |_| {
                reads.set(reads.get() + 1);
                Ok(saved)
            },
        );
        assert!(result.is_err());
        assert_eq!(checks.get(), 2);
        assert_eq!(reads.get(), 1, "A rejected refresh must not loop");
    }

    #[test]
    fn transport_errors_and_legacy_sessions_do_not_guess_a_browser_profile() {
        let error = restore_connection(
            sourced_session(),
            &Operation::default(),
            |_| anyhow::bail!("Network unavailable"),
            |_| panic!("A transport error must not trigger a browser read"),
        )
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "Network unavailable");
        let error = restore_connection(
            synthetic_session(),
            &Operation::default(),
            |_| Err(auth::RejectedSession.into()),
            |_| panic!("An older session has no profile consent"),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("Reconnect once"));
    }

    #[test]
    fn queued_writes_require_the_exact_verified_session() {
        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        assert!(require_current_session(&shared, &expected).is_ok());
        // Even equal cookie bytes restored later represent a different connection.
        *shared.write().unwrap() = Some(Arc::new(synthetic_session()));
        assert!(require_current_session(&shared, &expected).is_err());
        *shared.write().unwrap() = None;
        assert!(require_current_session(&shared, &expected).is_err());
    }
    #[test]
    fn resolved_mutations_are_not_sent_after_sign_out_or_account_replacement() {
        for replacement in [None, Some(Arc::new(synthetic_session()))] {
            let shared = auth::shared(Some(synthetic_session()));
            let expected = shared.read().unwrap().clone().unwrap();
            let result = send_current_mutation(
                &shared,
                &expected,
                || {
                    *shared.write().unwrap() = replacement;
                    Ok((
                        "subscription/subscribe",
                        json!({"channelIds":["UCresolved"]}),
                    ))
                },
                |_, _| panic!("A revoked account must not send the resolved mutation"),
            );
            assert!(result.is_err());
        }

        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        send_current_mutation(
            &shared,
            &expected,
            || {
                Ok((
                    "subscription/subscribe",
                    json!({"channelIds":["UCresolved"]}),
                ))
            },
            |endpoint, body| {
                assert_eq!(endpoint, "subscription/subscribe");
                assert_eq!(body, json!({"channelIds":["UCresolved"]}));
                Ok(json!({"status":"STATUS_SUCCEEDED"}))
            },
        )
        .unwrap();
    }
    #[test]
    fn a_session_that_fails_its_account_check_is_rejected() {
        let catalog = Catalog::new().unwrap();
        let mut candidate = synthetic_session();
        // An invalid request header fails before any network connection is made.
        candidate.client_version = "invalid\nclient".into();
        assert!(Connection::verify(candidate, &catalog).is_err());
    }
    #[test]
    fn activation_requires_playback_success_and_preserves_the_previous_session_on_failure() {
        for previous in [None, Some(synthetic_session())] {
            let shared = auth::shared(previous);
            let previous = shared.read().unwrap().clone();
            let candidate = Connection {
                session: Arc::new(synthetic_session()),
                account: Account {
                    thumbnail: None,
                    name: "Candidate".into(),
                    handle: String::new(),
                },
            };
            let operation = Operation::default();
            assert!(
                candidate
                    .clone()
                    .activate(
                        &shared,
                        &operation,
                        Err("Player installation failed".into())
                    )
                    .is_err()
            );
            match previous {
                Some(previous) => assert!(require_current_session(&shared, &previous).is_ok()),
                None => assert!(shared.read().unwrap().is_none()),
            }
            assert!(require_current_session(&shared, &candidate.session).is_err());
            let activated = candidate.activate(&shared, &operation, Ok(())).unwrap();
            assert!(require_current_session(&shared, &activated.session).is_ok());
        }
    }
    #[test]
    fn cancelled_connection_cannot_publish_after_sign_out() {
        let shared = auth::shared(Some(synthetic_session()));
        let operation = Operation::default();
        let completion = operation.clone();
        let old_session = shared.read().unwrap().clone().unwrap();
        let candidate = Connection {
            session: Arc::new(synthetic_session()),
            account: Account {
                thumbnail: None,
                name: "Synthetic account".into(),
                handle: String::new(),
            },
        };
        operation.cancel();
        *shared.write().unwrap() = None;
        assert!(candidate.activate(&shared, &completion, Ok(())).is_err());
        assert!(shared.read().unwrap().is_none());
        assert!(!operation.matches(&completion));
        assert!(require_current_session(&shared, &old_session).is_err());
        let fresh = Operation::default();
        assert!(!fresh.matches(&completion));
        assert!(fresh.matches(&fresh.clone()));
    }
    #[test]
    fn revoked_persistence_is_cleared_even_after_a_partial_store_failure() {
        use std::cell::Cell;
        for store_succeeds in [true, false] {
            let shared = auth::shared(Some(synthetic_session()));
            let expected = shared.read().unwrap().clone().unwrap();
            let cleared = Cell::new(false);
            let result = persist_current_session(
                &shared,
                &expected,
                || {
                    *shared.write().unwrap() = None;
                    ensure!(store_succeeds, "Synthetic partial store failure");
                    Ok(())
                },
                || {
                    cleared.set(true);
                    Ok(())
                },
            );
            assert!(result.is_err());
            assert!(cleared.get());
        }
    }
    #[test]
    fn finishing_worker_drains_commands_after_the_event_receiver_closes() {
        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let (commands, events, worker) = start(shared.clone());
        drop(events);
        let operation = Operation::default();
        operation.cancel();
        for command in [
            Command::Restore(operation.clone()),
            Command::Connect(operation),
        ] {
            commands.send_blocking(command).unwrap();
        }
        worker.finish().unwrap();
        assert!(commands.is_closed());
        assert!(commands.is_empty());
        assert!(require_current_session(&shared, &expected).is_ok());
    }
    #[test]
    fn finishing_worker_abandons_a_cancelled_keychain_read_but_not_queued_persistence() {
        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let (commands, pending) = async_channel::bounded(2);
        let (reading, read_started) = std::sync::mpsc::channel();
        let (saved, save_finished) = std::sync::mpsc::channel();
        // A Keychain prompt that nobody answers.
        let (_unanswered, prompt) = std::sync::mpsc::channel::<()>();
        let worker = Worker {
            commands: commands.clone(),
            thread: thread::spawn(move || {
                let Ok(Command::Restore(operation)) = pending.recv_blocking() else {
                    panic!("expected a restore")
                };
                let read = auth::until_cancelled(&operation, move || {
                    reading.send(()).unwrap();
                    prompt.recv()
                });
                assert!(read.is_err());
                while let Ok(command) = pending.recv_blocking() {
                    let Command::Persist(session) = command else {
                        panic!("expected persistence")
                    };
                    persist_current_session(
                        &shared,
                        &session,
                        || {
                            saved.send(()).unwrap();
                            Ok(())
                        },
                        || anyhow::bail!("The current session must not be cleared"),
                    )?;
                }
                Ok(())
            }),
        };
        let restore = Operation::default();
        commands
            .send_blocking(Command::Restore(restore.clone()))
            .unwrap();
        commands.send_blocking(Command::Persist(expected)).unwrap();
        read_started
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        thread::spawn(move || done.send(worker.finish()));
        // Until the read is cancelled, quitting still waits for it.
        assert!(
            finished
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err()
        );
        restore.cancel();
        finished
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert!(save_finished.try_recv().is_ok());
    }
    #[test]
    fn sign_out_waits_for_playback_cleanup_and_preserves_failures() {
        for result in [Ok(()), Err("Synthetic player cleanup failure".to_owned())] {
            let expected = result.clone();
            let (reply, response) = async_channel::bounded(1);
            let (removed, removal) = std::sync::mpsc::channel();
            let worker = thread::spawn(move || {
                finish_disconnect(Ok(Some(response)), || {
                    removed.send(()).unwrap();
                    Ok(())
                })
            });
            removal
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap();
            assert!(!worker.is_finished());
            reply.send_blocking(result).unwrap();
            assert_eq!(worker.join().unwrap(), expected);
        }
        let (reply, response) = async_channel::bounded(1);
        drop(reply);
        let error = finish_disconnect(Ok(Some(response)), || {
            anyhow::bail!("Synthetic keyring failure")
        })
        .unwrap_err();
        assert!(error.contains("Synthetic keyring failure"));
        assert!(error.contains("player stopped"));

        let removed = std::cell::Cell::new(false);
        let error = finish_disconnect(Err("Player unavailable".into()), || {
            removed.set(true);
            Ok(())
        })
        .unwrap_err();
        assert!(removed.get());
        assert_eq!(error, "Player unavailable");
        assert!(finish_disconnect(Ok(None), || Ok(())).is_ok());
    }
    #[test]
    fn failed_or_missing_acknowledgements_are_not_success() {
        assert!(confirm_mutation("feedback", &json!({}), None).is_err());
    }

    #[test]
    fn slow_playback_telemetry_does_not_block_interactive_rate_song() {
        #[derive(Clone)]
        struct SlowTelemetryBackend {
            playback_started: mpsc::Sender<()>,
            playback_release: Arc<Mutex<mpsc::Receiver<()>>>,
            watchtime_reported: mpsc::Sender<u64>,
        }

        impl AccountBackend for SlowTelemetryBackend {
            fn catalog(&self) -> Result<Catalog> {
                Catalog::new()
            }

            fn submit_mutation(
                &self,
                expected: &Arc<Session>,
                _mutation: &Mutation,
                shared: &SharedSession,
            ) -> Result<MutationOutcome> {
                require_current_session(shared, expected)?;
                Ok(MutationOutcome::Ready(Effect::Changed))
            }

            fn report_playback(
                &self,
                expected: &Arc<Session>,
                video_id: &str,
                shared: &SharedSession,
            ) -> Result<crate::history::PlaybackTracking> {
                require_current_session(shared, expected)?;
                let _ = self.playback_started.send(());
                let _ = self
                    .playback_release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
                require_current_session(shared, expected)?;
                Ok(crate::history::PlaybackTracking::synthetic(
                    video_id,
                    Some(42.5),
                ))
            }

            fn report_watchtime(
                &self,
                expected: &Arc<Session>,
                _tracking: &crate::history::PlaybackTracking,
                report: &crate::history::Watchtime,
                shared: &SharedSession,
            ) -> Result<()> {
                require_current_session(shared, expected)?;
                let _ = self.watchtime_reported.send(report.playback_id);
                Ok(())
            }
        }

        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (watchtime_tx, watchtime_rx) = mpsc::channel();
        let backend = SlowTelemetryBackend {
            playback_started: started_tx,
            playback_release: Arc::new(Mutex::new(release_rx)),
            watchtime_reported: watchtime_tx,
        };
        let (commands, events, worker) = start_with_backend(shared.clone(), None, backend);

        commands
            .send_blocking(Command::ReportPlayback {
                session: expected.clone(),
                video_id: "abcdefghijk".into(),
                playback_id: 7,
            })
            .unwrap();
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("telemetry worker must start ReportPlayback");

        // Enqueue watchtime behind the blocked ReportPlayback so FIFO ordering is verified too.
        commands
            .send_blocking(Command::ReportWatchtime {
                session: expected.clone(),
                report: crate::history::Watchtime {
                    playback_id: 7,
                    video_id: "abcdefghijk".into(),
                    intervals: vec![crate::listening::Interval {
                        start: 0.,
                        end: 10.,
                    }],
                    position: 10.,
                    final_report: false,
                },
            })
            .unwrap();

        let track: Track = serde_json::from_value(json!({
            "id": "abcdefghijk", "title": "Song", "artist": "Artist"
        }))
        .unwrap();
        let started = Instant::now();
        commands
            .send_blocking(Command::Apply {
                session: expected.clone(),
                mutation: Box::new(Mutation::RateSong {
                    track,
                    rating: Rating::Like,
                }),
            })
            .unwrap();

        let event = events
            .recv_blocking()
            .expect("RateSong must complete while ReportPlayback is still blocked");
        let rate_elapsed = started.elapsed();
        assert!(
            matches!(
                event,
                Event::Applied {
                    result: Ok(Effect::Changed),
                    ..
                }
            ),
            "interactive RateSong must overtake blocked playback telemetry"
        );
        assert!(
            rate_elapsed < Duration::from_millis(200),
            "RateSong should complete immediately behind blocked telemetry (took {rate_elapsed:?})"
        );

        // Now unblock ReportPlayback and verify ReportWatchtime runs right after it in order.
        release_tx.send(()).unwrap();
        let first = events.recv_blocking().unwrap();
        assert!(matches!(
            first,
            Event::PlaybackReported {
                result: Ok(()),
                watchtime: false,
                resume_seconds: Some(s),
                ..
            } if (s - 42.5).abs() < 1e-6
        ));
        let second = events.recv_blocking().unwrap();
        assert!(matches!(
            second,
            Event::PlaybackReported {
                result: Ok(()),
                watchtime: true,
                ..
            }
        ));
        assert_eq!(
            watchtime_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            7
        );

        // A report that gets no answer must not hold up quitting.
        commands
            .send_blocking(Command::ReportPlayback {
                session: expected,
                video_id: "abcdefghijk".into(),
                playback_id: 8,
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let quitting = std::time::Instant::now();
        worker.finish().unwrap();
        assert!(quitting.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn playlist_readback_polling_does_not_block_mutations_or_disconnect() {
        #[derive(Clone)]
        struct SlowReadbackBackend {
            readback_started: mpsc::Sender<()>,
        }

        impl AccountBackend for SlowReadbackBackend {
            fn catalog(&self) -> Result<Catalog> {
                Catalog::new()
            }

            fn submit_mutation(
                &self,
                expected: &Arc<Session>,
                mutation: &Mutation,
                shared: &SharedSession,
            ) -> Result<MutationOutcome> {
                require_current_session(shared, expected)?;
                match mutation {
                    Mutation::CreatePlaylist { .. } => Ok(MutationOutcome::WaitForPlaylist {
                        id: "PLcreated".into(),
                    }),
                    _ => Ok(MutationOutcome::Ready(Effect::Changed)),
                }
            }

            fn finish_playlist_readback(
                &self,
                expected: &Arc<Session>,
                _id: &str,
                _mutation: &Mutation,
                shared: &SharedSession,
                wake: &ReadbackWake,
            ) -> Result<Effect> {
                let (generation, _) = wake.snapshot();
                let _ = self.readback_started.send(());
                let _ = wake.sleep(Duration::from_secs(5), generation);
                require_current_session(shared, expected)?;
                anyhow::bail!("readback should have been cancelled by disconnect")
            }

            fn disconnect(
                &self,
                _playback: Result<Option<async_channel::Receiver<Result<(), String>>>, String>,
            ) -> Result<(), String> {
                Ok(())
            }
        }

        let shared = auth::shared(Some(synthetic_session()));
        let expected = shared.read().unwrap().clone().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (commands, events, worker) = start_with_backend(
            shared.clone(),
            None,
            SlowReadbackBackend {
                readback_started: started_tx,
            },
        );

        commands
            .send_blocking(Command::Apply {
                session: expected.clone(),
                mutation: Box::new(Mutation::CreatePlaylist {
                    title: "New playlist".into(),
                    description: String::new(),
                    privacy: Privacy::Private,
                    initial_video_ids: Vec::new(),
                }),
            })
            .unwrap();
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("playlist readback worker must start polling");

        let track: Track = serde_json::from_value(json!({
            "id": "abcdefghijk", "title": "Song", "artist": "Artist"
        }))
        .unwrap();
        commands
            .send_blocking(Command::Apply {
                session: expected.clone(),
                mutation: Box::new(Mutation::RateSong {
                    track,
                    rating: Rating::Like,
                }),
            })
            .unwrap();
        let applied = events.recv_blocking().unwrap();
        assert!(matches!(
            applied,
            Event::Applied {
                mutation,
                result: Ok(Effect::Changed),
                ..
            } if matches!(&*mutation, Mutation::RateSong { .. })
        ));

        let disconnect_op = Operation::default();
        let disconnect_started = Instant::now();
        commands
            .send_blocking(Command::Disconnect {
                operation: disconnect_op.clone(),
                playback: Ok(None),
            })
            .unwrap();

        let mut saw_disconnected = false;
        let mut saw_cancelled_readback = false;
        for _ in 0..2 {
            match events.recv_blocking().unwrap() {
                Event::Disconnected { operation, result } => {
                    assert!(operation.matches(&disconnect_op));
                    assert!(result.is_ok());
                    saw_disconnected = true;
                }
                Event::Applied {
                    mutation,
                    result: Err(error),
                    ..
                } if matches!(&*mutation, Mutation::CreatePlaylist { .. }) => {
                    assert!(error.contains("account changed"));
                    saw_cancelled_readback = true;
                }
                _ => panic!("unexpected event"),
            }
        }
        assert!(saw_disconnected);
        assert!(saw_cancelled_readback);
        assert!(
            disconnect_started.elapsed() < Duration::from_secs(1),
            "Disconnect must wake and abort playlist readback immediately"
        );
        worker.finish().unwrap();
    }

    #[test]
    fn prefetched_session_is_consumed_by_matching_restore_and_cancelled_on_drop() {
        let drop_op = Operation::default();
        let (_tx, rx) = mpsc::channel();
        let prefetch = SessionPrefetch::new(drop_op.clone(), rx);
        assert!(!drop_op.is_cancelled());
        drop(prefetch);
        assert!(
            drop_op.is_cancelled(),
            "dropping an unconsumed SessionPrefetch must cancel its load"
        );

        let shared = auth::shared(None);
        let operation = Operation::default();
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(None)).unwrap();
        let prefetch = SessionPrefetch::new(operation.clone(), rx);
        let (commands, events, worker) = start_with_prefetch(shared, Some(prefetch));
        commands
            .send_blocking(Command::Restore(operation.clone()))
            .unwrap();
        let event = events.recv_blocking().unwrap();
        if auth::ACCOUNT_LOGIN_ENABLED {
            assert!(matches!(
                event,
                Event::Connected {
                    operation: returned,
                    result: Ok(None),
                    save_session: false,
                } if returned.matches(&operation)
            ));
            assert!(!operation.is_cancelled());
        } else {
            assert!(matches!(
                event,
                Event::Connected {
                    operation: returned,
                    result: Err(_),
                    save_session: false,
                } if returned.matches(&operation)
            ));
        }
        worker.finish().unwrap();
    }
}
