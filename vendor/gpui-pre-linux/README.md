# GPUI on Linux

This is the manifest, license and source from [gpui-pre-linux 0.3.13](https://crates.io/crates/gpui-pre-linux/0.3.13).
The crate archive's SHA-256 is `61235d40538557c44d3dff166b9984cd1d94824f71e6695f19bcc55b5dee7fa0`.

[The Wayland client](src/linux/wayland/client.rs) adapts
[GPUI's keyboard fix](https://github.com/zed-industries/gpui/commit/13834dd463e3230d06e3cccbdd85d4ef6f0c7e49)
so opening the player with a missing or late keymap no longer aborts.
An unfinished accent follows the next key when a layout changes or a
different keyboard takes over on the same seat.
It also passes the input method's caret and selection through to GPUI while
composing text, converting Wayland's UTF-8 byte offsets to UTF-16.
At the end of each input method update it applies surrounding deletions
and committed text as a single edit before starting the next composition.

[The Wayland window](src/linux/wayland/window.rs) starts the renderer opaque when
the compositor offers server decorations. This avoids rebuilding the GPU pipelines
before the first frame. The mini player's layer surface still starts transparent.
It also leaves the last buffer on screen when GPUI asks to present an unchanged
scene after rapid input. New draws, animated SVGs and presentation retries still
submit frames. If the compositor confirms the same size after a resize,
the window acknowledges it without forcing a second redraw. Changes to
tiling, fullscreen, maximization or visibility still request a redraw.

GNOME leaves title bars to the app. [The title bar](src/linux/wayland/title_bar.rs)
gives the window one there, with the buttons GNOME's settings ask for, and invisible
edges to resize it by. They are subsurfaces outside the window's own surface, so the
app lays out as if the compositor had drawn them. Windows that ask for client
decorations, like the mini player, don't get one.

Touchscreens reach GPUI as touch events, and its core turns them into taps, scrolling and
long presses. Upstream ignores them on Wayland. X11 servers send a pointer instead.

On compositors older than xdg-shell v6, the window checks whether the
compositor is still requesting frames after focus moves away. This lets
the player skip video rendering on a hidden workspace while keeping an
unfocused tile playing. On v6 and later the compositor reports suspension.

On Wayland the whole window follows the desktop's text size, as browsers do.
[The settings portal](src/linux/xdg_desktop_portal.rs) reads and watches
`text-scaling-factor`, as GPUI 0.3.16 does, and
[the interface scale](src/linux/interface_scale.rs) applies it. The Wayland window
keeps desktop pixels inside and converts sizes, positions and input where GPUI
meets it. X11 desktops already include the text size in `Xft.dpi`.
`set_interface_zoom` adds the app's Ctrl zoom to that scale, and
[the X11 window](src/linux/x11/window.rs) converts at the same places for it.

The same portal reports whether the desktop's animations are off, which
[`on_reduce_motion_changed`](src/linux/reduce_motion.rs) passes to the app. GPUI has
the switch but never sets it.

[The X11 client](src/linux/x11/client.rs) uses the XInput 2 repeat flag.
It passes core key events through the input method and matches returned
presses by window, keycode and timestamp. This keeps a held key distinct
from a second tap, even when the input method returns several keys at once.

When upgrading to a GPUI version with the keyboard fix, remove this directory
and the Cargo patch, refresh the lockfile and run `bin/test-wayland`. Check
startup time and mini player transparency on the new build. In a Wayland
search field, move the caret and select a segment of an unfinished composition.
Check that an input method can replace the final letter of `cafe` with `é`
and that undo restores `cafe`. With `WAYLAND_DEBUG=client`, scroll a paused
queue quickly and stop. Check that `wl_surface.attach` calls stop with the
scroll, a new keypress updates the window, and playing video keeps moving.
On Sway, focus a second tile beside a video and check that both stay live.
Switch workspaces and check that video buffer submissions stop. Pause and seek
with desktop controls, then return and check that the paused picture matches
the new position. Repeat with a compositor that supports xdg-shell v6.
Change the text size with
`gsettings set org.gnome.desktop.interface text-scaling-factor 1.36` while a video
plays. Check that the window, video and mini player all change size, that clicks land
where they should, and that the window reopens at the size it had. Then run
`gsettings reset org.gnome.desktop.interface text-scaling-factor`.
Repeat with Ctrl+= and Ctrl+- on both Wayland and X11.
On GNOME, drag the title bar and each edge, double-click the bar, and use each button.
Repeat after `gsettings set org.gnome.desktop.wm.preferences button-layout
close,minimize,maximize:` and reset that key afterwards. Check that the bar is gone in
full screen and that it stays sharp at 125% scaling.
On a Wayland touchscreen, tap a button, swipe a page, hold a song for its menu, and drag
the seek bar and the title bar.
Run `gsettings set org.gnome.desktop.interface enable-animations false` and check that
the player page opens at once, without sliding. Reset that key afterwards.
On X11, hold R and check that Repeat changes once. Hold Right and check that
seeking continues. With an input method running, hold Backspace in search
and check that one Undo restores the whole deletion.
