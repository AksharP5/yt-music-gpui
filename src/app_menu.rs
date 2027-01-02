//! The macOS menu bar and Dock menu, with the app and window commands every Mac app answers to.

use crate::app::{MenuCommand, menu_command};
use crate::input;
use gpui::{App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, actions};

const README_URL: &str = "https://github.com/AksharP5/yt-music-gpui#readme";
const NEW_ISSUE_URL: &str = "https://github.com/AksharP5/yt-music-gpui/issues/new";

actions!(
    app_menu,
    [
        About,
        CheckForUpdates,
        Settings,
        Hide,
        HideOthers,
        ShowAll,
        Quit,
        PlayPause,
        Next,
        Previous,
        VolumeUp,
        VolumeDown,
        Mute,
        Faster,
        Slower,
        NormalSpeed,
        Shuffle,
        Repeat,
        DismissQueue,
        Minimize,
        Zoom,
        MiniPlayer,
        ToggleFullScreen,
        CloseWindow,
        KeyboardShortcuts,
        OpenReadme,
        ReportIssue,
    ]
);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &About, cx| menu_command(MenuCommand::About, cx));
    cx.on_action(|_: &CheckForUpdates, cx| menu_command(MenuCommand::CheckForUpdates, cx));
    cx.on_action(|_: &Settings, cx| menu_command(MenuCommand::Settings, cx));
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &PlayPause, cx| menu_command(MenuCommand::PlayPause, cx));
    cx.on_action(|_: &Next, cx| menu_command(MenuCommand::Next, cx));
    cx.on_action(|_: &Previous, cx| menu_command(MenuCommand::Previous, cx));
    cx.on_action(|_: &VolumeUp, cx| menu_command(MenuCommand::VolumeUp, cx));
    cx.on_action(|_: &VolumeDown, cx| menu_command(MenuCommand::VolumeDown, cx));
    cx.on_action(|_: &Mute, cx| menu_command(MenuCommand::Mute, cx));
    cx.on_action(|_: &Faster, cx| menu_command(MenuCommand::Faster, cx));
    cx.on_action(|_: &Slower, cx| menu_command(MenuCommand::Slower, cx));
    cx.on_action(|_: &NormalSpeed, cx| menu_command(MenuCommand::NormalSpeed, cx));
    cx.on_action(|_: &Shuffle, cx| menu_command(MenuCommand::Shuffle, cx));
    cx.on_action(|_: &Repeat, cx| menu_command(MenuCommand::Repeat, cx));
    cx.on_action(|_: &DismissQueue, cx| menu_command(MenuCommand::DismissQueue, cx));
    cx.on_action(|_: &Minimize, cx| with_window(cx, |window, _| window.minimize_window()));
    cx.on_action(|_: &Zoom, cx| with_main_window(cx, |window, _| window.zoom_window()));
    cx.on_action(|_: &MiniPlayer, cx| menu_command(MenuCommand::MiniPlayer, cx));
    cx.on_action(|_: &ToggleFullScreen, cx| {
        with_main_window(cx, |window, _| window.toggle_fullscreen())
    });
    // As its close button does: the app keeps playing, and the Dock opens it again.
    cx.on_action(|_: &CloseWindow, cx| with_window(cx, crate::app::close_window));
    cx.on_action(|_: &KeyboardShortcuts, cx| menu_command(MenuCommand::KeyboardShortcuts, cx));
    cx.on_action(|_: &OpenReadme, cx| cx.open_url(README_URL));
    cx.on_action(|_: &ReportIssue, cx| cx.open_url(NEW_ISSUE_URL));
    cx.bind_keys(bindings());
    cx.set_menus(menus());
    cx.set_dock_menu(playback_items().into());
}

fn menus() -> [Menu; 5] {
    [
        // macOS titles the first menu with the app's name.
        Menu::new("YouTube Music").items([
            MenuItem::action("About YouTube Music", About),
            MenuItem::action("Check for Updates…", CheckForUpdates),
            MenuItem::separator(),
            MenuItem::action("Settings…", Settings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide YouTube Music", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit YouTube Music", Quit),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("Controls").items(playback_items().into_iter().chain([
            MenuItem::separator(),
            MenuItem::action("Volume Up", VolumeUp),
            MenuItem::action("Volume Down", VolumeDown),
            MenuItem::action("Mute", Mute),
            MenuItem::separator(),
            MenuItem::action("Faster", Faster),
            MenuItem::action("Slower", Slower),
            MenuItem::action("Normal Speed", NormalSpeed),
            MenuItem::separator(),
            MenuItem::action("Shuffle", Shuffle),
            MenuItem::action("Repeat", Repeat),
            MenuItem::separator(),
            MenuItem::action("Dismiss Queue", DismissQueue),
        ])),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
            MenuItem::separator(),
            MenuItem::action("Mini Player", MiniPlayer),
            MenuItem::separator(),
            MenuItem::action("Close", CloseWindow),
        ]),
        Menu::new("Help").items([
            MenuItem::action("Keyboard Shortcuts", KeyboardShortcuts),
            MenuItem::separator(),
            MenuItem::action("README", OpenReadme),
            MenuItem::action("Report an Issue on GitHub", ReportIssue),
        ]),
    ]
}

fn playback_items() -> [MenuItem; 3] {
    [
        MenuItem::action("Play/Pause", PlayPause),
        MenuItem::action("Next", Next),
        MenuItem::action("Previous", Previous),
    ]
}

fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-,", Settings, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-right", Next, Some("Music")),
        KeyBinding::new("cmd-left", Previous, Some("Music")),
        KeyBinding::new("cmd-up", VolumeUp, Some("Music")),
        KeyBinding::new("cmd-down", VolumeDown, Some("Music")),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-shift-m", MiniPlayer, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
    ]
}

/// The mini player keeps its size.
fn with_main_window(cx: &mut App, action: impl FnOnce(&mut gpui::Window, &mut App) + 'static) {
    with_window(cx, |window, cx| {
        if window.root::<crate::app::Music>().flatten().is_some() {
            action(window, cx);
        }
    });
}

/// The app has one window; it is the one to act on even before the app becomes active.
fn with_window(cx: &mut App, action: impl FnOnce(&mut gpui::Window, &mut App) + 'static) {
    // GPUI runs actions inside an update of the active window, which a nested update of that window would fail.
    cx.defer(|cx| {
        if let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied())
            && let Err(error) = window.update(cx, |_, window, cx| action(window, cx))
        {
            eprintln!("Could not reach the window: {error:#}");
        }
    });
}

#[cfg(test)]
mod tests {
    use gpui::{KeyContext, Keymap, Keystroke};

    #[test]
    fn controls_and_help_offer_commands_without_claiming_typing_keys() {
        let menus = super::menus();
        let keys = Keymap::new(super::bindings());
        for (menu, label, expected) in [
            ("Controls", "Mute", "app_menu::Mute"),
            ("Controls", "Faster", "app_menu::Faster"),
            ("Controls", "Slower", "app_menu::Slower"),
            ("Controls", "Normal Speed", "app_menu::NormalSpeed"),
            ("Controls", "Dismiss Queue", "app_menu::DismissQueue"),
            ("Help", "Keyboard Shortcuts", "app_menu::KeyboardShortcuts"),
        ] {
            let menu = menus.iter().find(|item| item.name == menu).unwrap();
            let action = menu
                .items
                .iter()
                .find_map(|item| match item {
                    gpui::MenuItem::Action {
                        name,
                        action,
                        disabled: false,
                        ..
                    } if name == label => Some(action.as_ref()),
                    _ => None,
                })
                .unwrap();
            assert_eq!(action.name(), expected, "{label}");
            assert!(keys.bindings_for_action(action).next().is_none(), "{label}");
        }
    }

    fn first_action(keys: &'static str, context: &[KeyContext]) -> Option<String> {
        let mut bindings = crate::input::bindings();
        bindings.extend(super::bindings());
        let keymap = Keymap::new(bindings);
        let (bindings, _) = keymap.bindings_for_input(&[Keystroke::parse(keys).unwrap()], context);
        bindings
            .first()
            .map(|binding| binding.action().name().to_owned())
    }

    #[test]
    fn mac_app_window_and_playback_keys_reach_their_commands_outside_text() {
        let page = [KeyContext::parse("Music").unwrap()];
        for (keys, expected) in [
            ("cmd-,", "app_menu::Settings"),
            ("cmd-h", "app_menu::Hide"),
            ("alt-cmd-h", "app_menu::HideOthers"),
            ("cmd-q", "app_menu::Quit"),
            ("cmd-right", "app_menu::Next"),
            ("cmd-left", "app_menu::Previous"),
            ("cmd-up", "app_menu::VolumeUp"),
            ("cmd-down", "app_menu::VolumeDown"),
            ("cmd-m", "app_menu::Minimize"),
            ("cmd-shift-m", "app_menu::MiniPlayer"),
            ("ctrl-cmd-f", "app_menu::ToggleFullScreen"),
            ("cmd-w", "app_menu::CloseWindow"),
        ] {
            assert_eq!(
                first_action(keys, &page).as_deref(),
                Some(expected),
                "{keys}"
            );
        }
    }

    #[test]
    fn a_text_field_keeps_its_line_keys_and_the_app_keys_still_work_there() {
        let field = [
            KeyContext::parse("Music").unwrap(),
            KeyContext::parse("SearchInput").unwrap(),
        ];
        for (keys, expected) in [
            ("cmd-left", "text_input::LineLeft"),
            ("cmd-right", "text_input::LineRight"),
            ("cmd-up", "text_input::TextStart"),
            ("cmd-down", "text_input::TextEnd"),
            ("cmd-x", "text_input::Cut"),
            ("cmd-c", "text_input::Copy"),
            ("cmd-v", "text_input::Paste"),
            ("cmd-a", "text_input::SelectAll"),
            ("cmd-z", "text_input::Undo"),
            ("cmd-shift-z", "text_input::Redo"),
            ("cmd-,", "app_menu::Settings"),
            ("cmd-q", "app_menu::Quit"),
            ("cmd-w", "app_menu::CloseWindow"),
        ] {
            assert_eq!(
                first_action(keys, &field).as_deref(),
                Some(expected),
                "{keys}"
            );
        }
    }
}
