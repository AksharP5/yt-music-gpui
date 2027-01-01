//! Ctrl zoom, on top of the desktop's text size.

use super::*;
use anyhow::Context as _;

const LEVELS: [u16; 9] = [75, 80, 90, 100, 110, 125, 150, 175, 200];
const FILE: &str = "zoom.json";

/// Percent of the usual size.
struct Zoom(u16);

impl Global for Zoom {}

/// Runs before the first window opens, which then never shows at another size.
pub(super) fn restore(cx: &mut App) {
    let saved = crate::dirs::data()
        .and_then(|directory| std::fs::read(directory.join(FILE)).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    if let Some(zoom) = saved.filter(|zoom| LEVELS.contains(zoom)) {
        cx.set_global(Zoom(zoom));
        gpui_linux::set_interface_zoom(f32::from(zoom) / 100.);
    }
}

/// The level a key press picks, which stays put at either end.
fn level(keystroke: &Keystroke, zoom: u16) -> Option<u16> {
    let modifiers = keystroke.modifiers;
    if !modifiers.control || !modifiers.is_subset_of(&Modifiers::control_shift()) {
        return None;
    }
    let level = match (keystroke.key.as_str(), modifiers.shift) {
        ("=" | "+" | "add", _) => LEVELS.into_iter().find(|level| *level > zoom),
        ("-" | "subtract", false) => LEVELS.into_iter().rfind(|level| *level < zoom),
        // A French keyboard's 0 key types "à".
        ("0" | "agrave", false) => Some(100),
        _ => return None,
    };
    Some(level.unwrap_or(zoom))
}

impl Music {
    pub(super) fn zoom_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let current = cx.try_global::<Zoom>().map_or(100, |zoom| zoom.0);
        let Some(zoom) = level(&event.keystroke, current) else {
            return false;
        };
        if zoom != current {
            cx.set_global(Zoom(zoom));
            cx.spawn(async move |_, _| gpui_linux::set_interface_zoom(f32::from(zoom) / 100.))
                .detach();
            let written = crate::dirs::data()
                .context("Could not find your user data directory")
                .and_then(|directory| lifecycle::write_saved(&directory, FILE, &zoom));
            if let Err(error) = written {
                eprintln!("Could not remember the zoom: {error:#}");
            }
        }
        self.show_toast(format!("Zoom {zoom}%"), cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{Keystroke, level};

    #[test]
    fn only_ctrl_zooms_and_it_stops_at_either_end() {
        let press = |keys, zoom| level(&Keystroke::parse(keys).unwrap(), zoom);
        assert_eq!(press("ctrl-=", 100), Some(110));
        assert_eq!(press("ctrl-+", 110), Some(125));
        assert_eq!(press("ctrl--", 100), Some(90));
        assert_eq!(press("ctrl-0", 175), Some(100));
        assert_eq!(press("ctrl-add", 100), Some(110));
        assert_eq!(press("ctrl-subtract", 100), Some(90));
        assert_eq!(press("ctrl-agrave", 175), Some(100));
        assert_eq!(press("ctrl-=", 200), Some(200));
        assert_eq!(press("ctrl--", 75), Some(75));
        // Volume, Like and Dislike.
        for keys in ["=", "-", "+", "_", "shift-=", "shift--"] {
            assert_eq!(press(keys, 100), None, "{keys}");
        }
    }
}
