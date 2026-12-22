//! The macOS menu bar icon through real AppKit. AppKit needs the main thread, which libtest never
//! gives a test, so this target runs without the harness and follows its filters by hand.

const NAME: &str = "menu_bar::show_and_quit_through_the_status_item";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // As under libtest: this test is not ignored, and a name filter must match it.
    let filtered = args.iter().any(|arg| arg == "--ignored")
        || args
            .iter()
            .any(|arg| !arg.starts_with('-') && !NAME.contains(arg.as_str()));
    if filtered {
        return;
    }
    if args.iter().any(|arg| arg == "--list") {
        println!("{NAME}: test");
        return;
    }
    #[cfg(target_os = "macos")]
    app::run();
    #[cfg(not(target_os = "macos"))]
    println!("{NAME}: not run, the menu bar icon is macOS only");
}

#[cfg(target_os = "macos")]
#[path = "../src/app"]
mod app {
    mod menu_bar;

    use gpui::{App, AsyncApp};
    use objc2::{MainThreadMarker, rc::Retained};
    use objc2_app_kit::NSStatusItem;
    use std::{
        cell::{Cell, RefCell},
        process::exit,
        thread,
        time::Duration,
    };

    #[derive(Debug, PartialEq, Eq)]
    pub enum MenuCommand {
        PlayPause,
        Next,
        Previous,
    }

    thread_local! {
        static SHOWN: Cell<u32> = const { Cell::new(0) };
        static QUIT_EXPECTED: Cell<bool> = const { Cell::new(false) };
        static COMMANDS: RefCell<Vec<MenuCommand>> = const { RefCell::new(Vec::new()) };
    }

    pub fn menu_command(command: MenuCommand, _cx: &mut App) {
        COMMANDS.with(|commands| commands.borrow_mut().push(command));
    }

    /// Stands in for lifecycle's reopen, which opens the window and so hides the icon.
    pub fn reopen(cx: &mut App) {
        SHOWN.set(SHOWN.get() + 1);
        menu_bar::hide(cx);
    }

    fn check(passed: bool, failure: &str) {
        if !passed {
            eprintln!("{}: {failure}", super::NAME);
            exit(1);
        }
    }

    fn icon(cx: &mut AsyncApp) -> Option<Retained<NSStatusItem>> {
        cx.update(|cx| {
            cx.try_global::<menu_bar::MenuBarItem>()
                .map(|bar| bar.item.clone())
        })
    }

    async fn check_icon(cx: &mut AsyncApp, mtm: MainThreadMarker) {
        let playing = menu_bar::Controls {
            playing: true,
            can_play_pause: true,
            can_go_next: true,
            can_go_previous: false,
        };
        let Some(controls) = cx.update(|cx| menu_bar::show(playing, cx)) else {
            return check(false, "closing the window returned no menu bar handle");
        };
        let Some(item) = icon(cx) else {
            return check(false, "closing the window adds no icon");
        };
        cx.update(|cx| menu_bar::show(playing, cx));
        check(
            icon(cx).is_some_and(|again| std::ptr::eq(&*item, &*again)),
            "showing twice adds a second icon",
        );
        check(
            item.statusBar().is_some() && item.isVisible(),
            "the icon is not in the menu bar",
        );
        check(
            item.button(mtm)
                .is_some_and(|button| button.image().is_some()),
            "the icon has no image",
        );
        let Some(menu) = item.menu(mtm) else {
            return check(false, "the icon has no menu");
        };
        let snapshot = || -> Vec<(String, bool, bool)> {
            // Validates each item against its target, as opening the menu does.
            menu.update();
            (0..menu.numberOfItems())
                .filter_map(|index| menu.itemAtIndex(index))
                .map(|entry| {
                    (
                        entry.title().to_string(),
                        entry.isEnabled(),
                        entry.isSeparatorItem(),
                    )
                })
                .collect()
        };
        let entries = snapshot();
        check(
            entries
                == [
                    ("Pause".to_owned(), true, false),
                    ("Next".to_owned(), true, false),
                    ("Previous".to_owned(), false, false),
                    (String::new(), false, true),
                    ("Show YouTube Music".to_owned(), true, false),
                    ("Quit YouTube Music".to_owned(), true, false),
                ],
            &format!("the menu offers {entries:?}"),
        );

        let paused = menu_bar::Controls {
            playing: false,
            can_play_pause: true,
            can_go_next: false,
            can_go_previous: true,
        };
        controls.update(paused);
        let entries = snapshot();
        check(
            entries
                == [
                    ("Play".to_owned(), true, false),
                    ("Next".to_owned(), false, false),
                    ("Previous".to_owned(), true, false),
                    (String::new(), false, true),
                    ("Show YouTube Music".to_owned(), true, false),
                    ("Quit YouTube Music".to_owned(), true, false),
                ],
            &format!("the updated menu offers {entries:?}"),
        );

        controls.update(menu_bar::Controls {
            playing: true,
            can_play_pause: true,
            can_go_next: true,
            can_go_previous: true,
        });
        menu.update();
        menu.performActionForItemAtIndex(0);
        menu.performActionForItemAtIndex(1);
        menu.performActionForItemAtIndex(2);
        while COMMANDS.with(|commands| commands.borrow().len()) < 3 {
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        COMMANDS.with(|commands| {
            check(
                *commands.borrow()
                    == [
                        MenuCommand::PlayPause,
                        MenuCommand::Next,
                        MenuCommand::Previous,
                    ],
                &format!("playback items sent {:?}", *commands.borrow()),
            );
        });

        menu.performActionForItemAtIndex(4);
        while SHOWN.get() == 0 {
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        // AppKit keeps an item's statusBar after removeStatusItem, so the global is the signal.
        check(icon(cx).is_none(), "Show leaves the icon in the menu bar");

        cx.update(|cx| menu_bar::show(playing, cx));
        let Some(again) = icon(cx) else {
            return check(false, "closing the window again adds no icon");
        };
        check(
            !std::ptr::eq(&*item, &*again) && again.statusBar().is_some(),
            "the icon does not come back",
        );
        let Some(menu) = again.menu(mtm) else {
            return check(false, "the icon comes back without its menu");
        };
        QUIT_EXPECTED.set(true);
        menu.performActionForItemAtIndex(5);
    }

    pub fn run() {
        // A hang, or a Quit that never quits, fails instead of stalling the suite.
        thread::spawn(|| {
            thread::sleep(Duration::from_secs(60));
            eprintln!("{}: timed out", super::NAME);
            exit(1);
        });
        gpui_platform::application().run(|cx| {
            cx.on_app_quit(|_| {
                check(QUIT_EXPECTED.get(), "the app quit before Quit was chosen");
                check(SHOWN.get() == 1, "Show reopened the window more than once");
                println!("{}: passed", super::NAME);
                async {}
            })
            .detach();
            cx.spawn(async |cx| {
                let Some(mtm) = MainThreadMarker::new() else {
                    return check(false, "GPUI ran off the main thread");
                };
                check_icon(cx, mtm).await;
            })
            .detach();
        });
        check(false, "the app stopped without quitting");
    }
}
