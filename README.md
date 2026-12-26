# YouTube Music GPUI

A fast, native YouTube Music client for Linux, macOS and Windows, built with Rust and GPUI. Audio and video play through libmpv.

![YouTube Music GPUI Home in guest mode, with the guide and recommendation shelves](docs/screenshot.webp)

- Native views for Home, Explore, charts, artists, albums, playlists, podcasts and search. Paste a song, playlist, album, artist, podcast or other page link into search to open it.
- Audio and video playback with captions, a drag-to-reorder queue, shuffle, repeat, radio and autoplay.
- Player page with Up next, synced timed lyrics, credits, comments and related music, and Stats for nerds in the player bar's menu.
- Sign in with your browser session to use your YouTube Music library, edit playlists, write comments and replies, like and dislike them and keep history in sync, or browse and play in guest mode.
- A tray icon (the menu bar on macOS, the notification area on Windows) with Play/Pause, Next, Previous, Show and Quit, there whether the window is open or closed. On Linux, middle-click it to play or pause.
- Keeps playing after you close the window (on Linux this needs MPRIS). Open it again from the tray icon, the Dock on macOS or, on Linux and Windows, by launching the app again. It picks up where you left off after a restart, including window position and size.
- Shrinks to a mini player that stays above other windows. On GNOME and X11 other windows can cover it.
- Responsive down to a 360x480 window (432x480 on macOS, where the window buttons sit in the header), with keyboard shortcuts and system media controls (MPRIS on Linux, Now Playing in Control Center on macOS, System Media Transport Controls on Windows).
- Volume levelled between songs like the YouTube Music website (needs mpv 0.38 or newer).
- Sleep timer, equalizer presets and a choice of audio output in **Settings > Playback**.

Measured on real hardware, an Arch Linux desktop (Intel Core i5-14400F, NVIDIA RTX 5060, headless Sway on Wayland), with a release build of [commit `d722bb3`](https://github.com/AksharP5/yt-music-gpui/commit/d722bb39ed1e25e2af6a3e4cff658bd836497335) in guest mode:

| Action | Median | Runs |
| --- | ---: | ---: |
| Launch to first frame | 243 ms | 8 |
| Launch to Home, with a saved Home from last time | 243 ms | 8 |
| Launch to Home on a fresh profile, live from YouTube Music | 500 ms | 8 |
| Play the restored queue's song, about 5 s after Home | 138 ms | 7 |
| Next song, after 15 s of playback | 14 ms | 7 |

Launch times run from starting the process to the app's frame marks (built with `--cfg ytm_perf`, see [Performance checks](CONTRIBUTING.md#performance-checks)), after one warm-up launch; artwork can still be loading at Home. Play and Next were sent over MPRIS with muted output (`volume: 0`, `muted: true`). Play is timed until mpv's playback clock moved on from the saved position, which mpv reports in steps of roughly 50 ms, and Next until mpv first reported the new song playing. The stripped Linux release binary is 25.8 MB (`25,791,376` bytes).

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

**Arch, from source:** copy [`packaging/PKGBUILD`](packaging/PKGBUILD) into an empty directory and run `makepkg -si`.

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

Sign-in reads your YouTube session from a supported default browser: Zen, Firefox, Chromium, Google Chrome, Brave, Helium, or Ardia (Safari, private windows and browser containers are not supported). On Windows, Chrome, Edge and Brave don't let other apps read their sign-in, so use Firefox or Zen there.

1. Choose **Sign in**.
2. Sign in to YouTube Music in your browser.
3. Return to the app to verify and save your account (or choose **Check sign-in** if the window stayed focused).

The browser can close afterwards. Start with `--guest` to skip the saved account.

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

When the mini player has focus, the playback shortcuts above work there too, along with volume and mute. Press Esc to return to the main window.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for building from source, tests and running an isolated dev build. Report security issues privately as described in [SECURITY.md](SECURITY.md).

## License

MIT. Third-party attributions are in [NOTICE](NOTICE).
