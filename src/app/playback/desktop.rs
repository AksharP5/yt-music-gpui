//! Desktop media control publication and commands.

use super::super::*;

impl Music {
    pub(in crate::app) fn publish_discord(&mut self) {
        let speed = self.playback_speed();
        if !self.library.discord_presence {
            self.discord = None;
        } else if self.playback.is_advancing()
            && let Some(track) = self.library.queue.current()
        {
            let duration =
                discord_duration(track, self.measured_duration.as_ref(), self.plays_live());
            crate::discord::Presence::publish(
                &mut self.discord,
                self.library.discord_application_id,
                track,
                self.position,
                duration,
                speed.into(),
            );
        } else {
            crate::discord::Presence::clear(&mut self.discord);
        }
    }

    fn desktop_state(&self) -> media_controls::State {
        let transport = self.transport();
        let queue = &self.library.queue;
        // A play waiting on account recovery pauses and resumes through `toggle_play`.
        let deferred = match &self.account_operation {
            Some(
                AccountOperation::Refreshing { resume, .. }
                | AccountOperation::Activating { resume, .. }
                | AccountOperation::RefreshFailed { resume },
            ) => resume.is_some(),
            _ => false,
        };
        let resumable = self.pending_advance.is_some() || self.waiting_for_watch() || deferred;
        media_controls::State {
            playback: transport.status,
            metadata: queue
                .current()
                .map(|track| media_controls::Metadata::new(track, transport.duration)),
            track_id: self.active_id,
            #[cfg(target_os = "linux")]
            playback_generation: self.playback_generation.load(Ordering::Relaxed),
            position: self.seek_position(),
            seeking: self.pending_seek.is_some(),
            advancing: self.playback.is_advancing() && self.pending_seek.is_none(),
            volume: self.library.effective_volume(),
            rate: self.playback_speed(),
            repeat: self.library.repeat,
            shuffle: self.shuffle_state(),
            can_play: self.player.is_some() && (!queue.tracks.is_empty() || resumable),
            can_pause: self.active_id.is_some()
                || (resumable && self.playback != Playback::Stopped),
            can_go_next: transport.can_go_next,
            can_go_previous: transport.can_go_previous,
            can_seek: self.seekable
                && self.active_id.is_some()
                && !matches!(self.playback, Playback::Stopped | Playback::Loading { .. }),
        }
    }

    #[cfg(any(target_os = "macos", windows))]
    pub(in crate::app) fn tray_controls(&self) -> media_controls::TrayControls {
        media_controls::TrayControls::from_state(&self.desktop_state())
    }

    pub(in crate::app) fn publish_desktop(&mut self) {
        self.publish_discord();
        let state = self.desktop_state();
        #[cfg(any(target_os = "macos", windows))]
        let controls = media_controls::TrayControls::from_state(&state);
        #[cfg(windows)]
        if let Some(icon) = &self.notification_icon {
            icon.set_controls(controls);
        }
        #[cfg(target_os = "macos")]
        if let Some(bar) = &self.menu_bar {
            bar.update(controls.into());
        }
        let Some(service) = &self.media_controls else {
            return;
        };
        service.publish(state);
    }

    pub(in crate::app) fn desktop_event(
        &mut self,
        event: media_controls::Event,
        cx: &mut Context<Self>,
    ) {
        use media_controls::{Event, PlaybackStatus};

        match event {
            Event::Next => self.skip_next(cx),
            Event::Previous => self.previous(cx),
            Event::Play if self.transport().status != PlaybackStatus::Playing => {
                self.toggle_play(cx)
            }
            Event::Pause if self.transport().status == PlaybackStatus::Playing => {
                self.toggle_play(cx)
            }
            Event::Play | Event::Pause => {}
            Event::PlayPause => self.toggle_play(cx),
            Event::Stop => self.stop_playback(cx),
            Event::Seek { track_id, offset }
                if Some(track_id) == self.active_id && self.seekable =>
            {
                let seconds = (self.transport_position() + offset).max(0.);
                let duration = self.transport().duration;
                if duration > 0. && seconds > duration {
                    return self.skip_next(cx);
                }
                self.seek_current(seconds, cx);
            }
            Event::SetPosition { track_id, seconds }
                if Some(track_id) == self.active_id && self.seekable =>
            {
                let duration = self.transport().duration;
                if duration <= 0. || seconds <= duration {
                    self.seek_current(seconds, cx);
                }
            }
            Event::Seek { .. } | Event::SetPosition { .. } => {}
            Event::Volume(volume) => self.set_volume(volume, cx),
            Event::Rate(speed) => {
                if self.playing_episode() {
                    self.set_podcast_speed(Some(speed), cx);
                } else {
                    self.set_playback_speed(speed, cx);
                }
            }
            Event::LoopStatus(repeat) => self.set_repeat(repeat, cx),
            Event::Shuffle(shuffle) => {
                if self.shuffle_state().is_some_and(|active| active != shuffle) {
                    self.shuffle_queue(cx);
                }
            }
            #[cfg(target_os = "linux")]
            Event::OpenLink(link) => {
                self.follow_link(link, cx);
            }
            Event::Error(error) => {
                self.media_controls = None;
                self.error = Some(error);
                self.notify_playback(cx);
            }
            // Bootstrap handles these outside Music.
            Event::Raise | Event::Quit => {}
        }
    }
}

fn discord_duration(track: &Track, measured: Option<&(String, f64)>, live: bool) -> f64 {
    if live {
        0.
    } else {
        transport::track_duration(track, measured)
    }
}

#[cfg(test)]
mod tests {
    use super::discord_duration;
    use crate::catalog::Track;

    #[test]
    fn live_broadcasts_publish_zero_duration_to_discord() {
        let track = Track {
            id: "live0000001".into(),
            title: "24/7 Radio".into(),
            artist: "Station".into(),
            album: None,
            duration: Some(3600),
            thumbnail: None,
            details: Default::default(),
        };
        let measured = (track.id.clone(), 420.5);

        assert_eq!(discord_duration(&track, Some(&measured), true), 0.);
        assert_eq!(discord_duration(&track, None, true), 0.);
        assert_eq!(discord_duration(&track, Some(&measured), false), 420.5);
        assert_eq!(discord_duration(&track, None, false), 3600.);
    }
}
