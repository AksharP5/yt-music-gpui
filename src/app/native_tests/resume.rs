//! Quit and restart the app twice with the same saved queue and a local silent track.

use crate::{
    app::{CatalogRequests, Music, Playback, Startup},
    player::{Player, PlayerOptions, tests::local_song_extractor},
};
use anyhow::Result;
use gpui::{AppContext, WindowOptions};
use std::time::Duration;

const TEST: &str = "app::native_tests::resume::the_last_song_continues_after_process_restart";
const PHASES: &[&str] = &["play", "restore", "previous"];
const SONG: &str = "aaaaaaaaaaa";
const SECONDS: u32 = 30;

#[test]
#[ignore = "requires an isolated native desktop and libmpv; local stream and null audio"]
fn the_last_song_continues_after_process_restart() -> Result<()> {
    let Some(phase) = super::restart_phase(TEST, "YT_MUSIC_RESUME_PHASE", PHASES)? else {
        return Ok(());
    };
    let directory = tempfile::tempdir()?;
    let extractor = local_song_extractor(directory.path(), &[(SONG, SECONDS)]);
    let start_player = move |mut options: PlayerOptions| {
        options.volume = 0.;
        options.audio_output = Some("null".into());
        Player::with_extractor(options, extractor)
    };
    super::run_window_test("Resume", Some(Duration::from_secs(20)), move |cx| {
        let window = cx
            .open_window(WindowOptions::default(), |window, cx| {
                cx.new(|cx| {
                    let mut music = Music::new_with_workers(
                        Startup::Guest,
                        window,
                        cx,
                        start_player,
                        crate::account::start,
                        |_| CatalogRequests::new(),
                    );
                    music.library.autoplay = false;
                    music.library.video = false;
                    music
                })
            })
            .unwrap();
        cx.spawn(async move |cx| {
            super::render::wait_for_presented_frame(window, cx).await;
            let expected = window
                .update(cx, |music, _, cx| {
                    if phase == "play" {
                        // No length in the queue. The player must save the duration it measures.
                        music
                            .library
                            .queue
                            .replace(vec![super::account::track(SONG)], 0);
                    } else {
                        let last = music
                            .library
                            .last_position
                            .as_ref()
                            .expect("Quit must save progress");
                        assert_eq!(last.track_id, SONG);
                        assert!(last.seconds >= 5.);
                        assert!(music.playback == Playback::Stopped && music.active_id.is_none());
                        assert_eq!(music.playback_position(), last.seconds);
                        assert_eq!(music.transport().duration, f64::from(SECONDS));
                        if phase == "previous" {
                            music.previous(cx);
                            assert_eq!(music.playback_position(), 0.);
                        }
                    }
                    let start = music.playback_position();
                    music.toggle_play(cx);
                    start
                })
                .unwrap();
            // Play past the Previous threshold, then verify that each restart advances.
            let until = if phase == "play" { 5. } else { expected + 1. };
            let mut started = None;
            loop {
                let (loaded, position) = window
                    .update(cx, |music, _, _| {
                        assert!(music.error.is_none(), "Playback failed: {:?}", music.error);
                        (
                            matches!(music.playback, Playback::Loaded { paused: false, .. }),
                            music.position,
                        )
                    })
                    .unwrap();
                // Wait for a position from mpv, beyond the initial value drawn by the app.
                if loaded && position > 0. && position != expected {
                    let first = *started.get_or_insert(position);
                    assert!(
                        (first - expected).abs() < 3.,
                        "{phase} started at {first}, expected {expected}"
                    );
                    if position >= until {
                        println!("RESUME phase={phase} expected={expected:.2} started={first:.2} quit_at={position:.2}");
                        break;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
            super::report_restart_phase(&phase).unwrap();
        })
    })
}
