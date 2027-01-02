//! Keyboard shortcuts and seek/volume drag interactions.

use super::*;

/// The `?` sheet's sections, worded as music.youtube.com's, with the app's
/// extra keys added to their rows. The README lists the same tables.
pub(in crate::app) const SHORTCUTS: &[(&str, &[(&str, &str)])] = &[
    (
        "Playback",
        &[
            ("Play/Pause", "SPACE or ;"),
            ("Next song", "j or SHIFT + n or CTRL/CMD + right arrow"),
            ("Previous song", "k or SHIFT + p or CTRL/CMD + left arrow"),
            ("Forward 10s", "l or SHIFT + right arrow"),
            ("Back 10s", "h or SHIFT + left arrow"),
            ("Forward or back 5s", "right or left arrow"),
            ("Forward 1s", "SHIFT + l or CTRL + SHIFT + right arrow"),
            ("Back 1s", "SHIFT + h or CTRL + SHIFT + left arrow"),
            ("Shuffle queue", "s"),
            ("Toggle repeat", "r"),
            ("Jump to 0%–90%", "0 - 9"),
            ("Toggle captions", "c"),
            ("Increase playback speed", ">"),
            ("Decrease playback speed", "<"),
        ],
    ),
    (
        "Navigation",
        &[
            ("Go to Home", "gh"),
            ("Go to Explore", "ge"),
            ("Go to Library", "gl"),
            ("Go to Settings", "g,"),
            ("Search", "/ or CTRL/CMD + k"),
            ("Find in playlist", "CTRL/CMD + f"),
            ("Back", "ALT + left arrow or mouse back"),
            ("Forward", "ALT + right arrow or mouse forward"),
        ],
    ),
    (
        "General",
        &[
            ("Increase volume", "="),
            ("Decrease volume", "-"),
            ("Toggle mute", "m"),
            ("Toggle queue/expanded player", "q"),
            (
                "Cancel a drag, close a dialog or panel, or clear selection",
                "ESC",
            ),
            ("Toggle full screen", "f"),
            ("Toggle mini player", "CTRL/CMD + SHIFT + m"),
            ("Like current song", "+"),
            ("Dislike current song", "_"),
            ("Keyboard shortcuts", "?"),
            ("Reload", "CTRL/CMD + r"),
            ("Quit", "CTRL/CMD + q"),
        ],
    ),
    #[cfg(target_os = "linux")]
    (
        "Zoom",
        &[
            ("Zoom in", "CTRL + ="),
            ("Zoom out", "CTRL + -"),
            ("Reset zoom", "CTRL + 0"),
        ],
    ),
];

/// Where the web's two-key shortcuts go: G, then H, E, L or comma.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum GoTo {
    Home,
    Explore,
    Library,
    Settings,
}

/// The pending G of a two-key shortcut. As on the web, the second key must
/// follow within about 1.5 s; any other key, or a late one, acts on its own,
/// so a bare H or L still seeks.
#[derive(Default)]
pub(in crate::app) struct GoChord(Option<Instant>);

impl GoChord {
    const TIMEOUT: Duration = Duration::from_millis(1500);

    /// `None` lets the key act as usual. `Some(None)` means G started a chord.
    fn press(&mut self, key: &str, now: Instant) -> Option<Option<GoTo>> {
        let pending = self
            .0
            .take()
            .is_some_and(|pressed| now.saturating_duration_since(pressed) < Self::TIMEOUT);
        let target = match key {
            "h" => Some(GoTo::Home),
            "e" => Some(GoTo::Explore),
            "l" => Some(GoTo::Library),
            "," => Some(GoTo::Settings),
            _ => None,
        };
        if pending && target.is_some() {
            return Some(target);
        }
        if key == "g" {
            self.0 = Some(now);
            return Some(None);
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(in crate::app) enum Drag {
    Seek {
        track_id: Option<u64>,
        generation: u64,
        seconds: f64,
    },
    Volume,
    /// Reordering Up next; the rows track the pointer in `PlayerPage`.
    Queue,
}

/// Holding a key can move focus, seek or change the volume, but should never skip or rate
/// a whole run of songs.
pub(super) fn key_repeats(event: &KeyDownEvent, cx: &App) -> bool {
    let modifiers = event.keystroke.modifiers;
    match event.keystroke.key.as_str() {
        "tab" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" => true,
        "left" | "right" | "h" | "l" => modifiers != Modifiers::secondary_key(cx) && !modifiers.alt,
        "=" | "-" => !modifiers.shift,
        _ => false,
    }
}

impl Music {
    pub(super) fn cancel_drag(&mut self, window: &mut Window, cx: &mut App) -> bool {
        let playlist = cx.stop_active_drag(window);
        let scrollbar = self.scrollbars.read(cx).cancel_press();
        self.cancel_player_drag() || playlist || scrollbar
    }

    pub(super) fn cancel_player_drag(&mut self) -> bool {
        self.player_page.reorder = None;
        self.player_page.press = None;
        self.drag.take().is_some()
    }

    pub(super) fn cancel_queue_drag(&mut self) {
        if self.drag == Some(Drag::Queue) {
            self.cancel_player_drag();
        }
    }

    pub(in crate::app) fn seek_duration(&self) -> f64 {
        self.library.queue.current().map_or(0., |track| {
            playback::transport::track_duration(track, self.measured_duration.as_ref())
        })
    }

    pub(in crate::app) fn start_seek_drag(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.seek_duration() <= 0. {
            return;
        }
        self.drag = Some(Drag::Seek {
            track_id: self.active_id,
            generation: self.playback_generation.load(Ordering::Relaxed),
            seconds: self.seek_position(),
        });
        self.drag_to(position, cx);
    }

    pub(in crate::app) fn seek_drag_position(&self) -> Option<f64> {
        let Some(Drag::Seek {
            track_id,
            generation,
            seconds,
        }) = self.drag
        else {
            return None;
        };
        // Stream reloads change the playback ID. Stopped queue selections
        // change the generation even though they do not have a playback ID.
        (track_id == self.active_id
            && generation == self.playback_generation.load(Ordering::Relaxed))
        .then_some(seconds)
    }

    pub(in crate::app) fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        match self.drag {
            Some(Drag::Seek {
                track_id,
                generation,
                seconds,
            }) => {
                if self.seek_drag_position().is_none() {
                    self.drag = None;
                    return;
                }
                let bounds = self.seek_bounds.get();
                let fraction = ((position.x - bounds.left()) / bounds.size.width).clamp(0., 1.);
                let target = f64::from(fraction) * self.seek_duration();
                if target == seconds {
                    return;
                }
                self.drag = Some(Drag::Seek {
                    track_id,
                    generation,
                    seconds: target,
                });
                if self.mobile_page_shows_progress() {
                    self.content_view.update(cx, |_, cx| cx.notify());
                } else {
                    self.player_bar.update(cx, |_, cx| cx.notify());
                }
            }
            Some(Drag::Volume) => {
                let bounds = self.volume_bounds.get();
                if bounds.is_empty() {
                    self.drag = None;
                    return;
                }
                self.set_volume(
                    ((position.x - bounds.left()) / bounds.size.width).clamp(0., 1.) as f64 * 100.,
                    cx,
                );
            }
            Some(Drag::Queue) => self.drag_queue_row(position, cx),
            _ => {}
        }
    }

    pub(in crate::app) fn end_drag(&mut self, cx: &mut Context<Self>) {
        let seek_position = self.seek_drag_position();
        match self.drag.take() {
            Some(Drag::Seek { .. }) => {
                if let Some(seconds) = seek_position {
                    self.seek_current(seconds, cx);
                }
            }
            Some(Drag::Volume) => {
                self.player_bar.update(cx, |_, cx| cx.notify());
                return;
            }
            Some(Drag::Queue) => self.drop_queue_row(cx),
            None => return,
        }
        cx.notify();
    }

    pub(in crate::app) fn seek_by(&mut self, seconds: f64, cx: &mut Context<Self>) {
        // Like a drag, a step needs the song's length, or every step would land on 0:00.
        let duration = self.seek_duration();
        if duration <= 0. {
            return;
        }
        let target = (self.transport_position() + seconds).min(duration).max(0.);
        self.seek_current(target, cx);
    }

    pub(in crate::app) fn seek_percent(&mut self, tenth: u8, cx: &mut Context<Self>) {
        let duration = self.seek_duration();
        if duration <= 0. || self.plays_live() {
            return;
        }
        let target = duration * (f64::from(tenth.min(9)) / 10.);
        self.seek_current(target, cx);
    }

    /// Whether a text field has focus: the search box, playlist Find, or a dialog's field.
    fn editing_text(window: &Window) -> bool {
        window
            .context_stack()
            .iter()
            .any(|context| context.contains("SearchInput"))
    }

    pub(in crate::app) fn capture_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.keyboard_in_use = true;
        self.reveal_fullscreen_controls(cx);
        let key = event.keystroke.key.as_str();
        // Only a bare letter can finish a G chord. Space and Tab never reach it, and modified
        // keys act on their own, so each of them ends the chord here.
        if matches!(key, "tab" | "space") || event.keystroke.modifiers.modified() {
            self.go_chord = GoChord::default();
        }
        match key {
            "tab" => self.quiet_menu_button = false,
            // GPUI clicks a focused control only on a bare Enter, but the web takes Shift+Enter
            // as Enter, so it goes round again without Shift.
            "enter"
                if event.keystroke.modifiers == Modifiers::shift()
                    && !Self::editing_text(window) =>
            {
                window.prevent_default();
                cx.stop_propagation();
                if event.is_held {
                    return;
                }
                let keystroke = Keystroke {
                    modifiers: Modifiers::none(),
                    ..event.keystroke.clone()
                };
                window.defer(cx, move |window, cx| {
                    window.dispatch_event(
                        PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: keystroke.clone(),
                            is_held: false,
                            prefer_character_input: false,
                        }),
                        cx,
                    );
                    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
                });
            }
            "enter" => {
                let modifiers = event.keystroke.modifiers;
                let prompt_enter = !modifiers.control
                    && !modifiers.alt
                    && !modifiers.platform
                    && self.focus_left_prompt(window, cx);
                if let Some(overlay) = &mut self.overlay {
                    overlay.prompt_enter = prompt_enter;
                }
            }
            // On the web Space plays or pauses wherever focus is, short of a text field. It
            // never clicks the focused control, and an open menu, prompt or dialog stays open.
            "space" if !event.keystroke.modifiers.modified() && !Self::editing_text(window) => {
                // Stops GPUI from turning this press into a click on the focused control.
                window.prevent_default();
                cx.stop_propagation();
                if !event.is_held {
                    self.toggle_play(cx);
                }
            }
            _ => {}
        }
    }

    /// Enter past an open sign-in prompt closes it, as a click outside does. A focused
    /// control clicks on Enter's release, so the prompt closes after that click.
    pub(in crate::app) fn capture_key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key != "enter" {
            return;
        }
        if self.pressed_playlist.is_some() {
            // A change of focus cancels the click. Drop its read after dispatch.
            cx.defer_in(window, |view, _, _| view.pressed_playlist = None);
        }
        if !self
            .overlay
            .as_ref()
            .is_some_and(|overlay| overlay.prompt_enter)
        {
            return;
        }
        let view = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = view.update(cx, |view, cx| {
                // An overlay the control opened clears the flag and stays.
                if view.overlay.as_mut().is_some_and(|overlay| {
                    std::mem::take(&mut overlay.prompt_enter)
                        && matches!(overlay.kind, Overlay::SignInPrompt(_))
                }) {
                    view.close_overlay(window, cx);
                }
            });
        });
    }

    pub(in crate::app) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let secondary = modifiers == Modifiers::secondary_key(cx);
        if secondary && key == "q" {
            cx.quit();
            return;
        }
        if event.is_held && !key_repeats(event, cx) {
            return;
        }
        #[cfg(target_os = "linux")]
        if self.zoom_key(event, cx) {
            cx.stop_propagation();
            return;
        }
        if mini_player::is_shortcut(event, cx)
            || (key == "escape" && !modifiers.modified() && self.opening_mini.is_some())
        {
            mini_player::toggle(cx.entity(), cx);
            cx.stop_propagation();
            return;
        }
        let tab = key == "tab" && !modifiers.control && !modifiers.alt && !modifiers.platform;
        if let Some(overlay) = self.overlay_kind()
            && key != "escape"
            && !self.focus_left_prompt(window, cx)
        {
            if matches!(overlay, Overlay::Help)
                && !modifiers.control
                && !modifiers.alt
                && !modifiers.platform
                && !modifiers.function
                && matches!((key, modifiers.shift), ("?", _) | ("/", true))
            {
                self.close_overlay(window, cx);
                cx.stop_propagation();
                return;
            }
            if tab && overlay.is_more_menu() {
                // The web closes a More menu on Tab or Shift+Tab, back on its button, or on
                // its song row's Like when the menu was opened with a key.
                let like = self.overlay.as_mut().and_then(|overlay| {
                    (!overlay.opened_by_click)
                        .then(|| overlay.menu_tab_target.take())
                        .flatten()
                });
                self.close_overlay(window, cx);
                if let Some(like) = like {
                    window.focus(&like, cx);
                }
                cx.stop_propagation();
                return;
            }
            if tab && matches!(overlay, Overlay::SignInPrompt(_)) {
                // The prompt itself takes no Tab stop: Tab reaches its Sign in, and Tab from
                // there, or Shift+Tab from either, moves on into the page.
                let on_prompt = self.overlay_focus.is_focused(window);
                if on_prompt {
                    self.move_overlay_focus(false, window, cx);
                }
                if !on_prompt || modifiers.shift {
                    self.move_keyboard_focus(modifiers.shift, window, cx);
                }
                cx.stop_propagation();
                return;
            }
            if matches!(overlay, Overlay::Settings)
                && !modifiers.modified()
                && matches!(key, "up" | "down")
                && let Some(category) = self.focused_settings_category(window)
            {
                self.step_settings_category(key == "up", category, window, cx);
                cx.stop_propagation();
                return;
            }
            let menu = overlay.is_menu();
            if !modifiers.control
                && !modifiers.alt
                && !modifiers.platform
                && (key == "tab" || (menu && matches!(key, "up" | "down" | "home" | "end")))
            {
                if matches!(key, "home" | "end") {
                    window.focus(self.focus_scope(window), cx);
                }
                self.move_overlay_focus(modifiers.shift || matches!(key, "up" | "end"), window, cx);
                cx.stop_propagation();
            } else if !modifiers.modified() {
                self.scroll_by_key(key, window, cx);
            }
            return;
        }
        if tab {
            // A confirmation can cover the next tab stop. Keep Undo and similar actions reachable.
            if self
                .toast
                .as_ref()
                .is_some_and(|toast| toast.action.is_none())
            {
                self.dismiss_toast(cx);
            }
            if self.fullscreen_controls.is_some() && !self.player_bar_shown {
                // The bar's Tab stops return with the frame this key requested.
                let reverse = modifiers.shift;
                cx.on_next_frame(window, move |_, window, cx| {
                    cx.on_next_frame(window, move |view, window, cx| {
                        if view.player_bar_shown
                            && view.is_player_fullscreen(window)
                            && view.overlay.is_none()
                        {
                            view.move_keyboard_focus(reverse, window, cx);
                        }
                    });
                });
            } else {
                self.move_keyboard_focus(modifiers.shift, window, cx);
            }
            cx.stop_propagation();
            return;
        }
        // Only a sign-in prompt that Tab has left can still be open here. As a click on the page
        // would, going to another page or to search closes it.
        let editing_text = Self::editing_text(window);
        if (secondary && key == "k") || (key == "/" && !modifiers.modified() && !editing_text) {
            if self.is_player_fullscreen(window) {
                self.toggle_video_fullscreen(window, cx);
            }
            if !self.search_covered(window) {
                self.close_overlay(window, cx);
                self.open_search(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if secondary
            && key == "f"
            && !self.player_open
            && !self.is_player_fullscreen(window)
            && self.can_find_in_playlist()
        {
            self.close_overlay(window, cx);
            self.open_playlist_find(window, cx);
            cx.stop_propagation();
            return;
        }
        if secondary && key == "r" {
            self.reload_current_page(cx);
            return;
        }
        if modifiers.alt
            && !modifiers.control
            && !modifiers.platform
            && !modifiers.function
            && !modifiers.shift
            && matches!(key, "left" | "right")
        {
            let direction = if key == "left" {
                NavigationDirection::Back
            } else {
                NavigationDirection::Forward
            };
            self.close_overlay(window, cx);
            self.navigate_history(direction, cx);
            return;
        }
        if editing_text {
            return;
        }
        if !modifiers.modified()
            && let Some(go) = self.go_chord.press(key, Instant::now())
        {
            if go.is_some() {
                self.close_overlay(window, cx);
            }
            match go {
                Some(GoTo::Home) => self.navigate(Route::Home, cx),
                Some(GoTo::Explore) => self.navigate(Route::Explore, cx),
                Some(GoTo::Library) => self.navigate(Route::Saved, cx),
                Some(GoTo::Settings) => self.open_overlay(Overlay::Settings, window, cx),
                None => {}
            }
            return;
        }
        if !modifiers.modified() && self.scroll_by_key(key, window, cx) {
            return;
        }
        if self.playback_key(event, cx) || !modifiers.is_subset_of(&Modifiers::shift()) {
            return;
        }
        // Linux reports Shift+= as "+" and Shift+/ as "?" without Shift; other
        // platforms may keep the base key and the modifier.
        match (key, modifiers.shift) {
            ("+", _) | ("=", true) => {
                if let Some(track) = self.library.queue.current().cloned() {
                    self.toggle_like(&track, cx);
                }
            }
            ("_", _) | ("-", true) => self.dislike_playing(window, cx),
            ("f", false) => {
                if self.player_open {
                    self.close_overlay(window, cx);
                }
                self.toggle_video_fullscreen(window, cx);
            }
            ("q", false) => {
                if self.player_open || self.library.queue.current().is_some() {
                    self.close_overlay(window, cx);
                }
                self.toggle_player_page(cx);
            }
            ("escape", false) => {
                if matches!(
                    self.overlay_kind(),
                    Some(Overlay::SettingChoices(..) | Overlay::ClearHistory(_))
                ) {
                    self.close_settings_menu(window, cx);
                    return;
                }
                if self.overlay.is_some() {
                    self.close_overlay(window, cx);
                    return;
                }
                if self.autoplay_notice_open {
                    self.autoplay_notice_open = false;
                    cx.notify();
                    return;
                }
                if self.stats_open {
                    self.toggle_stats(cx);
                    return;
                }
                if self.guide_drawer {
                    self.close_guide_drawer(window, cx);
                    return;
                }
                if self.cancel_drag(window, cx) {
                    cx.notify();
                    return;
                }
                if self.is_player_fullscreen(window) {
                    self.toggle_video_fullscreen(window, cx);
                    return;
                }
                if self.player_open && self.mobile_layout && self.player_page.sheet_open {
                    self.set_sheet(false, cx);
                    return;
                }
                if self.playlist_find.is_some() {
                    self.close_playlist_find(window, cx);
                    return;
                }
                if self.player_open {
                    self.close_player_page();
                    cx.notify();
                    return;
                }
                self.clear_selection(cx);
            }
            ("?", _) | ("/", true) => self.open_overlay(Overlay::Help, window, cx),
            _ => {}
        }
    }

    pub(super) fn playback_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let secondary = modifiers == Modifiers::secondary_key(cx);
        match (key, modifiers.shift) {
            ("right", _) if secondary => self.skip_next(cx),
            ("left", _) if secondary => self.previous(cx),
            ("right", _) if modifiers == Modifiers::control_shift() => self.seek_by(1., cx),
            ("left", _) if modifiers == Modifiers::control_shift() => self.seek_by(-1., cx),
            _ if !modifiers.is_subset_of(&Modifiers::shift()) => return false,
            (";", false) => self.toggle_play(cx),
            ("j", false) | ("n", true) => self.skip_next(cx),
            ("k", false) | ("p", true) => self.previous(cx),
            ("right", false) => self.seek_by(5., cx),
            ("left", false) => self.seek_by(-5., cx),
            ("right", true) | ("l", false) => self.seek_by(10., cx),
            ("left", true) | ("h", false) => self.seek_by(-10., cx),
            ("l", true) => self.seek_by(1., cx),
            ("h", true) => self.seek_by(-1., cx),
            ("=", false) => self.step_volume(10., cx),
            ("-", false) => self.step_volume(-10., cx),
            ("m", false) => self.toggle_mute(cx),
            ("r", false) => self.cycle_repeat(cx),
            ("s", false) => self.shuffle_queue(cx),
            ("c", false) => {
                if self.has_captions() {
                    self.toggle_captions(cx);
                }
            }
            (digit, false) if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() => {
                self.seek_percent(digit.as_bytes()[0] - b'0', cx);
            }
            (">", _) | (".", true) => self.step_playback_speed(true, cx),
            ("<", _) | (",", true) => self.step_playback_speed(false, cx),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{GoChord, GoTo};
    use std::time::{Duration, Instant};

    #[test]
    fn playback_speed_steps_through_presets_and_clamps_at_ends() {
        use crate::player::PlaybackSpeed;

        let mut speed = PlaybackSpeed::default();
        for expected in [1.25, 1.5, 1.75, 2., 2.] {
            speed = speed.step(true);
            assert_eq!(f64::from(speed), expected);
        }
        for expected in [1.75, 1.5, 1.25, 1., 0.75, 0.5, 0.25, 0.25] {
            speed = speed.step(false);
            assert_eq!(f64::from(speed), expected);
        }
    }

    #[test]
    fn readme_tables_match_the_shortcut_sheet() {
        for (section, rows) in super::SHORTCUTS {
            let rows: String = rows
                .iter()
                .map(|(action, keys)| format!("| {keys} | {action} |\n"))
                .collect();
            let table = format!("### {section}\n\n| Key | Action |\n| --- | --- |\n{rows}\n");
            assert!(
                include_str!("../../README.md").contains(&table),
                "Update the README shortcut table to:\n{table}"
            );
        }
    }

    #[test]
    fn g_then_a_key_navigates_only_within_the_webs_window() {
        let start = Instant::now();
        let mut chord = GoChord::default();
        assert_eq!(chord.press("h", start), None, "a bare H still seeks");
        for (key, target) in [
            ("h", GoTo::Home),
            ("e", GoTo::Explore),
            ("l", GoTo::Library),
            (",", GoTo::Settings),
        ] {
            assert_eq!(chord.press("g", start), Some(None));
            let soon = start + Duration::from_millis(1400);
            assert_eq!(chord.press(key, soon), Some(Some(target)));
            assert_eq!(chord.press(key, soon), None, "the chord is used up");
        }
        // The web dropped a G held for 1.6 s before L.
        assert_eq!(chord.press("g", start), Some(None));
        assert_eq!(chord.press("l", start + Duration::from_millis(1600)), None);
        // Any other key cancels the chord and acts on its own.
        assert_eq!(chord.press("g", start), Some(None));
        assert_eq!(chord.press("j", start), None);
        assert_eq!(chord.press("h", start), None);
    }
}
