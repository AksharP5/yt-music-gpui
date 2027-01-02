//! Windows System Media Transport Controls (SMTC): publishes the playing track,
//! its cover, playback status, capabilities, and timeline to the Windows media
//! flyout and lock screen, and receives media key commands through a hidden
//! window that stays alive while the app plays from the notification area.

use super::{Event, PlaybackStatus, State};

#[cfg(windows)]
pub(super) use platform::serve;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SmtcButton {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Capabilities {
    enabled: bool,
    play: bool,
    pause: bool,
    stop: bool,
    next: bool,
    previous: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayInfo {
    title: String,
    artist: String,
    album: String,
    thumbnail_url: Option<String>,
}

/// WinRT `Windows.Foundation.TimeSpan` values in 100-nanosecond ticks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Timeline {
    start_ticks: i64,
    end_ticks: i64,
    min_seek_ticks: i64,
    max_seek_ticks: i64,
    position_ticks: i64,
}

const TICKS_PER_MICROSECOND: i64 = 10;
const TICKS_PER_SECOND: f64 = 10_000_000.;

fn capabilities(state: &State) -> Capabilities {
    let stop = state.playback != PlaybackStatus::Stopped || state.can_pause;
    let enabled = state.metadata.is_some()
        || state.playback != PlaybackStatus::Stopped
        || state.can_play
        || state.can_pause;
    Capabilities {
        enabled,
        play: state.can_play,
        pause: state.can_pause,
        stop,
        next: state.can_go_next,
        previous: state.can_go_previous,
    }
}

fn thumbnail_url(url: Option<&str>) -> Option<String> {
    let url = url?.trim();
    url.strip_prefix("https://")
        .filter(|rest| !rest.is_empty())
        .map(|_| url.to_owned())
}

fn display_info(state: &State) -> Option<DisplayInfo> {
    state.metadata.as_ref().map(|track| DisplayInfo {
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: track.album.clone().unwrap_or_default(),
        thumbnail_url: thumbnail_url(track.art_url.as_deref()),
    })
}

fn effective_rate(state: &State) -> f64 {
    if state.advancing && state.playback == PlaybackStatus::Playing {
        f64::from(state.rate)
    } else {
        0.0
    }
}

fn timeline(state: &State, position_us: i64) -> Option<Timeline> {
    let length_us = state.metadata.as_ref()?.length.filter(|&len| len > 0)?;
    let end_ticks = length_us.saturating_mul(TICKS_PER_MICROSECOND);
    let position_ticks = position_us
        .clamp(0, length_us)
        .saturating_mul(TICKS_PER_MICROSECOND);
    let max_seek_ticks = if state.can_seek { end_ticks } else { 0 };
    Some(Timeline {
        start_ticks: 0,
        end_ticks,
        min_seek_ticks: 0,
        max_seek_ticks,
        position_ticks,
    })
}

fn button_event(state: &State, button: SmtcButton) -> Option<Event> {
    match button {
        SmtcButton::Play => state.can_play.then_some(Event::Play),
        SmtcButton::Pause => state.can_pause.then_some(Event::Pause),
        SmtcButton::Stop => {
            (state.playback != PlaybackStatus::Stopped || state.can_pause).then_some(Event::Stop)
        }
        SmtcButton::Next => state.can_go_next.then_some(Event::Next),
        SmtcButton::Previous => state.can_go_previous.then_some(Event::Previous),
    }
}

fn position_change_event(state: &State, requested_ticks: i64) -> Option<Event> {
    if !state.can_seek || requested_ticks < 0 {
        return None;
    }
    let length_us = state.metadata.as_ref()?.length;
    let requested_us = requested_ticks / TICKS_PER_MICROSECOND;
    if length_us.is_some_and(|length| requested_us > length) {
        return None;
    }
    Some(Event::SetPosition {
        track_id: state.track_id?,
        seconds: requested_ticks as f64 / TICKS_PER_SECOND,
    })
}

/// A track's cover, downloaded for the URL it was asked for.
type Artwork = (String, Option<Vec<u8>>);

/// Pulls the latest requested cover URL, discarding superseded skips and cancelled requests.
fn next_artwork_url(requests: &std::sync::mpsc::Receiver<Option<String>>) -> Option<String> {
    while let Ok(first) = requests.recv() {
        if let Some(url) = requests.try_iter().last().unwrap_or(first) {
            return Some(url);
        }
    }
    None
}

/// Lazily spawns one background worker that coalesces rapid cover downloads so
/// skipping through tracks never spawns unbounded threads or fetches stale art.
struct ArtworkWorker {
    requests: Option<std::sync::mpsc::Sender<Option<String>>>,
}

impl ArtworkWorker {
    fn new() -> Self {
        Self { requests: None }
    }

    fn request(
        &mut self,
        url: String,
        fetch: impl Fn(&str) -> Option<Vec<u8>> + Send + 'static,
        deliver: impl Fn(Artwork) + Send + 'static,
    ) {
        if let Some(sender) = &self.requests
            && sender.send(Some(url.clone())).is_ok()
        {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("media-artwork".into())
            .spawn(move || {
                while let Some(next_url) = next_artwork_url(&rx) {
                    let bytes = fetch(&next_url);
                    deliver((next_url, bytes));
                }
            })
            .is_ok()
        {
            let _ = tx.send(Some(url));
            self.requests = Some(tx);
        }
    }

    fn cancel(&self) {
        if let Some(sender) = &self.requests {
            let _ = sender.send(None);
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{
        Artwork, ArtworkWorker, Capabilities, DisplayInfo, SmtcButton, button_event, capabilities,
        display_info, effective_rate, position_change_event, timeline,
    };
    use crate::{
        media_controls::{Event, PlaybackStatus, Published},
        os::{AsWaitable, Waker},
    };
    use anyhow::{Context, Result};
    use std::{
        io,
        os::windows::io::AsRawHandle,
        ptr::{null, null_mut},
        sync::{
            Arc, Mutex, PoisonError,
            mpsc::{self, TryRecvError},
        },
        time::Instant,
    };
    use windows::{
        Foundation::{TimeSpan, TypedEventHandler},
        Media::{
            MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
            SystemMediaTransportControls, SystemMediaTransportControlsButton,
            SystemMediaTransportControlsButtonPressedEventArgs,
            SystemMediaTransportControlsTimelineProperties,
        },
        Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference},
        Win32::{
            Foundation::{HWND as WinRtHwnd, RPC_E_CHANGED_MODE},
            System::WinRT::{
                ISystemMediaTransportControlsInterop, RO_INIT_SINGLETHREADED, RoInitialize,
                RoUninitialize,
            },
        },
        core::{HSTRING, Ref, factory},
    };
    use windows_sys::{
        Win32::{
            Foundation::{
                ERROR_CLASS_ALREADY_EXISTS, FALSE, GetLastError, HWND, LPARAM, LRESULT,
                WAIT_FAILED, WPARAM,
            },
            System::{LibraryLoader::GetModuleHandleW, Threading::INFINITE},
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
                GetWindowLongPtrW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
                PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassW, SetWindowLongPtrW,
                TranslateMessage, WM_CLOSE, WM_QUIT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
            },
        },
        core::PCWSTR,
        w,
    };

    const WINDOW_CLASS: PCWSTR = w!("yt-music-gpui::MediaControls");
    const WINDOW_TITLE: PCWSTR = w!("YouTube Music");
    const ARTWORK_SIDE: u32 = 512;

    struct WinRtGuard {
        uninitialize: bool,
    }

    impl WinRtGuard {
        fn init_sta() -> Result<Self> {
            match unsafe { RoInitialize(RO_INIT_SINGLETHREADED) } {
                Ok(()) => Ok(Self { uninitialize: true }),
                Err(error) if error.code() == RPC_E_CHANGED_MODE => Ok(Self {
                    uninitialize: false,
                }),
                Err(error) => Err(error).context("Could not initialize the Windows Runtime"),
            }
        }
    }

    impl Drop for WinRtGuard {
        fn drop(&mut self) {
            if self.uninitialize {
                unsafe { RoUninitialize() };
            }
        }
    }

    /// Destroyed before its `events`, which its window procedure reads.
    struct HiddenWindow {
        hwnd: HWND,
        events: Box<async_channel::Sender<Event>>,
    }

    /// Once the app's window has closed, taskkill closes this one, the app's only titled
    /// window left. Destroying it would silence SMTC while the player kept playing, so a
    /// close quits the app instead.
    unsafe extern "system" fn procedure(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message != WM_CLOSE {
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
        let events = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) }
            as *const async_channel::Sender<Event>;
        if let Some(events) = unsafe { events.as_ref() } {
            let _ = events.try_send(Event::Quit);
        }
        0
    }

    impl HiddenWindow {
        fn create(events: async_channel::Sender<Event>) -> io::Result<Self> {
            let module = unsafe { GetModuleHandleW(null()) };
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: module,
                lpszClassName: WINDOW_CLASS,
                ..Default::default()
            };
            if unsafe { RegisterClassW(&class) } == 0
                && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
            {
                return Err(io::Error::last_os_error());
            }
            // Hidden top-level tool window: SMTC interop attaches reliably to
            // top-level windows without appearing in the taskbar or Alt-Tab,
            // and outlives the GPUI window during background tray playback.
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    WINDOW_CLASS,
                    WINDOW_TITLE,
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    module,
                    null(),
                )
            };
            if hwnd.is_null() {
                return Err(io::Error::last_os_error());
            }
            let window = Self {
                hwnd,
                events: Box::new(events),
            };
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *window.events) as isize) };
            Ok(window)
        }
    }

    impl Drop for HiddenWindow {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.hwnd) };
        }
    }

    struct SmtcSession {
        controls: SystemMediaTransportControls,
        button_token: i64,
        position_token: Option<i64>,
        last_capabilities: Option<Capabilities>,
        last_status: Option<PlaybackStatus>,
        last_display: Option<Option<DisplayInfo>>,
        last_rate: Option<f64>,
        /// The address of the cover shown or on its way.
        cover: Option<String>,
        artwork: mpsc::Sender<Artwork>,
        artwork_worker: ArtworkWorker,
        waker: Arc<Waker>,
    }

    impl SmtcSession {
        fn attach(
            hwnd: HWND,
            published: Arc<Mutex<Published>>,
            events: async_channel::Sender<Event>,
            artwork: mpsc::Sender<Artwork>,
            waker: Arc<Waker>,
        ) -> Result<Self> {
            let interop: ISystemMediaTransportControlsInterop =
                factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()
                    .context("Could not get the Windows SMTC interop factory")?;
            let controls: SystemMediaTransportControls =
                unsafe { interop.GetForWindow(WinRtHwnd(hwnd)) }
                    .context("Could not bind Windows SMTC to the media window")?;

            let button_published = published.clone();
            let button_events = events.clone();
            let button_handler = TypedEventHandler::<
                SystemMediaTransportControls,
                SystemMediaTransportControlsButtonPressedEventArgs,
            >::new(
                move |_: Ref<'_, SystemMediaTransportControls>,
                      args: Ref<'_, SystemMediaTransportControlsButtonPressedEventArgs>| {
                    let Some(args) = args.as_ref() else {
                        return Ok(());
                    };
                    let button = match args.Button()? {
                        SystemMediaTransportControlsButton::Play => SmtcButton::Play,
                        SystemMediaTransportControlsButton::Pause => SmtcButton::Pause,
                        SystemMediaTransportControlsButton::Stop => SmtcButton::Stop,
                        SystemMediaTransportControlsButton::Next => SmtcButton::Next,
                        SystemMediaTransportControlsButton::Previous => SmtcButton::Previous,
                        _ => return Ok(()),
                    };
                    let event = {
                        let published = button_published
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        button_event(&published.state, button)
                    };
                    if let Some(event) = event {
                        let _ = button_events.try_send(event);
                    }
                    Ok(())
                },
            );
            let button_token = controls
                .ButtonPressed(&button_handler)
                .context("Could not register the Windows SMTC button handler")?;

            let position_handler = TypedEventHandler::<
                SystemMediaTransportControls,
                PlaybackPositionChangeRequestedEventArgs,
            >::new(
                move |_: Ref<'_, SystemMediaTransportControls>,
                      args: Ref<'_, PlaybackPositionChangeRequestedEventArgs>| {
                    let Some(args) = args.as_ref() else {
                        return Ok(());
                    };
                    let requested = args.RequestedPlaybackPosition()?.Duration;
                    let event = {
                        let published = published.lock().unwrap_or_else(PoisonError::into_inner);
                        position_change_event(&published.state, requested)
                    };
                    if let Some(event) = event {
                        let _ = events.try_send(event);
                    }
                    Ok(())
                },
            );
            // Timeline seeking requires ISystemMediaTransportControls2; keep
            // transport controls working even if the host rejects it.
            let position_token = controls
                .PlaybackPositionChangeRequested(&position_handler)
                .ok();

            Ok(Self {
                controls,
                button_token,
                position_token,
                last_capabilities: None,
                last_status: None,
                last_display: None,
                last_rate: None,
                cover: None,
                artwork,
                artwork_worker: ArtworkWorker::new(),
                waker,
            })
        }

        fn apply(&mut self, published: &Mutex<Published>) -> Result<()> {
            let (state, position_us) = {
                let mut published = published.lock().unwrap_or_else(PoisonError::into_inner);
                published.seeked = None;
                (
                    published.state.clone(),
                    published.position_at(Instant::now()),
                )
            };

            let caps = capabilities(&state);
            if self.last_capabilities != Some(caps) {
                self.controls.SetIsEnabled(caps.enabled)?;
                self.controls.SetIsPlayEnabled(caps.play)?;
                self.controls.SetIsPauseEnabled(caps.pause)?;
                self.controls.SetIsStopEnabled(caps.stop)?;
                self.controls.SetIsNextEnabled(caps.next)?;
                self.controls.SetIsPreviousEnabled(caps.previous)?;
                self.last_capabilities = Some(caps);
            }

            if self.last_status != Some(state.playback) {
                let status = match state.playback {
                    PlaybackStatus::Playing => MediaPlaybackStatus::Playing,
                    PlaybackStatus::Paused => MediaPlaybackStatus::Paused,
                    PlaybackStatus::Stopped => MediaPlaybackStatus::Stopped,
                };
                self.controls.SetPlaybackStatus(status)?;
                self.last_status = Some(state.playback);
            }

            let rate = effective_rate(&state);
            if self.last_rate != Some(rate) {
                let _ = self.controls.SetPlaybackRate(rate);
                self.last_rate = Some(rate);
            }

            let display = display_info(&state);
            if self.last_display.as_ref() != Some(&display) {
                let updater = self.controls.DisplayUpdater()?;
                match &display {
                    None => {
                        self.cover = None;
                        self.artwork_worker.cancel();
                        updater.ClearAll()?;
                        updater.Update()?;
                    }
                    Some(info) => {
                        updater.SetType(MediaPlaybackType::Music)?;
                        let music = updater.MusicProperties()?;
                        music.SetTitle(&HSTRING::from(&info.title))?;
                        music.SetArtist(&HSTRING::from(&info.artist))?;
                        music.SetAlbumTitle(&HSTRING::from(&info.album))?;
                        if self.cover != info.thumbnail_url {
                            self.cover.clone_from(&info.thumbnail_url);
                            let _ = updater.SetThumbnail(None::<&RandomAccessStreamReference>);
                            if let Some(url) = &info.thumbnail_url {
                                self.download_artwork(url.clone());
                            } else {
                                self.artwork_worker.cancel();
                            }
                        }
                        updater.Update()?;
                    }
                }
                self.last_display = Some(display);
            }

            if let Ok(props) = SystemMediaTransportControlsTimelineProperties::new() {
                // Windows keeps the last timeline, so a track of unknown length needs an empty one.
                let tl = timeline(&state, position_us).unwrap_or_default();
                let _ = props.SetStartTime(TimeSpan {
                    Duration: tl.start_ticks,
                });
                let _ = props.SetEndTime(TimeSpan {
                    Duration: tl.end_ticks,
                });
                let _ = props.SetMinSeekTime(TimeSpan {
                    Duration: tl.min_seek_ticks,
                });
                let _ = props.SetMaxSeekTime(TimeSpan {
                    Duration: tl.max_seek_ticks,
                });
                let _ = props.SetPosition(TimeSpan {
                    Duration: tl.position_ticks,
                });
                let _ = self.controls.UpdateTimelineProperties(&props);
            }

            Ok(())
        }

        /// Windows shows no cover from a web address, so it is downloaded and
        /// handed over as bytes once it arrives.
        fn download_artwork(&mut self, url: String) {
            let (artwork, waker) = (self.artwork.clone(), self.waker.clone());
            self.artwork_worker.request(
                url,
                |url| crate::artwork::download_square(url, ARTWORK_SIDE).ok(),
                move |result| {
                    let _ = artwork.send(result);
                    waker.wake();
                },
            );
        }

        /// Shows the cover if its track is still the one published. After a failed download the
        /// next track asks for it again, as songs of an album share one.
        fn show_artwork(&mut self, (url, bytes): Artwork) -> Result<()> {
            if self.cover.as_ref() != Some(&url) {
                return Ok(());
            }
            let Some(bytes) = bytes else {
                self.cover = None;
                return Ok(());
            };
            let stream = InMemoryRandomAccessStream::new()?;
            let writer = DataWriter::CreateDataWriter(&stream)?;
            writer.WriteBytes(&bytes)?;
            writer.StoreAsync()?.join()?;
            writer.DetachStream()?;
            stream.Seek(0)?;
            let updater = self.controls.DisplayUpdater()?;
            updater.SetThumbnail(&RandomAccessStreamReference::CreateFromStream(&stream)?)?;
            updater.Update()?;
            Ok(())
        }
    }

    impl Drop for SmtcSession {
        fn drop(&mut self) {
            let _ = self.controls.RemoveButtonPressed(self.button_token);
            if let Some(token) = self.position_token {
                let _ = self.controls.RemovePlaybackPositionChangeRequested(token);
            }
            let _ = self.controls.SetIsEnabled(false);
            if let Ok(updater) = self.controls.DisplayUpdater() {
                let _ = updater.ClearAll();
                let _ = updater.Update();
            }
        }
    }

    fn pump_messages() -> bool {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != FALSE {
            if message.message == WM_QUIT {
                return false;
            }
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        true
    }

    /// Serves Windows SMTC until the app drops its `MediaControls`.
    pub(in crate::media_controls) fn serve(
        published: Arc<Mutex<Published>>,
        events: async_channel::Sender<Event>,
        updates: mpsc::Receiver<()>,
        waker: Arc<Waker>,
    ) -> Result<()> {
        // Drop order is strict: SMTC detaches before the hidden window is
        // destroyed, and both finish before RoUninitialize tears down the STA.
        let _winrt = WinRtGuard::init_sta()?;
        let window = HiddenWindow::create(events.clone())
            .context("Could not create the Windows SMTC message window")?;
        let (artwork, downloaded) = mpsc::channel();
        let mut session = SmtcSession::attach(
            window.hwnd,
            published.clone(),
            events,
            artwork,
            waker.clone(),
        )?;
        session.apply(&published)?;

        loop {
            if !pump_messages() {
                break;
            }
            let _ = waker.drain();
            let mut should_update = false;
            let mut disconnected = false;
            loop {
                match updates.try_recv() {
                    Ok(()) => should_update = true,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if disconnected {
                break;
            }
            if should_update {
                session.apply(&published)?;
            }
            for artwork in downloaded.try_iter() {
                // A cover Windows refuses leaves the track without one.
                let _ = session.show_artwork(artwork);
            }
            if !pump_messages() {
                break;
            }
            let handle = waker.as_waitable().as_raw_handle();
            let wait = unsafe {
                MsgWaitForMultipleObjectsEx(1, &handle, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            };
            if wait == WAIT_FAILED {
                return Err(io::Error::last_os_error()).context("Windows SMTC message loop failed");
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, SendMessageW};

        #[test]
        fn closing_the_media_window_quits_instead_of_silencing_smtc() {
            let (events, received) = async_channel::unbounded();
            let window = HiddenWindow::create(events).unwrap();
            unsafe { SendMessageW(window.hwnd, WM_CLOSE, 0, 0) };
            assert_eq!(received.try_recv(), Ok(Event::Quit));
            assert_ne!(unsafe { IsWindow(window.hwnd) }, FALSE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_controls::tests::playing;

    #[test]
    fn capabilities_reflect_transport_state_and_disable_when_empty() {
        assert_eq!(
            capabilities(&State::default()),
            Capabilities {
                enabled: false,
                play: false,
                pause: false,
                stop: false,
                next: false,
                previous: false,
            }
        );

        let state = playing();
        assert_eq!(
            capabilities(&state),
            Capabilities {
                enabled: true,
                play: true,
                pause: true,
                stop: true,
                next: true,
                previous: true,
            }
        );

        let stopped_with_track = State {
            playback: PlaybackStatus::Stopped,
            can_pause: false,
            can_go_next: false,
            ..state
        };
        assert_eq!(
            capabilities(&stopped_with_track),
            Capabilities {
                enabled: true,
                play: true,
                pause: false,
                stop: false,
                next: false,
                previous: true,
            }
        );
    }

    #[test]
    fn display_info_maps_fields_and_restricts_thumbnails_to_https() {
        assert_eq!(display_info(&State::default()), None);

        let mut state = playing();
        let meta = state.metadata.as_mut().unwrap();
        meta.art_url = Some("https://lh3.googleusercontent.com/cover=w512".into());
        assert_eq!(
            display_info(&state),
            Some(DisplayInfo {
                title: "Song".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                thumbnail_url: Some("https://lh3.googleusercontent.com/cover=w512".into()),
            })
        );

        state.metadata.as_mut().unwrap().album = None;
        for rejected in [
            "http://example.com/cover.jpg",
            "file:///C:/secret.png",
            "https://",
            "",
        ] {
            state.metadata.as_mut().unwrap().art_url = Some(rejected.into());
            let info = display_info(&state).unwrap();
            assert_eq!(info.album, "");
            assert_eq!(info.thumbnail_url, None, "must reject {rejected:?}");
        }
    }

    #[test]
    fn button_events_respect_published_capabilities() {
        let state = playing();
        for (button, expected) in [
            (SmtcButton::Play, Some(Event::Play)),
            (SmtcButton::Pause, Some(Event::Pause)),
            (SmtcButton::Stop, Some(Event::Stop)),
            (SmtcButton::Next, Some(Event::Next)),
            (SmtcButton::Previous, Some(Event::Previous)),
        ] {
            assert_eq!(button_event(&state, button), expected);
        }

        let idle = State::default();
        for button in [
            SmtcButton::Play,
            SmtcButton::Pause,
            SmtcButton::Stop,
            SmtcButton::Next,
            SmtcButton::Previous,
        ] {
            assert_eq!(button_event(&idle, button), None);
        }
    }

    #[test]
    fn effective_rate_halts_timeline_extrapolation_when_not_advancing_or_not_playing() {
        use crate::player::PlaybackSpeed;

        let mut state = playing();
        assert_eq!(effective_rate(&state), 1.0);

        state.rate = PlaybackSpeed::try_from(1.5).unwrap();
        assert_eq!(effective_rate(&state), 1.5);

        // Buffering or loading while status is Playing must publish 0.0 so Windows
        // does not extrapolate the media timeline forward.
        state.advancing = false;
        assert_eq!(effective_rate(&state), 0.0);

        for status in [PlaybackStatus::Paused, PlaybackStatus::Stopped] {
            state.playback = status;
            state.advancing = false;
            assert_eq!(effective_rate(&state), 0.0);
            state.advancing = true;
            assert_eq!(effective_rate(&state), 0.0);
        }
    }

    #[test]
    fn timeline_and_seek_requests_convert_between_microseconds_and_winrt_ticks() {
        let mut state = playing();
        assert_eq!(
            timeline(&state, 10_000_000),
            Some(Timeline {
                start_ticks: 0,
                end_ticks: 600_000_000,
                min_seek_ticks: 0,
                max_seek_ticks: 600_000_000,
                position_ticks: 100_000_000,
            })
        );
        // Clamp out-of-range positions cleanly to the track bounds.
        assert_eq!(
            timeline(&state, 90_000_000).unwrap().position_ticks,
            600_000_000
        );
        assert_eq!(timeline(&state, -5).unwrap().position_ticks, 0);

        assert_eq!(
            position_change_event(&state, 255_000_000),
            Some(Event::SetPosition {
                track_id: 7,
                seconds: 25.5,
            })
        );
        assert_eq!(position_change_event(&state, -1), None);
        assert_eq!(position_change_event(&state, 600_000_010), None);

        state.can_seek = false;
        assert_eq!(timeline(&state, 10_000_000).unwrap().max_seek_ticks, 0);
        assert_eq!(position_change_event(&state, 100_000_000), None);
    }

    #[test]
    fn artwork_worker_coalesces_rapid_skips_cancels_queued_work_and_exits_on_drop() {
        use std::{
            sync::{Arc, Mutex, mpsc},
            time::Duration,
        };

        let timeout = Duration::from_secs(5);
        let (started_tx, started_rx) = mpsc::channel::<String>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let (delivered_tx, delivered_rx) = mpsc::channel::<Artwork>();
        let fetched = Arc::new(Mutex::new(Vec::<String>::new()));

        let request = |worker: &mut ArtworkWorker, url: &str| {
            let started_tx = started_tx.clone();
            let release_rx = release_rx.clone();
            let delivered_tx = delivered_tx.clone();
            let fetched = fetched.clone();
            worker.request(
                url.to_owned(),
                move |url| {
                    fetched.lock().unwrap().push(url.to_owned());
                    let _ = started_tx.send(url.to_owned());
                    let _ = release_rx.lock().unwrap().recv_timeout(timeout);
                    Some(url.as_bytes().to_vec())
                },
                move |artwork| {
                    let _ = delivered_tx.send(artwork);
                },
            );
        };

        let mut worker = ArtworkWorker::new();
        // Cancelling before any request never starts a thread.
        worker.cancel();

        // While the first download is in flight, rapid skips coalesce to the last URL.
        request(&mut worker, "https://example.com/1");
        assert_eq!(
            started_rx.recv_timeout(timeout).unwrap(),
            "https://example.com/1"
        );
        request(&mut worker, "https://example.com/2");
        request(&mut worker, "https://example.com/3");
        request(&mut worker, "https://example.com/4");
        release_tx.send(()).unwrap();
        assert_eq!(
            delivered_rx.recv_timeout(timeout).unwrap(),
            (
                "https://example.com/1".into(),
                Some(b"https://example.com/1".to_vec())
            )
        );
        assert_eq!(
            started_rx.recv_timeout(timeout).unwrap(),
            "https://example.com/4"
        );

        // Queue another cover, then cancel it before releasing the current download.
        request(&mut worker, "https://example.com/5");
        worker.cancel();
        release_tx.send(()).unwrap();
        assert_eq!(
            delivered_rx.recv_timeout(timeout).unwrap(),
            (
                "https://example.com/4".into(),
                Some(b"https://example.com/4".to_vec())
            )
        );

        // Requesting one more URL proves the cancelled entry was dropped, not fetched.
        request(&mut worker, "https://example.com/6");
        assert_eq!(
            started_rx.recv_timeout(timeout).unwrap(),
            "https://example.com/6"
        );
        release_tx.send(()).unwrap();
        assert_eq!(
            delivered_rx.recv_timeout(timeout).unwrap(),
            (
                "https://example.com/6".into(),
                Some(b"https://example.com/6".to_vec())
            )
        );

        assert_eq!(
            *fetched.lock().unwrap(),
            vec![
                "https://example.com/1",
                "https://example.com/4",
                "https://example.com/6",
            ]
        );

        // Dropping the worker closes its request channel so the thread exits and drops delivered_tx.
        drop(delivered_tx);
        drop(worker);
        assert_eq!(
            delivered_rx.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[cfg(windows)]
    #[test]
    fn smtc_worker_publishes_updates_and_exits_cleanly_on_drop() {
        use std::sync::Arc;

        let (mut controls, events, updates) = crate::media_controls::MediaControls::unserved();
        let waker = Arc::new(crate::os::Waker::new().unwrap());
        controls.wake.event = Some(waker.clone());
        let published = controls.published.clone();
        let worker = std::thread::spawn(move || serve(published, events, updates, waker));

        let mut state = playing();
        controls.publish(state.clone());
        state.playback = PlaybackStatus::Paused;
        state.advancing = false;
        controls.publish(state.clone());
        state.playback = PlaybackStatus::Stopped;
        state.metadata = None;
        state.can_play = false;
        state.can_pause = false;
        controls.publish(state);
        drop(controls);

        let result = worker.join().unwrap();
        assert!(result.is_ok(), "Windows SMTC serve failed: {result:#?}");
    }
}
