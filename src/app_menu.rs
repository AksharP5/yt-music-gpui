//! The macOS menu bar, with the app and window commands every Mac app answers to.

use gpui::{App, KeyBinding, Menu, MenuItem, SystemMenuType, actions};

actions!(
    app_menu,
    [Hide, HideOthers, ShowAll, Quit, Minimize, Zoom, CloseWindow]
);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Minimize, cx| with_window(cx, |window, _| window.minimize_window()));
    cx.on_action(|_: &Zoom, cx| with_window(cx, |window, _| window.zoom_window()));
    // As its close button does: the app keeps playing, and the Dock opens it again.
    cx.on_action(|_: &CloseWindow, cx| with_window(cx, crate::app::close_window));
    cx.bind_keys(bindings());
    cx.set_menus([
        // macOS titles the first menu with the app's name.
        Menu::new("YouTube Music").items([
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide YouTube Music", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit YouTube Music", Quit),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
            MenuItem::separator(),
            MenuItem::action("Close", CloseWindow),
        ]),
    ]);
}

fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
    ]
}

/// The app has one window; it is the one to act on even before the app becomes active.
fn with_window(cx: &mut App, action: impl FnOnce(&mut gpui::Window, &mut App)) {
    if let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) {
        let _ = window.update(cx, |_, window, cx| action(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use gpui::{KeyContext, Keymap, Keystroke};

    #[test]
    fn mac_window_and_app_keys_reach_their_commands_from_any_focus() {
        let keymap = Keymap::new(super::bindings());
        let field = [
            KeyContext::parse("Music").unwrap(),
            KeyContext::parse("SearchInput").unwrap(),
        ];
        for (keys, expected) in [
            ("cmd-h", "Hide"),
            ("alt-cmd-h", "HideOthers"),
            ("cmd-q", "Quit"),
            ("cmd-m", "Minimize"),
            ("cmd-w", "CloseWindow"),
        ] {
            let (bindings, _) =
                keymap.bindings_for_input(&[Keystroke::parse(keys).unwrap()], &field);
            assert_eq!(
                bindings.first().map(|binding| binding.action().name()),
                Some(format!("app_menu::{expected}").as_str()),
                "{keys}"
            );
        }
    }
}
