# YouTube Music GPUI

A fast, native YouTube Music client for Linux, macOS and Windows, built with Rust and GPUI. Audio and video play through libmpv. The Linux executable is **26.0 MB** in [v0.2.94](https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.94).

| Linux guest mode | Median | Build |
| --- | ---: | --- |
| First frame | **243 ms** | d722bb3 |
| Cached Home | **243 ms** | d722bb3 |
| Live Home (fresh profile) | **500 ms** | d722bb3 |
| Resume saved queue | **138 ms** | d722bb3 |
| Next song | **14 ms** | d722bb3 |
| Toggle Like (10,000 songs) | **10.60&nbsp;ms** | v0.2.85 |
| Click to frame (song 10,000) | **12.65&nbsp;ms** | v0.2.86 |
| Play next (10,000 likes) | **11.04&nbsp;ms** | v0.2.87 |
| Add to queue (10,000 likes) | **12.00&nbsp;ms** | v0.2.87 |
| Open Liked Music (10,000 songs) | **13.69&nbsp;ms** | v0.2.88 |
| Extra memory to open Liked Music (10,000 songs) | 10.62&nbsp;MiB → **3.31&nbsp;MiB** | v0.2.87 → v0.2.88 |
| Open Library (5,000 saved albums) | 15.29&nbsp;ms → **13.00&nbsp;ms** | v0.2.88 → v0.2.89 |
| Extra memory to open Library (5,000 saved albums) | 7.54&nbsp;MiB → **1.59&nbsp;MiB** | v0.2.88 → v0.2.89 |
| [Library saves for 40 volume changes in one second](#volume-and-seeking) | 40 → **1** | v0.2.91 → v0.2.92 |
| CPU time spent saving those changes (10,000 likes) | 112.5&nbsp;ms → **2.9&nbsp;ms** | v0.2.91 → v0.2.92 |
| [Library saves for 40 speed changes in one second](#playback-speed-and-repeat) | 40 → **1** | v0.2.93 → v0.2.94 |
| [UI CPU time for 40 speed changes on Liked Music](#playback-speed-and-repeat) | 84.95&nbsp;ms → **2.31&nbsp;ms** | v0.2.93 → v0.2.94 |
| [First frame with 10,000 likes queued](#restoring-a-queue) | 275&nbsp;ms → **247&nbsp;ms** | v0.2.92 → v0.2.93 |
| App memory after restoring that queue | 261.4&nbsp;MiB → **247.0&nbsp;MiB** | v0.2.92 → v0.2.93 |
| [App memory after restoring 10,000 shuffled likes](#restoring-a-queue) | 256.4&nbsp;MiB → **239.1&nbsp;MiB** | v0.2.93 → v0.2.94 |

| [Save 5,000 songs](#saving-a-queue) · offline Linux tests | Before | In v0.2.90 |
| --- | ---: | ---: |
| UI time to open the picker and confirm | 3.83&nbsp;ms | **0.011&nbsp;ms** |
| Match the reply to the queue | 33.56&nbsp;ms | **3.32&nbsp;ms** |

[Install](#install) · [Benchmark details](#performance) · [Keyboard shortcuts](#keyboard-shortcuts)

![Home in guest mode with mood filters, the navigation sidebar and two rows of recommendations](docs/screenshot.webp)

- Native views for Home, Explore, charts, artists, albums, playlists, podcasts and search. Paste a song, playlist, album, artist, podcast, Shorts or live link into search to open it.
- Audio and video playback with captions, a drag-to-reorder queue, shuffle, repeat, radio and autoplay.
- Player page with Up next, synced lyrics, credits, comments and related music, and Stats for nerds in the player bar's menu.
- Sign in with your browser session to use your YouTube Music library, edit playlists, write comments and replies, like and dislike them and keep history in sync, or browse and play in guest mode.
- A tray icon (the menu bar on macOS, the notification area on Windows) with Play/Pause, Next, Previous, Show and Quit, there whether the window is open or closed. On Linux, middle-click it to play or pause.
- Keeps playing after you close the window (on Linux this needs MPRIS). Open it again from the tray icon, the Dock on macOS or, on Linux and Windows, by launching the app again. The app restores your queue and window size after a restart. On macOS and Windows it also restores the window position.
- Shrinks to a mini player that stays above other windows. On GNOME and X11 other windows can cover it.
- Responsive down to a 360x480 window (432x480 on macOS, where the window buttons sit in the header), with keyboard shortcuts and system media controls (MPRIS on Linux, Now Playing in Control Center on macOS, System Media Transport Controls on Windows).
- Volume levelled between songs like the YouTube Music website (needs mpv 0.38 or newer).
- Sleep timer, equalizer presets and a choice of audio output in **Settings > Playback**.

Click the song cover or video in the expanded player to pause or resume. Double-click to toggle full screen. On an album or playlist page, click the cover to enlarge it.

This is an independent client using YouTube Music's unofficial API. YouTube changes can break playback or account features.

## Install

### Linux

Requires x86_64 Linux with glibc 2.39 or newer and a working Vulkan driver (Ubuntu 24.04+, Debian 13+, Fedora, openSUSE Tumbleweed or Arch). Start it from a desktop session with `XDG_RUNTIME_DIR` set (RAM-backed for sign-in, such as `/run/user`).

**Ubuntu, Debian, Fedora, openSUSE:** download the `.deb` or `.rpm` from the [latest release](https://github.com/AksharP5/yt-music-gpui/releases/latest) and install it:

```sh
sudo apt install ./yt-music-gpui_*_amd64.deb                         # Ubuntu, Debian
sudo dnf install ./yt-music-gpui-*.x86_64.rpm                         # Fedora
sudo zypper install --allow-unsigned-rpm ./yt-music-gpui-*.x86_64.rpm # openSUSE
```

Upgrade by installing a newer package the same way, or remove it with your package manager.

**Home-folder install script:**

```sh
curl -fsSL https://github.com/AksharP5/yt-music-gpui/releases/latest/download/install.sh | sh
```

The script installs into your home folder, reports missing system packages and asks before running `sudo`. Run it again to upgrade, pass `--check-deps` or `--archive /path/to/release.tar.gz` as needed, or uninstall with:

```sh
curl -fsSL https://github.com/AksharP5/yt-music-gpui/releases/latest/download/install.sh | sh -s -- --uninstall
```

Use either a system package or `install.sh`, not both. Uninstalling keeps your library, settings and saved account.

**Arch and Omarchy:** For in-app updates, use the home-folder installer above. To build a package from source, copy [`packaging/PKGBUILD`](packaging/PKGBUILD) into an empty directory and run `makepkg -si`.

### macOS

Requires Apple Silicon and macOS 12 or newer. Everything needed is bundled in the app.

1. Download `yt-music-gpui-*-aarch64-macos.dmg` from the [latest release](https://github.com/AksharP5/yt-music-gpui/releases/latest), open it and drag **YouTube Music** into **Applications**.
2. Open the app. Because it is not notarized, macOS blocks the first launch; choose **Done**.
3. Open **System Settings > Privacy & Security**, click **Open Anyway** next to "YouTube Music", and confirm. (On macOS 14 and earlier, Control-click the app in Applications and choose **Open** twice.)

To upgrade, install the update in-app (see [Updates](#updates)) or replace the app from a newer `.dmg`. To remove it, move it to the Trash. Your library and settings stay in `~/Library/Application Support/yt-music-gpui`.

### Windows

Requires x86_64 Windows. Everything needed is in the archive. Windows builds support music videos, signing in with Firefox, Zen, Chromium or Helium (see [Sign in](#sign-in)), System Media Transport Controls (media keys, a flyout with album art and timeline seeking) and background playback from the notification area.

1. Download `yt-music-gpui-*-x86_64-windows.zip` from the [latest release](https://github.com/AksharP5/yt-music-gpui/releases/latest) and extract it to a folder of your choice.
2. Run `yt-music-gpui.exe` from that folder (keep the other extracted files next to it).

To upgrade, install the update in-app (see [Updates](#updates)) or extract a newer `.zip` over the folder. Your queue, settings and saved account stay in `%LOCALAPPDATA%\yt-music-gpui`.

### Updates

Installed builds check GitHub Releases for newer stable versions and show a banner when one is available (configurable in **Settings > About**). Version 0.2.53 and earlier can't check, so upgrade from them once the way you installed them. On a Mac, 0.2.55 and earlier can't install updates, so replace the app from a newer `.dmg` once. Version 0.2.59 and earlier needed `gh` 2.68.0 or newer; starting in 0.2.60, build provenance is verified natively in Rust with no external tools.

With automatic checks and installs enabled, the app retries interrupted downloads after 15 minutes. Each further failure doubles the wait, up to six hours. You can also retry from **Settings > About**.

On x86_64 Linux home-folder installs created with `install.sh`, you can install verified updates in-app (automatic installs are opt-in and off by default). Updates verify both SHA-256 and signed Sigstore SLSA v1 build provenance directly in Rust, with no checksum-only fallback. When a release needs a newer yt-dlp or Deno, the update installs that too. Version 0.2.72 and earlier can't, so if yours offers **Open release** instead, run `install.sh` once more. If verification fails or a system library is missing, your install stays untouched and **Open release** appears. The new version starts when you click **Restart to update** or next open the app. Linux system packages are notify-only. See [SECURITY.md](SECURITY.md) for details.

On Apple silicon Macs, the app installs verified updates the same way with no external tools. If the app's folder isn't writable, the app offers **Open release** instead of **Install update** and says why in **Settings > About**. The new version is copied beside the app and takes its place when you click **Restart to update** or quit. If macOS doesn't let it replace the app, the previous version keeps running, the next launch offers **Open release** for that version, and automatic installs skip it. Replace the app from the release's `.dmg` instead. After an update, macOS may ask for your login password before the new version can read your saved sign-in (see [Sign in](#sign-in)).

On Windows, the app also installs verified updates. The new files take the place of the old ones when you click **Restart to update** or quit, and if that was interrupted, at the next start. Files you added to the app's folder stay. If your account can't change that folder, its disk can't replace a running app (FAT and exFAT can't) or files from the release are missing, the app offers **Open release** instead. Version 0.2.66 and earlier can't install updates, so download the newer `.zip` once.

## Sign in

Sign in through your default browser. Private windows, browser containers and Safari are unsupported.

| Platform | Supported browsers |
| --- | --- |
| Linux and macOS | Firefox, Zen, Chromium, Google Chrome, Brave, Helium, Ardia |
| Windows | Firefox, Zen, Chromium, Helium |

1. Choose **Sign in**.
2. Sign in to YouTube Music in your browser.
3. Return to the app to verify and save your account (or choose **Check sign-in** if the window stayed focused).

You can close the browser after verification. Start with `--guest` to skip the saved account or `--connect` to open the sign-in flow.

If your default browser isn't supported for sign-in, close the dialog to keep listening. Choose **Try again** after changing your default browser.

- **Linux:** saves the session in a Secret Service keyring (GNOME Keyring or KWallet; Chromium-family browsers on KDE also use `kwallet-query`). Without a keyring, you can keep the session in memory or save it unencrypted in a user-only file. Firefox needs an existing default profile; source builds also need system Python PyGObject/GIO packages.
- **macOS:** saves the session in Keychain. Chromium-family browsers prompt once for their Safe Storage key (**Allow**), and macOS prompts once for your login password after each app update (**Always Allow**).
- **Windows:** saves the session in a file only your Windows account can decrypt. If your default browser can't be read, the app offers an installed one that can. Chromium and Helium lock their sign-in while open, so close their windows before returning to the app.

## Discord Rich Presence

Open the Discord desktop client with activity sharing enabled. Turn on **Settings > General > Show what I'm listening to on Discord** to share your song, artist and playback progress on your Discord profile. It's off by default. You don't need to sign in to Discord inside YouTube Music.

Sharing continues during background playback. Pause, stop, quit or turn off the setting to clear the activity. If you previously saved a custom Discord application ID, the app keeps using it.

## Keyboard shortcuts

Press `?` in the app for this list. `ESC` closes dialogs, fullscreen or search. For `CTRL/CMD`, use Command on macOS and Ctrl on Linux or Windows. On macOS, Command + up or down arrow also changes the volume outside text fields, Command + , opens Settings, and Control + Command + F enters or leaves full screen.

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

### Navigation

| Key | Action |
| --- | --- |
| gh | Go to Home |
| ge | Go to Explore |
| gl | Go to Library |
| g, | Go to Settings |
| / or CTRL/CMD + k | Search |
| ALT + left arrow or mouse back | Back |
| ALT + right arrow or mouse forward | Forward |

### General

| Key | Action |
| --- | --- |
| = | Increase volume |
| - | Decrease volume |
| m | Toggle mute |
| q | Toggle queue/expanded player |
| ESC | Close the top dialog or panel |
| f | Toggle full screen |
| CTRL/CMD + SHIFT + m | Toggle mini player |
| + | Like current song |
| _ | Dislike current song |
| ? | Keyboard shortcuts |
| CTRL/CMD + r | Reload |
| CTRL/CMD + q | Quit |

In full screen, the controls hide after two seconds of playback without input. Move the pointer or press Tab to bring them back. They stay visible when you pause.

When the mini player has focus, the playback shortcuts above work there too, along with volume and mute. Click the cover or press Esc to return to the main window. If the cover is missing, the expand button takes its place.

## Performance

The first five timings in the top table come from [commit `d722bb3`](https://github.com/AksharP5/yt-music-gpui/commit/d722bb39ed1e25e2af6a3e4cff658bd836497335) on Arch Linux with an Intel Core i5-14400F, NVIDIA RTX 5060 and headless Sway. The [original measurements](https://github.com/AksharP5/yt-music-gpui/pull/1113) used a release build with `--cfg ytm_perf` after one warm-up launch. The first frame and both Home timings measure elapsed time from launch over eight runs each. Home can appear before artwork finishes loading.

The resume and Next tests each ran seven times via MPRIS with muted output. The resume test sent Play about five seconds after Home appeared and ended when mpv's clock advanced from the saved position. The clock reports in roughly 50 ms steps. Next ran after 15 seconds of playback and ended when mpv reported the new song playing.

### Liked Music

We ran the published Linux builds offline in guest mode with 10,000 synthetic songs in Liked Music and a 1200 × 750 Sway window. We timed startup from launch to the first frame sent to Wayland. The click test measured time from mouse release to the next frame, excluding audio startup and network requests.

| Median over 8 runs per build | v0.2.85 | v0.2.86 |
| --- | ---: | ---: |
| Launch to first frame | 251 ms | **254 ms** |
| [Click the last song](https://github.com/AksharP5/yt-music-gpui/pull/1238) | 16.05&nbsp;ms | **12.65&nbsp;ms** |
| Extra memory after selection | 8.6&nbsp;MiB | **0.9&nbsp;MiB** |

We alternated which build ran first. Selecting the last song queued all 10,000 in order. Extra memory is the change in proportional set size (PSS) for the app process from just before the click to about a second later.

From the [Liked Music menu in Library](https://github.com/AksharP5/yt-music-gpui/pull/1241), we added the same 10,000 songs to a two-song queue. We ran each command eight times per build and checked the order of all 10,002 songs after every click.

| Click to frame (median) | v0.2.86 | v0.2.87 |
| --- | ---: | ---: |
| Play next | 16.87&nbsp;ms | **11.04&nbsp;ms** |
| Add to queue | 20.83&nbsp;ms | **12.00&nbsp;ms** |

Across both commands, median extra memory fell from 6.57&nbsp;MiB to 0.15&nbsp;MiB.

For each run, we launched the app in guest mode with 10,000 liked songs without artwork and two songs in the queue. We timed the first frame sent to Wayland after opening [Liked Music](https://github.com/AksharP5/yt-music-gpui/pull/1244) from the sidebar. Extra memory is the change in app PSS from just before the click to about 0.6 seconds later.

| Median over 8 launches per build | v0.2.87 | v0.2.88 |
| --- | ---: | ---: |
| Click to frame | 17.46&nbsp;ms | **13.69&nbsp;ms** |
| Extra memory | 10.62&nbsp;MiB | **3.31&nbsp;MiB** |

We pressed the Like shortcut 40 times per build at the bottom of the list, alternating between adding and removing the same song. We timed each edit from keypress to the next frame sent to Wayland.

| Like to frame (median) | Before | After |
| --- | ---: | ---: |
| [10,000 likes](https://github.com/AksharP5/yt-music-gpui/pull/1235) | v0.2.84 · 14.77&nbsp;ms | v0.2.85 · **10.60&nbsp;ms** |
| [10,000 likes and 5,000 saved albums](https://github.com/AksharP5/yt-music-gpui/pull/1237) | v0.2.85 · 11.32&nbsp;ms | v0.2.86 · **10.87&nbsp;ms** |

Without the extra albums, the 95th percentile fell from 17.11 ms to 15.01 ms. An earlier run measured medians of 29.05 ms in v0.2.83 and 15.59 ms in v0.2.84. Compare builds within the same run because desktop load affects timing.

### Saved albums

We opened [Library](https://github.com/AksharP5/yt-music-gpui/pull/1247) offline in guest mode with 5,000 synthetic albums and two queued songs. The albums had no artwork. We alternated the published Linux builds in a 1200 × 750 Sway window.

| Median over 8 launches per build | v0.2.88 | v0.2.89 |
| --- | ---: | ---: |
| Click to frame | 15.29&nbsp;ms | **13.00&nbsp;ms** |
| Extra memory | 7.54&nbsp;MiB | **1.59&nbsp;MiB** |

We measured from mouse release to the next frame sent to Wayland. Extra memory is the change in the app’s proportional set size (PSS) from just before the click to about 0.6 seconds later.

### Saving a queue

The [playlist picker](https://github.com/AksharP5/yt-music-gpui/pull/1253) keeps the queue as it was when you clicked Save. In a GPUI window on Wayland with a test account, we timed the UI work to open the picker and confirm the selection.

The [reply test](https://github.com/AksharP5/yt-music-gpui/pull/1251) starts with a parsed response and ends when the background worker has matched each song to its playlist entry. The table uses a reply in queue order. When we sorted the reply by video ID in descending order, the median fell from 33.12&nbsp;ms to **4.02&nbsp;ms**. We checked every title, video ID and playlist entry ID.

Both tests used 5,000 songs with 10% repeats. Each figure is the median of 18 timed iterations after warm-up on Linux. We used Cargo's test profile and passed `-Copt-level=2` only to the app crate. Dependencies kept their test settings. The timings exclude drawing, time spent choosing a playlist and network requests.

### Volume and seeking

When you adjust the volume or seek before pressing Play, the player responds immediately. It [saves the final value](https://github.com/AksharP5/yt-music-gpui/pull/1270) after 200 ms without another adjustment. If you quit mid-drag, the app saves your last volume setting before it closes.

| Rewrites of `library.json` | v0.2.91 | v0.2.92 |
| --- | ---: | ---: |
| Raise the app’s volume from 10% to 90% in 40 steps | 40 | **1** |
| Press `=` eight times to raise the volume | 8 | **1** |
| Press Right eight times before playback | 8 | **1** |
| Press Left eight times at 0:00 | 8 | **0** |

We alternated the published Linux builds offline in guest mode, running each test five times with 100 and 10,000 synthetic songs. We sent volume updates through MPRIS every 25 ms and spaced key presses 70 ms apart. We counted file replacements on a memory-backed filesystem and checked the saved values and song order after quitting.

With 10,000 likes, the 40 volume changes wrote **1.90 MB** of library data, down from 75.86 MB. The CPU times above measure the library writer thread. The app responded to all 40 updates in both versions.

### Playback speed and repeat

Speed and repeat changes take effect immediately. Like volume, they save after 200 ms without another adjustment. Quitting sooner saves the last choice before the app closes. [Desktop controls keep the current playback position](https://github.com/AksharP5/yt-music-gpui/pull/1281) when the speed changes.

| Changing speed from 1× to 2× in 40 steps on Liked Music | v0.2.93 | v0.2.94 |
| --- | ---: | ---: |
| Library saves | 40 | **1** |
| Data written by the app | 334.6&nbsp;MB | **8.4&nbsp;MB** |
| Library writer CPU time | 382.78&nbsp;ms | **9.54&nbsp;ms** |
| Main thread CPU time | 84.95&nbsp;ms | **2.31&nbsp;ms** |
| Frames sent to Wayland during the adjustment | 30 | **0** |

Changing speed leaves the paused Liked Music page alone. The speed label in Playback settings still updates. On Home, sending the same repeat request 12 times saved the library **once**, down from 12 times.

We alternated the published Linux builds for five runs each, offline in guest mode with 10,000 synthetic songs liked and queued, playback paused and a 1200 × 750 Sway window. We sent speed updates over MPRIS every 25 ms and repeat requests every 80 ms. We read back each value, counted file replacements on a memory-backed filesystem and checked the saved settings, queue and position after quitting. The table shows medians.

### Restoring a queue

Since v0.2.93 the app [reads the saved library while the window opens](https://github.com/AksharP5/yt-music-gpui/pull/1273). In v0.2.94 a queued song can [share memory with a liked song after a shuffle](https://github.com/AksharP5/yt-music-gpui/pull/1277) when the ID and all song details match.

| Saved queue | First frame | App memory |
| --- | ---: | ---: |
| 100 likes in order | 254&nbsp;ms → 255&nbsp;ms | 225.3&nbsp;MiB → 227.7&nbsp;MiB |
| 10,000 likes in order | 275&nbsp;ms → 247&nbsp;ms | 261.4&nbsp;MiB → 247.0&nbsp;MiB |
| 10,000 songs outside the 10,000 likes | 315&nbsp;ms → 283&nbsp;ms | 261.0&nbsp;MiB → 263.4&nbsp;MiB |

Each row compares v0.2.92 with v0.2.93. We alternated the published Linux builds in a 1200 × 750 Sway window, offline in guest mode with synthetic songs. The medians cover ten launches per build for matching lists and six for different lists.

We timed from launch to the first frame sent to Wayland and sampled the app’s proportional set size (PSS) about 350 ms later. Every launch restored the last song at 0:43 with volume at 31% and left the saved file unchanged.

With **10,000 shuffled likes**, median memory fell from 256.4 MiB in v0.2.93 to **239.1 MiB** in v0.2.94. The first frame took 290 ms and 286 ms respectively. We alternated ten launches per build using the same shuffle and checked that the next save preserved the song order, playback position and a newer credit in the queue.

### Local operations

| Local work in v0.2.83 | Median |
| --- | ---: |
| [Build a 500-album shelf](https://github.com/AksharP5/yt-music-gpui/pull/1227) | **0.42&nbsp;ms** |
| [Build a 10,000-song queue](https://github.com/AksharP5/yt-music-gpui/pull/1228) | **7.91&nbsp;ms** |
| Update the current song's details in that queue | **0.095&nbsp;ms** |
| Remove a song from the middle of that queue | **0.054&nbsp;ms** |

Building the queue took 5.81 ms before the change that made edits faster. These local measurements exclude network requests, playback and drawing the rest of the window. See [Performance checks](CONTRIBUTING.md#performance-checks) to measure startup, playback and memory use on your machine.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for building from source, tests and running an isolated dev build. Report security issues privately as described in [SECURITY.md](SECURITY.md).

## License

MIT. Third-party attributions are in [NOTICE](NOTICE).
