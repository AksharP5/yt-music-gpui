//! Keeps music on PipeWire or PulseAudio while it restarts. mpv would move to ALSA and stay
//! there, which skips the desktop's volume and speaker choice and keeps other apps silent.

use anyhow::Result;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const RETRY: Duration = Duration::from_secs(1);
const GIVE_UP_AFTER: u32 = 60;

#[derive(Default)]
pub(super) struct SoundServer {
    route: Route,
    /// The listener chose an output that isn't the sound server's.
    elsewhere: bool,
    /// The song plays on in silence instead of ending when mpv loses its output.
    waits: bool,
    /// mpv may use nothing but the sound server.
    required: bool,
}

#[derive(Clone, Copy, Default)]
enum Route {
    #[default]
    Unknown,
    Connected,
    Lost {
        retry: Option<Instant>,
        tries: u32,
    },
}

fn is_sound_server(system: &str) -> bool {
    matches!(system, "pipewire" | "pulse")
}

impl SoundServer {
    pub(super) fn observers() -> [Value; 2] {
        [
            json!(["observe_property", 10, "audio-device"]),
            json!(["observe_property", 11, "current-ao"]),
        ]
    }

    /// Whether `change` was about the sound output.
    pub(super) fn property_change(&mut self, change: &Value) -> bool {
        match change["name"].as_str() {
            Some("audio-device") => {
                self.elsewhere = change["data"]
                    .as_str()
                    .and_then(|device| device.split_once('/'))
                    .is_some_and(|(system, _)| !is_sound_server(system));
            }
            Some("current-ao") => match change["data"].as_str() {
                Some(output) if is_sound_server(output) => self.route = Route::Connected,
                Some(_) if matches!(self.route, Route::Connected) => {
                    self.route = Route::Lost {
                        retry: None,
                        tries: 0,
                    };
                }
                _ => {}
            },
            _ => return false,
        }
        true
    }

    /// Send mpv back to the sound server, and say when to try again.
    pub(super) fn reconnect(
        &mut self,
        now: Instant,
        mut command: impl FnMut(Value) -> Result<()>,
    ) -> Result<Option<Instant>> {
        let gave_up = matches!(self.route, Route::Lost { tries, .. } if tries == GIVE_UP_AFTER);
        if self.elsewhere || gave_up {
            self.route = Route::Unknown;
            if std::mem::take(&mut self.waits) {
                command(json!(["set_property", "audio-fallback-to-null", false]))?;
            }
            if std::mem::take(&mut self.required) {
                command(json!(["set_property", "ao", ""]))?;
            }
            return Ok(None);
        }
        if matches!(self.route, Route::Connected) && !self.waits {
            self.waits = true;
            command(json!(["set_property", "audio-fallback-to-null", true]))?;
        }
        let Route::Lost { retry, tries } = &mut self.route else {
            return Ok(None);
        };
        if let Some(retry) = retry
            && now < *retry
        {
            return Ok(Some(*retry));
        }
        if !self.required {
            self.required = true;
            command(json!(["set_property", "ao", "pipewire,pulse"]))?;
        } else if retry.is_some() {
            command(json!(["ao-reload"]))?;
        }
        *tries += 1;
        *retry = Some(now + RETRY);
        Ok(*retry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Player {
        server: SoundServer,
        now: Instant,
    }

    impl Player {
        fn new() -> Self {
            Self {
                server: SoundServer::default(),
                now: Instant::now(),
            }
        }

        fn change(&mut self, name: &str, data: impl Into<Value>) {
            let change = json!({"event":"property-change", "name":name, "data":data.into()});
            assert!(self.server.property_change(&change));
        }

        fn sent_after(&mut self, seconds: u64) -> Vec<Value> {
            self.now += Duration::from_secs(seconds);
            let mut sent = Vec::new();
            self.server
                .reconnect(self.now, |command| {
                    sent.push(command);
                    Ok(())
                })
                .unwrap();
            sent
        }
    }

    #[test]
    fn a_restarted_sound_server_gets_the_music_back() {
        let mut player = Player::new();
        player.change("audio-device", "auto");
        player.change("current-ao", "pipewire");
        assert_eq!(
            player.sent_after(0),
            [json!(["set_property", "audio-fallback-to-null", true])]
        );
        assert!(player.sent_after(0).is_empty());

        player.change("current-ao", "alsa");
        assert_eq!(
            player.sent_after(0),
            [json!(["set_property", "ao", "pipewire,pulse"])]
        );
        player.change("current-ao", "null");
        assert!(player.sent_after(0).is_empty());
        assert_eq!(player.sent_after(1), [json!(["ao-reload"])]);
        player.change("current-ao", "pipewire");
        assert!(player.sent_after(5).is_empty());

        player.change("current-ao", "null");
        assert!(player.sent_after(0).is_empty());
        assert_eq!(player.sent_after(1), [json!(["ao-reload"])]);
    }

    #[test]
    fn other_outputs_return_when_the_sound_server_stays_away_or_one_is_chosen() {
        let other_outputs = [
            json!(["set_property", "audio-fallback-to-null", false]),
            json!(["set_property", "ao", ""]),
        ];
        let mut player = Player::new();
        player.change("current-ao", "pulse");
        player.sent_after(0);
        player.change("current-ao", "alsa");
        let sent: Vec<_> = (0..90).flat_map(|_| player.sent_after(1)).collect();
        assert_eq!(sent[sent.len() - 2..], other_outputs);
        player.change("current-ao", "alsa");
        assert!(player.sent_after(1).is_empty());

        player.change("current-ao", "pipewire");
        player.sent_after(0);
        player.change("current-ao", "null");
        player.sent_after(0);
        player.change("audio-device", "alsa/hw:1");
        assert_eq!(player.sent_after(0), other_outputs);
    }

    #[test]
    fn a_computer_without_a_sound_server_keeps_its_output() {
        let mut player = Player::new();
        player.change("audio-device", "auto");
        player.change("current-ao", "alsa");
        assert!(player.sent_after(0).is_empty());
        player.change("current-ao", "null");
        assert!(player.sent_after(5).is_empty());
    }
}
