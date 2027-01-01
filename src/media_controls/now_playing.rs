//! macOS Now Playing: `MPNowPlayingInfoCenter` shows the track in Control
//! Center and the menu bar widget, and `MPRemoteCommandCenter` delivers media
//! keys and their buttons. The system extrapolates the position from the
//! elapsed time and rate published with each update.

use super::{Event, PlaybackStatus, Published, State};
use anyhow::Result;
use block2::RcBlock;
use objc2::{AnyThread, rc::Retained, runtime::AnyObject};
use objc2_app_kit::NSImage;
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSData, NSMutableDictionary, NSNumber, NSString};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemArtwork, MPMediaItemPropertyAlbumTitle,
    MPMediaItemPropertyArtist, MPMediaItemPropertyArtwork, MPMediaItemPropertyPlaybackDuration,
    MPMediaItemPropertyTitle, MPNowPlayingInfoCenter, MPNowPlayingInfoPropertyElapsedPlaybackTime,
    MPNowPlayingInfoPropertyPlaybackRate, MPNowPlayingPlaybackState, MPRemoteCommand,
    MPRemoteCommandCenter, MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
};
use std::{
    ptr::NonNull,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::Instant,
};

#[derive(PartialEq, Eq)]
enum ArtworkFetch {
    Idle,
    Pending(String),
    Failed(String),
}

impl ArtworkFetch {
    fn is_for(&self, url: &str) -> bool {
        matches!(self, Self::Pending(current) | Self::Failed(current) if current == url)
    }
}

struct ArtworkSlot {
    stopped: bool,
    fetch: ArtworkFetch,
    latest: Option<(String, Vec<u8>)>,
    track_id: Option<u64>,
}

impl ArtworkSlot {
    /// The cover to download for this track, unless it is `shown` or on its way. After a
    /// failed download the next track asks for it again, as songs of an album share one.
    fn request(
        &mut self,
        track_id: Option<u64>,
        url: Option<&String>,
        shown: bool,
    ) -> Option<String> {
        let same_track = std::mem::replace(&mut self.track_id, track_id) == track_id;
        let Some(url) = url.filter(|_| !shown) else {
            self.fetch = ArtworkFetch::Idle;
            return None;
        };
        let retry = !same_track && matches!(self.fetch, ArtworkFetch::Failed(_));
        if self.fetch.is_for(url) && !retry {
            return None;
        }
        self.fetch = ArtworkFetch::Pending(url.clone());
        Some(url.clone())
    }
}

/// Control Center draws art at up to 256 points on Retina displays.
const ARTWORK_SIDE: u32 = 512;

fn lock(published: &Mutex<Published>) -> MutexGuard<'_, Published> {
    published.lock().unwrap_or_else(PoisonError::into_inner)
}

fn next_artwork_url(rx: &mpsc::Receiver<String>, slot: &Mutex<ArtworkSlot>) -> Option<String> {
    while let Ok(url) = rx.recv() {
        let url = rx.try_iter().last().unwrap_or(url);
        let guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.stopped {
            return None;
        }
        if guard.fetch.is_for(&url) {
            return Some(url);
        }
    }
    None
}

/// Serves Now Playing until the app drops its `MediaControls`.
pub(super) fn serve(
    published: Arc<Mutex<Published>>,
    events: async_channel::Sender<Event>,
    updates: mpsc::Receiver<()>,
) -> Result<()> {
    // SAFETY: both are process-wide singletons that Apple documents for use
    // from any thread.
    let center = unsafe { MPNowPlayingInfoCenter::defaultCenter() };
    let commands = unsafe { MPRemoteCommandCenter::sharedCommandCenter() };
    let handle = |command: &MPRemoteCommand,
                  request: fn(&State, &MPRemoteCommandEvent) -> Option<Event>| {
        let published = published.clone();
        let events = events.clone();
        let handler = RcBlock::new(move |event: NonNull<MPRemoteCommandEvent>| {
            // SAFETY: the system passes a valid event for the handler's duration.
            let event = unsafe { event.as_ref() };
            let Some(event) = request(&lock(&published).state, event) else {
                return MPRemoteCommandHandlerStatus::CommandFailed;
            };
            match events.try_send(event) {
                Ok(()) => MPRemoteCommandHandlerStatus::Success,
                Err(_) => MPRemoteCommandHandlerStatus::CommandFailed,
            }
        });
        // SAFETY: the command center keeps the handler alive until removeTarget.
        unsafe { command.addTargetWithHandler(&handler) };
    };
    // SAFETY: the accessors return the center's long-lived commands.
    let (play, pause, toggle, next, previous, position) = unsafe {
        (
            commands.playCommand(),
            commands.pauseCommand(),
            commands.togglePlayPauseCommand(),
            commands.nextTrackCommand(),
            commands.previousTrackCommand(),
            commands.changePlaybackPositionCommand(),
        )
    };
    handle(&play, |state, _| state.can_play.then_some(Event::Play));
    handle(&pause, |state, _| state.can_pause.then_some(Event::Pause));
    handle(&toggle, |state, _| {
        let allowed = if state.playback == PlaybackStatus::Playing {
            state.can_pause
        } else {
            state.can_play
        };
        allowed.then_some(Event::PlayPause)
    });
    handle(&next, |state, _| state.can_go_next.then_some(Event::Next));
    handle(&previous, |state, _| {
        state.can_go_previous.then_some(Event::Previous)
    });
    handle(&position, |state, event| {
        let event = event.downcast_ref::<MPChangePlaybackPositionCommandEvent>()?;
        // SAFETY: a change-position event always carries its target time.
        let seconds = unsafe { event.positionTime() };
        let length = state.metadata.as_ref()?.length;
        let in_range =
            seconds >= 0. && length.is_none_or(|length| super::microseconds(seconds) <= length);
        (state.can_seek && in_range).then_some(Event::SetPosition {
            track_id: state.track_id?,
            seconds,
        })
    });

    let slot = Arc::new(Mutex::new(ArtworkSlot {
        stopped: false,
        fetch: ArtworkFetch::Idle,
        latest: None,
        track_id: None,
    }));
    let mut artwork_sender: Option<mpsc::Sender<String>> = None;
    let mut artwork: Option<(String, Retained<MPMediaItemArtwork>)> = None;
    while updates.recv().is_ok() {
        let (state, fetch_url) = {
            let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((url, bytes)) = &guard.latest
                && artwork.as_ref().map(|(cached, _)| cached) != Some(url)
            {
                artwork = item_artwork(bytes).map(|image| (url.clone(), image));
            }
            let state = update(&center, &published, artwork.as_ref());
            let url = state
                .metadata
                .as_ref()
                .and_then(|track| track.art_url.as_ref());
            if url.is_none() {
                artwork = None;
            }
            let shown = artwork.as_ref().map(|(cached, _)| cached) == url;
            let fetch_url = guard.request(state.track_id, url, shown);
            (state, fetch_url)
        };
        // SAFETY: toggling availability is documented for any thread.
        unsafe {
            play.setEnabled(state.can_play);
            pause.setEnabled(state.can_pause);
            toggle.setEnabled(state.can_play || state.can_pause);
            next.setEnabled(state.can_go_next);
            previous.setEnabled(state.can_go_previous);
            position.setEnabled(state.can_seek);
        }
        let Some(url) = fetch_url else {
            continue;
        };
        let sender = artwork_sender.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel::<String>();
            let worker_slot = slot.clone();
            let worker_published = published.clone();
            let _ = thread::Builder::new()
                .name("media-artwork".into())
                .spawn(move || {
                    // SAFETY: process-wide singleton documented for use from any thread.
                    let center = unsafe { MPNowPlayingInfoCenter::defaultCenter() };
                    while let Some(next_url) = next_artwork_url(&rx, &worker_slot) {
                        let Ok(bytes) = crate::artwork::download_square(&next_url, ARTWORK_SIDE)
                        else {
                            let mut guard =
                                worker_slot.lock().unwrap_or_else(PoisonError::into_inner);
                            if !guard.stopped
                                && guard.fetch == ArtworkFetch::Pending(next_url.clone())
                            {
                                let still_current = lock(&worker_published)
                                    .state
                                    .metadata
                                    .as_ref()
                                    .and_then(|track| track.art_url.as_deref())
                                    == Some(next_url.as_str());
                                guard.fetch = if still_current {
                                    ArtworkFetch::Failed(next_url)
                                } else {
                                    ArtworkFetch::Idle
                                };
                            }
                            continue;
                        };
                        let mut guard = worker_slot.lock().unwrap_or_else(PoisonError::into_inner);
                        if guard.stopped {
                            break;
                        }
                        let still_current = lock(&worker_published)
                            .state
                            .metadata
                            .as_ref()
                            .and_then(|track| track.art_url.as_deref())
                            == Some(next_url.as_str());
                        if !still_current {
                            // Discarding a superseded download is distinct from a failed fetch,
                            // so returning to this track can request its cover again.
                            if guard.fetch == ArtworkFetch::Pending(next_url) {
                                guard.fetch = ArtworkFetch::Idle;
                            }
                            continue;
                        }
                        let decoded = item_artwork(&bytes).map(|image| (next_url.clone(), image));
                        if decoded.is_some() {
                            guard.latest = Some((next_url, bytes));
                            guard.fetch = ArtworkFetch::Idle;
                            update(&center, &worker_published, decoded.as_ref());
                        } else {
                            guard.fetch = ArtworkFetch::Failed(next_url);
                        }
                    }
                });
            tx
        });
        let _ = sender.send(url);
    }
    drop(artwork_sender);
    {
        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        guard.stopped = true;
        // SAFETY: removing every target releases the handlers registered above.
        unsafe {
            for command in [&*play, &*pause, &*toggle, &*next, &*previous, &position] {
                command.removeTarget(None);
            }
            center.setNowPlayingInfo(None);
            center.setPlaybackState(MPNowPlayingPlaybackState::Stopped);
        }
    }
    Ok(())
}

/// Publishes the current state, with `artwork` when it belongs to the track.
fn update(
    center: &MPNowPlayingInfoCenter,
    published: &Mutex<Published>,
    artwork: Option<&(String, Retained<MPMediaItemArtwork>)>,
) -> State {
    let (state, elapsed) = {
        let mut published = lock(published);
        published.seeked = None;
        (
            published.state.clone(),
            published.position_at(Instant::now()) as f64 / 1_000_000.,
        )
    };
    let playback = match state.playback {
        PlaybackStatus::Stopped => MPNowPlayingPlaybackState::Stopped,
        PlaybackStatus::Playing => MPNowPlayingPlaybackState::Playing,
        PlaybackStatus::Paused => MPNowPlayingPlaybackState::Paused,
    };
    let info = state.metadata.as_ref().map(|track| {
        let info = NSMutableDictionary::<NSString, AnyObject>::new();
        let rate = if state.advancing && state.playback == PlaybackStatus::Playing {
            f64::from(state.rate)
        } else {
            0.
        };
        // SAFETY: the keys are framework constants, and every value has the
        // type the framework documents for its key.
        unsafe {
            info.insert(MPMediaItemPropertyTitle, &*NSString::from_str(&track.title));
            info.insert(
                MPMediaItemPropertyArtist,
                &*NSString::from_str(&track.artist),
            );
            if let Some(album) = &track.album {
                info.insert(MPMediaItemPropertyAlbumTitle, &*NSString::from_str(album));
            }
            if let Some(length) = track.length {
                let seconds = NSNumber::new_f64(length as f64 / 1_000_000.);
                info.insert(MPMediaItemPropertyPlaybackDuration, &*seconds);
            }
            if let Some((url, artwork)) = artwork
                && track.art_url.as_ref() == Some(url)
            {
                info.insert(MPMediaItemPropertyArtwork, &**artwork);
            }
            let elapsed = NSNumber::new_f64(elapsed);
            info.insert(MPNowPlayingInfoPropertyElapsedPlaybackTime, &*elapsed);
            info.insert(
                MPNowPlayingInfoPropertyPlaybackRate,
                &*NSNumber::new_f64(rate),
            );
        }
        info
    });
    // SAFETY: the info dictionary holds only the documented value types.
    unsafe {
        center.setNowPlayingInfo(info.as_deref().map(|info| &**info));
        center.setPlaybackState(playback);
    }
    state
}

fn item_artwork(bytes: &[u8]) -> Option<Retained<MPMediaItemArtwork>> {
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(bytes))?;
    let size = image.size();
    let handler = RcBlock::new(move |_: CGSize| NonNull::from(&*image));
    // SAFETY: the block owns the image, so the pointer it returns stays valid
    // for as long as the artwork keeps the block.
    Some(unsafe {
        MPMediaItemArtwork::initWithBoundsSize_requestHandler(
            MPMediaItemArtwork::alloc(),
            size,
            &handler,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_reselection_retries_only_if_the_first_download_failed() {
        for (cached, fetch, expected) in [
            ("B", ArtworkFetch::Idle, None),
            ("A", ArtworkFetch::Failed("B".into()), Some("B")),
        ] {
            let (tx, rx) = mpsc::channel();
            tx.send("B".into()).unwrap();
            drop(tx);
            let slot = Mutex::new(ArtworkSlot {
                stopped: false,
                fetch,
                latest: Some((cached.into(), vec![1])),
                track_id: None,
            });
            assert_eq!(next_artwork_url(&rx, &slot).as_deref(), expected);
        }
    }

    #[test]
    fn the_next_song_of_an_album_retries_a_failed_cover() {
        let mut slot = ArtworkSlot {
            stopped: false,
            fetch: ArtworkFetch::Idle,
            latest: None,
            track_id: None,
        };
        let cover = Some("cover".to_owned());
        assert_eq!(slot.request(Some(1), cover.as_ref(), false), cover);
        assert_eq!(slot.request(Some(1), cover.as_ref(), false), None);
        slot.fetch = ArtworkFetch::Failed("cover".into());
        assert_eq!(slot.request(Some(1), cover.as_ref(), false), None);
        assert_eq!(slot.request(Some(2), cover.as_ref(), false), cover);
        assert_eq!(slot.request(Some(3), cover.as_ref(), false), None);
    }
}
