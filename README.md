# YouTube Music GPUI

A native YouTube Music client for Linux, macOS and Windows. Built with Rust, GPUI and libmpv.

[Download](https://github.com/AksharP5/yt-music-gpui/releases/latest) · [Install](#install) · [Shortcuts](#keyboard-shortcuts) · [Build](CONTRIBUTING.md#setup)

![Guest Home with mood filters, playlists and the navigation sidebar](docs/screenshot.webp)

## Performance

| Cached Home visible | Start playback | Switch tracks |
| :---: | :---: | :---: |
| **210 ms** | **52 ms** | **50 ms** |

Medians for v0.2.108 in Linux guest mode. We timed Home in the published app and playback in a benchmark build with local audio. Playback times exclude network delays. [Test setup and streaming results](docs/performance.md#startup-and-playback)

## Install

### Linux

Requires x86_64 Linux, glibc 2.39 or newer and a Vulkan or OpenGL driver.

For in-app updates on Arch, Omarchy and other distributions, run the [home-folder installer](https://github.com/AksharP5/yt-music-gpui/blob/main/install.sh) from a desktop session.

```sh
curl -fsSL https://github.com/AksharP5/yt-music-gpui/releases/latest/download/install.sh | sh
```

For a system install, choose a [DEB or RPM package](https://github.com/AksharP5/yt-music-gpui/releases/latest) or build the [Arch package](packaging/PKGBUILD). Avoid mixing package and home-folder installs.

### macOS

Requires Apple Silicon and macOS 12 or newer. Open the [`.dmg`](https://github.com/AksharP5/yt-music-gpui/releases/latest) and drag **YouTube Music** to **Applications**. The app is not notarized. If macOS blocks the first launch, choose **Done**, then **System Settings > Privacy & Security > Open Anyway**.

### Windows

On x86_64 Windows, extract the [Windows `.zip`](https://github.com/AksharP5/yt-music-gpui/releases/latest) and run `yt-music-gpui.exe`. Keep the other files in the same folder.

### Updates

Use **Settings > About** to check for updates or turn on automatic installs. Linux system packages update through your package manager.

[Package commands, updates and uninstallation](docs/install.md)

## Sign in

Guest mode plays music, videos and podcasts. To sync your library and edit playlists, choose **Sign in**, log in to YouTube Music in your default browser and return to the app. If the app can’t read that browser, it offers another one you have. Private windows and browser containers aren’t supported.

| Platform | Supported browsers |
| --- | --- |
| Linux | Firefox, Zen, LibreWolf, Chromium, Google Chrome, Brave, Vivaldi, Microsoft Edge, Helium, Ardia |
| macOS | Firefox, Zen, Chromium, Google Chrome, Brave, Helium, Ardia |
| Windows | Firefox, Zen, Chromium, Helium |

On Linux, Snap builds of Firefox, Chromium and Brave work too, as do Flatpak builds of all of these except Helium and Ardia.

On Windows, close Chromium or Helium before returning. If the app is still waiting, choose **Check sign-in**.

The app reads your browser’s [YouTube session cookies](SECURITY.md#what-the-app-does-with-your-session). On Linux without a keyring, keep the session in memory to avoid saving cookies unencrypted.

Quit the player first, then launch with `--guest` to skip your saved account or `--connect` to sign in.

## Using the player

- Press `/` to search or paste a YouTube Music link. Press `q` to open the queue, synced lyrics, comments and related music.
- `yt-music-gpui "<link>"` opens a YouTube Music page or plays a song. On macOS and Windows, quit the player first. Linux forwards links to the running player and also supports `playerctl open <link>`.
- Drag songs to reorder them. In the expanded player, click the cover or video to pause or resume. Double-click for full screen.
- Closing the window keeps music playing. Reopen it from the tray or Dock. Linux needs MPRIS for background playback.
- Find the sleep timer, equalizer and audio output in **Settings > Playback**.

### Discord Rich Presence

Enable activity sharing in the Discord desktop app, then turn on **Settings > General > Show what I'm listening to on Discord**. Your status shows the song, artist and cover. Sharing is off by default.

## Keyboard shortcuts

Press `?` in the app to see all shortcuts.

<details>
<summary>Show all shortcuts</summary>

For `CTRL/CMD`, use Command on macOS and Ctrl on Linux or Windows.

### Playback

| Key | Action |
| --- | --- |
| SPACE or ; | Play/Pause |
| j or SHIFT + n or CTRL/CMD + right arrow | Next song |
| k or SHIFT + p or CTRL/CMD + left arrow | Previous song |
| l or SHIFT + right arrow | Forward 10s |
| h or SHIFT + left arrow | Back 10s |
| right or left arrow | Forward or back 5s |
| SHIFT + l or CTRL + SHIFT + right arrow | Forward 1s |
| SHIFT + h or CTRL + SHIFT + left arrow | Back 1s |
| s | Shuffle queue |
| r | Toggle repeat |
| 0 - 9 | Jump to 0%–90% |
| c | Toggle captions |
| > | Increase playback speed |
| < | Decrease playback speed |

### Navigation

| Key | Action |
| --- | --- |
| gh | Go to Home |
| ge | Go to Explore |
| gl | Go to Library |
| g, | Go to Settings |
| / or CTRL/CMD + k | Search |
| CTRL/CMD + f | Find in playlist |
| ALT + left arrow or mouse back | Back |
| ALT + right arrow or mouse forward | Forward |

### General

| Key | Action |
| --- | --- |
| = | Increase volume |
| - | Decrease volume |
| m | Toggle mute |
| q | Toggle queue/expanded player |
| ESC | Cancel a drag, close a dialog or panel, or clear selection |
| f | Toggle full screen |
| CTRL/CMD + SHIFT + m | Toggle mini player |
| + | Like current song |
| _ | Dislike current song |
| ? | Keyboard shortcuts |
| CTRL/CMD + r | Reload |
| CTRL/CMD + q | Quit |

### Zoom

| Key | Action |
| --- | --- |
| CTRL + = | Zoom in |
| CTRL + - | Zoom out |
| CTRL + 0 | Reset zoom |

Zoom works on Linux, on top of the desktop's text size.

On macOS, Command + Up or Down changes the volume outside text fields, Command + comma opens Settings, and Control + Command + F toggles full screen.

On a Wayland touchscreen, swipe to scroll, hold a finger on a song for its menu, and drag the seek bar or volume.

In full screen, move the pointer or press Tab to show the controls. In the mini player, click the cover or expand button, or press Esc to return to the main window.

</details>

## Contributing

This independent client uses an unofficial API. Changes at YouTube can interrupt playback or sign-in.

[Build from source](CONTRIBUTING.md#setup) and [run the tests](CONTRIBUTING.md#validate). [Report a bug](https://github.com/AksharP5/yt-music-gpui/issues/new) or [report a security issue privately](SECURITY.md#reporting-a-vulnerability).

## License

[MIT](LICENSE) · [Third-party notices](NOTICE)
