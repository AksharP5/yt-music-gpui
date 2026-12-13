//! While the window is closed, a menu bar icon offers Show and Quit beside the Dock icon.
//! It leaves the menu bar once the window opens again.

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

enum Command {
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

/// Menu items hold their target weakly, so this keeps it alive with the icon.
pub(in crate::app) struct MenuBarItem {
    pub(in crate::app) item: Retained<NSStatusItem>,
    _target: Retained<Target>,
}

impl Global for MenuBarItem {}

impl Drop for MenuBarItem {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

pub(in crate::app) fn show(cx: &mut App) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if cx.has_global::<MenuBarItem>() {
        return;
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
    for (title, action) in [
        ("Show YouTube Music", sel!(show:)),
        ("Quit YouTube Music", sel!(quit:)),
    ] {
        // SAFETY: Target answers both selectors with an optional sender.
        let entry = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::new(),
            )
        };
        // SAFETY: the target is a Target, which MenuBarItem keeps alive with the menu.
        unsafe { entry.setTarget(Some(&target)) };
        menu.addItem(&entry);
    }
    item.setMenu(Some(&menu));
    cx.set_global(MenuBarItem {
        item,
        _target: target,
    });
    // Ends when the icon goes away and drops its target's sender.
    cx.spawn(async move |cx| {
        while let Ok(command) = received.recv().await {
            match command {
                Command::Show => cx.update(super::reopen),
                Command::Quit => cx.update(|cx| cx.quit()),
            }
        }
    })
    .detach();
}

pub(in crate::app) fn hide(cx: &mut App) {
    if cx.has_global::<MenuBarItem>() {
        cx.remove_global::<MenuBarItem>();
    }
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
