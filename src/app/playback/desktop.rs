//! Desktop media control publication and commands.

use super::super::*;

impl Music {
    pub(in crate::app) fn publish_discord(&mut self) {
        if !self.library.discord_presence {
            self.discord = None;
        } else if self.playback.is_advancing()
            && let Some(track) = self.library.queue.current()
        {
            let duration = transport::track_duration(track, self.measured_duration.as_ref());
            crate::discord::Presence::publish(
                &mut self.discord,
                self.library.discord_application_id,
                track,
                self.position,
                duration,
                self.library.speed.into(),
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
        let waiting = self.pending_advance.is_some_and(PendingAdvance::is_active)
            || self.waiting_for_watch()
            || deferred;
        let resumable = self.pending_advance.is_some() || self.waiting_for_watch() || deferred;
        media_controls::State {
            playback: transport.status,
            metadata: queue
                .current()
                .map(|track| media_controls::Metadata::new(track, transport.duration)),
            track_id: self.active_id,
            #[cfg(target_os = "linux")]
            playback_generation: self.playback_generation.load(Ordering::Relaxed),
            position: self.position,
            advancing: self.playback.is_advancing(),
            volume: self.library.effective_volume(),
            rate: self.library.speed,
            repeat: self.library.repeat,
            shuffle: self.shuffle_state(),
            can_play: self.player.is_some() && (!queue.tracks.is_empty() || resumable),
            can_pause: self.active_id.is_some() || waiting,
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
        match event {
            media_controls::Event::Next => return self.skip_next(cx),
            media_controls::Event::Previous => self.previous(cx),
            media_controls::Event::Play
                if self.transport().status != media_controls::PlaybackStatus::Playing =>
            {
                self.toggle_play(cx)
            }
            media_controls::Event::Pause
                if self.transport().status == media_controls::PlaybackStatus::Playing =>
            {
                self.toggle_play(cx)
            }
            media_controls::Event::Play | media_controls::Event::Pause => {}
            media_controls::Event::PlayPause => self.toggle_play(cx),
            media_controls::Event::Stop => self.stop_playback(cx),
            media_controls::Event::Seek { track_id, offset }
                if Some(track_id) == self.active_id && self.seekable =>
            {
                let seconds = (self.playback_position() + offset).max(0.);
                let duration = self.transport().duration;
                if duration > 0. && seconds > duration {
                    return self.skip_next(cx);
                } else {
                    self.seek_current(seconds, cx);
                }
            }
            media_controls::Event::SetPosition { track_id, seconds }
                if Some(track_id) == self.active_id && self.seekable =>
            {
                let duration = self.transport().duration;
                if duration <= 0. || seconds <= duration {
                    self.seek_current(seconds, cx);
                }
            }
            media_controls::Event::Seek { .. } | media_controls::Event::SetPosition { .. } => {}
            media_controls::Event::Volume(volume) => {
                if self.set_volume(volume, cx) {
                    self.save_preferences();
                }
                return;
            }
            media_controls::Event::Rate(speed) => {
                self.player_command(|player| player.set_speed(speed))
            }
            media_controls::Event::LoopStatus(repeat) => {
                self.library.repeat = repeat;
                self.save_preferences();
            }
            media_controls::Event::Shuffle(shuffle) => {
                if self.shuffle_state().is_some_and(|active| active != shuffle) {
                    self.shuffle_queue(cx);
                }
                return;
            }
            media_controls::Event::Error(error) => {
                self.media_controls = None;
                self.error = Some(error);
            }
            // Bootstrap handles these outside Music.
            media_controls::Event::Raise | media_controls::Event::Quit => return,
        }
        self.notify_playback(cx);
    }
}
