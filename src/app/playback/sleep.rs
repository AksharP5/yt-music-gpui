//! The sleep timer, which pauses after a while or stops when the current track ends.

use super::{outage::waited, *};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum SleepChoice {
    Off,
    Minutes(u64),
    EndOfTrack,
}

impl SleepChoice {
    /// The YouTube Music app's choices.
    pub(in crate::app) const ALL: [Self; 8] = [
        Self::Off,
        Self::Minutes(5),
        Self::Minutes(10),
        Self::Minutes(15),
        Self::Minutes(30),
        Self::Minutes(45),
        Self::Minutes(60),
        Self::EndOfTrack,
    ];

    pub(in crate::app) fn label(self) -> String {
        match self {
            Self::Off => "Off".into(),
            Self::Minutes(60) => "1 hour".into(),
            Self::Minutes(minutes) => format!("{minutes} minutes"),
            Self::EndOfTrack => "End of track".into(),
        }
    }
}

pub(in crate::app) struct SleepTimer {
    choice: SleepChoice,
    minutes_left: u64,
    _countdown: Option<Task<()>>,
}

impl Music {
    pub(in crate::app) fn sleep_choice(&self) -> SleepChoice {
        self.sleep_timer
            .as_ref()
            .map_or(SleepChoice::Off, |timer| timer.choice)
    }

    pub(in crate::app) fn sleep_label(&self) -> String {
        match &self.sleep_timer {
            Some(SleepTimer {
                choice: SleepChoice::Minutes(_),
                minutes_left,
                ..
            }) => format!("{minutes_left} min left"),
            _ => self.sleep_choice().label(),
        }
    }

    pub(in crate::app) fn set_sleep_timer(&mut self, choice: SleepChoice, cx: &mut Context<Self>) {
        self.sleep_timer_from(choice, SystemTime::now(), cx);
    }

    pub(in crate::app) fn sleep_timer_from(
        &mut self,
        choice: SleepChoice,
        since: SystemTime,
        cx: &mut Context<Self>,
    ) {
        self.sleep_timer = match choice {
            SleepChoice::Off => None,
            SleepChoice::EndOfTrack => Some(SleepTimer {
                choice,
                minutes_left: 0,
                _countdown: None,
            }),
            SleepChoice::Minutes(minutes) => Some(SleepTimer {
                choice,
                minutes_left: minutes,
                _countdown: Some(cx.spawn(async move |view, cx| {
                    let total = Duration::from_secs(minutes * 60);
                    let mut shown = minutes;
                    while shown > 0 {
                        let left = total.saturating_sub(waited(since));
                        let minutes_left = (left.as_secs_f64() / 60.).ceil() as u64;
                        if minutes_left != shown {
                            shown = minutes_left;
                            let _ = view.update(cx, |view, cx| view.sleep_minute(shown, cx));
                        }
                        let check = left.min(Duration::from_secs(5));
                        cx.background_executor().timer(check).await;
                    }
                })),
            }),
        };
        // The next song must not be ready to play on from the last track.
        self.notify_playback(cx);
    }

    pub(in crate::app) fn sleep_minute(&mut self, minutes_left: u64, cx: &mut Context<Self>) {
        if minutes_left > 0 {
            if let Some(timer) = &mut self.sleep_timer {
                timer.minutes_left = minutes_left;
            }
            if self.player_bar_shown {
                self.player_bar.update(cx, |_, cx| cx.notify());
            }
            if self.overlay.is_some() {
                cx.notify();
            }
            return;
        }
        // Dropping the timer cancels the task that called this, which has nothing left to do.
        self.sleep_timer = None;
        if self.player_bar_shown {
            self.player_bar.update(cx, |_, cx| cx.notify());
        }
        if self.transport().status == media_controls::PlaybackStatus::Playing {
            self.toggle_play(cx);
            self.show_toast("Paused by the sleep timer", cx);
        } else if let Some(pending) = &mut self.pending_advance {
            // The song waiting for the connection must not start when it returns.
            let intent = pending.intent_mut();
            intent.playback = intent.playback.with_pause(true);
        } else if let Some(AccountOperation::RefreshFailed {
            resume: Some(intent),
        }) = &mut self.account_operation
        {
            // A later account edit can retry playback even while the player shows Stopped.
            intent.set_paused(true);
        }
    }

    /// Stops at the end of the current track if the sleep timer asked for that.
    pub(super) fn sleep_at_track_end(&mut self, cx: &mut Context<Self>) -> bool {
        if self.sleep_choice() != SleepChoice::EndOfTrack {
            return false;
        }
        self.sleep_timer = None;
        self.finish_listening(true);
        self.stop_stream();
        self.playback = Playback::Stopped;
        self.position = self.transport().duration;
        self.notice = None;
        self.show_toast("Stopped by the sleep timer", cx);
        self.notify_playback(cx);
        true
    }
}
