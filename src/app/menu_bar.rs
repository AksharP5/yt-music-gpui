//! While the window is closed, a menu bar icon offers playback controls, Show and Quit
//! beside the Dock icon. It leaves the menu bar once the window opens again.

use gpui::{App, Global};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject},
    sel,
};
use objc2_app_kit::{
    NSApplication, NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength,
};
use objc2_foundation::{NSCopying, NSSize, NSString};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) struct Controls {
    pub playing: bool,
    pub can_play_pause: bool,
    pub can_go_next: bool,
    pub can_go_previous: bool,
}

enum Command {
    PlayPause,
    Next,
    Previous,
    Show,
    Quit,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Target does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "YTMusicMenuBarTarget"]
    #[ivars = async_channel::Sender<Command>]
    struct Target;

    impl Target {
        #[unsafe(method(playPause:))]
        fn play_pause(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().try_send(Command::PlayPause);
        }

        #[unsafe(method(next:))]
        fn next(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().try_send(Command::Next);
        }

        #[unsafe(method(previous:))]
        fn previous(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().try_send(Command::Previous);
        }

        #[unsafe(method(show:))]
        fn show(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().try_send(Command::Show);
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().try_send(Command::Quit);
        }
    }
);

/// Updates the playback entries in the active menu bar item on the main thread.
#[derive(Clone)]
pub(in crate::app) struct MenuBarControls {
    play_pause: Retained<NSMenuItem>,
    next: Retained<NSMenuItem>,
    previous: Retained<NSMenuItem>,
    state: Rc<Cell<Controls>>,
}

impl MenuBarControls {
    pub(in crate::app) fn update(&self, controls: Controls) {
        if self.state.get() == controls {
            return;
        }
        self.state.set(controls);
        apply(&self.play_pause, &self.next, &self.previous, controls);
    }
}

/// Menu items hold their target weakly, so this keeps it alive with the icon.
pub(in crate::app) struct MenuBarItem {
    pub(in crate::app) item: Retained<NSStatusItem>,
    controls: MenuBarControls,
    _target: Retained<Target>,
}

impl Global for MenuBarItem {}

impl Drop for MenuBarItem {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

pub(in crate::app) fn show(controls: Controls, cx: &mut App) -> Option<MenuBarControls> {
    let mtm = MainThreadMarker::new()?;
    if let Some(bar) = cx.try_global::<MenuBarItem>() {
        bar.controls.update(controls);
        return Some(bar.controls.clone());
    }
    // Menu actions only queue a command: showing the window removes the icon and its target.
    let (commands, received) = async_channel::unbounded();
    let target: Retained<Target> = {
        let this = Target::alloc(mtm).set_ivars(commands);
        // SAFETY: NSObject's init returns the initialized object.
        unsafe { msg_send![super(this), init] }
    };
    let bar = NSStatusBar::systemStatusBar();
    let item = bar.statusItemWithLength(NSVariableStatusItemLength);
    if let Some(button) = item.button(mtm) {
        button.setImage(icon(bar.thickness(), mtm).as_deref());
    }
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    let play_pause = entry("Play", sel!(playPause:), &target, mtm);
    let next = entry("Next", sel!(next:), &target, mtm);
    let previous = entry("Previous", sel!(previous:), &target, mtm);
    apply(&play_pause, &next, &previous, controls);
    menu.addItem(&play_pause);
    menu.addItem(&next);
    menu.addItem(&previous);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&entry("Show YouTube Music", sel!(show:), &target, mtm));
    menu.addItem(&entry("Quit YouTube Music", sel!(quit:), &target, mtm));
    item.setMenu(Some(&menu));
    let handle = MenuBarControls {
        play_pause,
        next,
        previous,
        state: Rc::new(Cell::new(controls)),
    };
    cx.set_global(MenuBarItem {
        item,
        controls: handle.clone(),
        _target: target,
    });
    // Ends when the icon goes away and drops its target's sender.
    cx.spawn(async move |cx| {
        while let Ok(command) = received.recv().await {
            match command {
                Command::PlayPause => {
                    cx.update(|cx| super::menu_command(super::MenuCommand::PlayPause, cx))
                }
                Command::Next => cx.update(|cx| super::menu_command(super::MenuCommand::Next, cx)),
                Command::Previous => {
                    cx.update(|cx| super::menu_command(super::MenuCommand::Previous, cx))
                }
                Command::Show => cx.update(super::reopen),
                Command::Quit => cx.update(|cx| cx.quit()),
            }
        }
    })
    .detach();
    Some(handle)
}

pub(in crate::app) fn hide(cx: &mut App) {
    if cx.has_global::<MenuBarItem>() {
        cx.remove_global::<MenuBarItem>();
    }
}

fn entry(
    title: &str,
    action: objc2::runtime::Sel,
    target: &Target,
    mtm: MainThreadMarker,
) -> Retained<NSMenuItem> {
    // SAFETY: Target answers each menu selector with an optional sender.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::new(),
        )
    };
    // SAFETY: the target is a Target, which MenuBarItem keeps alive with the menu.
    unsafe { item.setTarget(Some(target)) };
    item
}

fn apply(play_pause: &NSMenuItem, next: &NSMenuItem, previous: &NSMenuItem, controls: Controls) {
    play_pause.setTitle(&NSString::from_str(if controls.playing {
        "Pause"
    } else {
        "Play"
    }));
    play_pause.setEnabled(controls.can_play_pause);
    next.setEnabled(controls.can_go_next);
    previous.setEnabled(controls.can_go_previous);
}

/// The app's own icon, the one the Dock shows, at menu bar height.
fn icon(side: f64, mtm: MainThreadMarker) -> Option<Retained<NSImage>> {
    // A copy, so resizing it leaves the Dock icon alone.
    let image = NSApplication::sharedApplication(mtm)
        .applicationIconImage()?
        .copy();
    image.setSize(NSSize::new(side, side));
    image.setAccessibilityDescription(Some(&NSString::from_str("YouTube Music")));
    Some(image)
}
