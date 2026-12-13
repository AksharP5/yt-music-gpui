# YouTube Music GPUI

A fast, native YouTube Music client for Linux and macOS, built with Rust and GPUI. Audio and video play through libmpv.

![YouTube Music GPUI Home in guest mode, with the guide and recommendation shelves](docs/screenshot.webp)

- Native views for Home, Explore, charts, artists, albums, playlists, podcasts and search.
- Audio and video playback with a drag-to-reorder queue, shuffle, repeat, radio and autoplay.
- Videos with a caption track show a Captions button in the desktop player bar, even when the other controls are collapsed.
- Player page with Up next, lyrics, credits, comments and related music. Mixes and autoplay show the website's filters (Popular, Discover, moods), which reload the songs after the current one.
- Guests can queue songs from Liked Music. This playlist stays on the device and has no share link. History updates as each song starts.
- Sign in to use your YouTube Music library, edit playlists and keep your history in sync.
- Related playlists appear below the songs when YouTube supplies them, even after sorting. Back keeps your place there as a guest. Editable playlists also show Suggestions, with Refresh for another batch and Add to save a song.
- Volume levelled between songs like the YouTube Music website (needs mpv 0.38 or newer).
- Autoplay and Next skip songs the app knows you disliked.
- Picks up the last song where you left off after a restart.
- Keyboard shortcuts and media keys. On Linux, use MPRIS desktop controls; on macOS, use Now Playing in Control Center.

On [commit `f6f71f2`](https://github.com/AksharP5/yt-music-gpui/commit/f6f71f2177c5338abb0dc7d5db68b08c0b5c838d), clicking a song in Up next took a median of 154 ms to start playback (124–261 ms across 24 clicks on songs that were not prepared ahead, in three warm guest sessions). Cold starts and fallback lookups can take longer. The [click-to-play method](https://github.com/AksharP5/yt-music-gpui/pull/34) uses MPRIS to confirm that the new track is playing and its position has advanced.

In the same release build, guest audio playback used a median of 270 MiB PSS and 7.1% of one CPU core across three 30-second samples. Both measurements used an Ubuntu 24.04 VM with software rendering under Xvfb and a silent audio sink, not a desktop with a hardware GPU. See the [profiling recipe](CONTRIBUTING.md#profiling-a-packaged-build).

This is an independent client using YouTube Music's unofficial API. YouTube changes can break playback or account features.

## Install

### Linux

Requires x86_64 Linux with glibc 2.39 or newer and a working Vulkan driver: Ubuntu 24.04+, Debian 13+, Fedora, openSUSE Tumbleweed or Arch. Start it from a desktop session, which sets `XDG_RUNTIME_DIR`. Sign-in also needs that directory to be RAM-backed, as `/run/user` is. With software rendering, a scaler bug in some Linux libmpv builds can leave the video black while audio continues. [mpv 0.42 includes the fix](https://github.com/mpv-player/mpv/commit/72d43dc9c999a21d867cdc0f934f3e4cd2195aa9), but it isn't required to run the app.

**Ubuntu, Debian, Fedora, openSUSE:** download the `.deb` or `.rpm` from the [latest release](https://github.com/AksharP5/yt-music-gpui/releases/latest) and install it:

```sh
sudo apt install ./yt-music-gpui_*_amd64.deb                         # Ubuntu, Debian
sudo dnf install ./yt-music-gpui-*.x86_64.rpm                         # Fedora
sudo zypper install --allow-unsigned-rpm ./yt-music-gpui-*.x86_64.rpm # openSUSE
```

To upgrade, install the newer package the same way. Remove it with your package manager.

**Install to your home folder on supported distributions:**

```sh
curl -fsSL https://github.com/AksharP5/yt-music-gpui/releases/latest/download/install.sh | sh
```

The script installs into your home folder, tells you which system packages are missing and asks before using sudo. Run it again to upgrade.

Run `sh install.sh --check-deps` to check an existing install without installing anything. If system packages are missing, it prints the command to install them and exits with status 1. Run `sh install.sh --help` for usage.

If you already have the release tarball and its matching `.sha256` file, use `sh install.sh --archive /path/to/release.tar.gz`. Offline upgrades require the pinned yt-dlp and a supported Deno. If you use the installer’s private Deno, its version must match the release pin.

To remove the app:

```sh
curl -fsSL https://github.com/AksharP5/yt-music-gpui/releases/latest/download/install.sh | sh -s -- --uninstall
```

Use either a package or the script, not both. Uninstalling keeps your library, settings and saved account. See [SECURITY.md](SECURITY.md) for what each method checks and trusts.

**Arch, from source:** Copy [`packaging/PKGBUILD`](packaging/PKGBUILD) into an empty directory and run `makepkg -si` there to build from the latest commit. The package uses Arch's yt-dlp and Deno. Signed in, songs play from public guest streams unless that yt-dlp is the version pinned in `src/ytdlp_account.py`; the app says so when it falls back.

### macOS

Requires a Mac with Apple Silicon and macOS 12 or newer. The app includes everything it needs, so there is nothing else to install.

1. Download `yt-music-gpui-*-aarch64-macos.dmg` from the [latest release](https://github.com/AksharP5/yt-music-gpui/releases/latest), open it and drag **YouTube Music** into **Applications**.
2. Open the app. The app isn't notarized, so macOS blocks the first launch. Choose **Done**.
3. Open **System Settings**, then **Privacy & Security**. Under Security, choose **Open Anyway** next to "YouTube Music" was blocked, and confirm with your password. On macOS 14 and earlier, Control-click the app in Applications instead, choose **Open**, then **Open** again.

After that it opens normally. To upgrade, replace the app with the one from a newer `.dmg`. To remove it, move it to the Trash. Your library and settings stay in `~/Library/Application Support/yt-music-gpui`.

On macOS you can sign in for your library, playlists and history, and play audio and video with captions, media keys and Now Playing in Control Center.

### Updates

Installed builds check GitHub Releases for newer stable versions in the background and show a banner when one is available. You can check manually or turn automatic checks off in **Settings → About**. Development builds run from a Cargo `target` directory check only when you trigger them manually.

On x86_64 Linux home-folder installs created with `install.sh`, **Settings → About** can also install verified updates directly (with a separate **Install updates automatically** opt-in toggle, off by default). Before replacing any files, the updater checks the release archive's SHA-256 checksum, verifies its signed GitHub build provenance attestation against the release tag's commit using an isolated unauthenticated `gh attestation verify` run, confirms that runtime helper pins and required shared libraries still match, preserves user-modified files, and updates atomically with rollback. Updates never restart automatically or interrupt playback; click **Restart to update** when ready. If `gh` is unavailable, verification fails, or a release updates `yt-dlp`, Deno, or system libraries, the app leaves the installation untouched and offers **Open release** instead. macOS, Windows, and Linux system package installs remain notify-only.

## Sign in

Sign-in needs a supported default browser: Zen, Firefox, Chromium, Google Chrome, Brave or Helium, or Ardia on macOS. Safari isn't supported. On Linux the app saves your session in a Secret Service keyring such as GNOME Keyring or KWallet. Without one, it asks whether to save the session unencrypted in a file only your user can read, or keep you signed in until you quit. On KDE Plasma it reads the Safe Storage key of Chromium, Google Chrome, Brave or Helium from KWallet with `kwallet-query`. On macOS it saves the session in your Keychain. With Chromium, Google Chrome, Brave, Helium or Ardia, macOS asks once whether the app may use the browser's Safe Storage key; choose **Allow**. After each app update, macOS asks for your login password once before the app can read its saved account; choose **Always Allow**.

1. Choose **Sign in**.
2. Sign in to YouTube Music in your browser.
3. Return to the app to verify and save your account. If the window stayed focused, choose **Check sign-in**.

The app copies your browser's YouTube session, so the browser can stay closed afterwards. It has the same access to YouTube as that browser session. Private windows and browser containers aren't supported. Start with `--guest` to skip the saved account.

On Linux, Firefox sign-in supports the standard native launcher, [Mozilla's system tarball installation](https://support.mozilla.org/en-US/kb/install-firefox-linux), and the official Mozilla Flatpak with its standard profile mounts. Open Firefox once and set a default profile before connecting your account. If you build the app manually, install your distribution's PyGObject and GIO introspection packages for system Python.

## Keyboard shortcuts

Press ? for this list in the app. Escape also closes a dialog, fullscreen or search.

For two-key shortcuts like `ge`, press the second key within 1.5 seconds of `g`. Tab or Shift+Tab cancels the shortcut and moves focus.

For shortcuts marked CTRL/CMD, use Command on macOS and Ctrl on Linux or Windows.

On macOS, CMD + h hides the app, CMD + m minimizes the window and CMD + w closes it, as in the menu bar.

On macOS, closing the window keeps the music playing. Click the Dock icon to open the window again, or press CMD + q to quit.

On Linux, closing the window keeps the music playing if desktop media controls (MPRIS) are available. Media keys still work. Launch the app again to bring the window back. If nothing is playing or desktop controls are unavailable, closing the window quits the app. While the window is closed, the app quits if it loses the connection to the desktop or goes 30 minutes without playback.

On Windows, closing the window while music plays keeps it playing from an icon in the notification area. Click the icon to bring the window back, or right-click it and choose **Quit**. Otherwise, closing the window quits.

Escape clears playlist Find and shows all loaded songs. Closing the window while playback continues also clears the filter.

In the search box, playlist Find and the playlist dialog, CTRL/CMD + z undoes an edit and CTRL/CMD + SHIFT + z redoes it.

In the playlist description, ENTER starts a new line and CTRL/CMD + ENTER saves.

On macOS, the search box and playlist Find edit text as other Mac apps do: Option with an arrow or Delete moves or deletes by word, and Command with an arrow or Delete reaches the start or end of the line. ALT + left or right arrow goes back or forward only outside them.

In Up next, autoplay songs have no menu button, as on YouTube Music. Right-click one, or press the MENU key or SHIFT + F10 while it has focus, to open its menu.

Click the current song’s track number on an album or its artwork in a playlist or Top songs to pause or resume without leaving the list. If a playlist repeats a song, you can select each copy separately. While one copy plays from the playlist, click another copy’s artwork to start there.

Shuffle switches between shuffled and regular playback for albums, playlists, artist queues and radio when YouTube supplies both options. It toggles shuffle for autoplay. In a manual queue, it shuffles the upcoming songs once.

PAGE UP and PAGE DOWN scroll the page, the player page's open tab or an open dialog by most of a screen. HOME and END jump to the top or bottom, and the up and down arrows scroll a little, as in a browser. While a shelf has focus, the left and right arrows scroll it a little instead of seeking. They scroll the guide instead while one of its playlists has focus and, with no control focused, the guide or album header under the pointer.

In the Charts country menu, Tab and Shift+Tab scroll the focused country into view. Press Enter to select it.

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
| + | Like current song |
| _ | Dislike current song |
| ? | Keyboard shortcuts |
| CTRL/CMD + r | Reload |
| CTRL/CMD + q | Quit |

Previous restarts the current song once playback has passed three seconds. In the first three seconds, it only acts when there is an earlier song. The player, keyboard shortcuts, and desktop controls follow the same rule. A desktop seek past the end of a song advances when Next is available. If there’s no next song, both Next and that seek leave the current song playing.

Right-click a song, card or collection for its menu. Use ↑ and ↓ to move between actions or Home and End to jump to the first or last action. The menu scrolls to the focused action.

In podcast episode notes, use Tab and Shift+Tab to move through links. Press Enter to open the focused link.

On an artist page opened in a narrow window, **About** shows the first four lines of a longer biography. Click it, or press Enter while it has focus, to show or hide the rest. A page opened in a wider window and then narrowed shows the whole biography. Either way, Tab and Shift+Tab move through its links and scroll them into view. Press Enter to open the focused link.

The player keeps the selected tab when you change tracks. Lyrics, Comments and Related show when their content is unavailable.

Comments load as you scroll. Open a thread to read replies. When YouTube Music offers **Show more replies**, choose it to keep reading or **Hide replies** to return to the conversation list.

The player's tabs take one Tab stop. With a tab focused, the left and right arrows move between tabs instead of seeking, and the up and down arrows or Enter open the focused tab.

When YouTube Music has timings for a song, Lyrics highlights the line being sung and keeps it in view. Scroll to read elsewhere; the lyrics return to the current line about three seconds after you stop. Click a line to play from it. Songs without timings show plain lyrics.

In short windows with enough width, the player moves the tabs and queue beside the artwork or video to keep both usable.

**Add to queue** and **Play next** show the first song in an empty queue. Press Play to start listening. When playback is stopped, Next and Previous select songs without starting playback. Desktop controls show the selected duration when available, including when switching between Song and Video.

Adding, scheduling, or removing a queued song shows a confirmation, including in **Up next**.

While searching, scroll through suggestions or use ↑ and ↓ to reveal and select them. Press Enter to open the selected suggestion. Click a linked artist or album beneath a song to open its page instead of playing the song.

On a podcast show page, Tab and Shift+Tab move through the Play, title, and menu controls for each episode. The list scrolls to reveal the focused episode.

In **Save to playlist**, use Tab and Shift+Tab to move through the destinations. The list scrolls to the focused playlist. Press Enter to choose it.

While dragging a song in **Up next**, press Escape to cancel the move. Press Escape again to close the player page. Leaving Up next, shuffling, or replacing the queue also cancels the move.

In an editable playlist, drag a song by its grip to the top or bottom edge of another row. Hold it near the top or bottom of the list to scroll to more songs. Escape cancels the drag. **Move up** and **Move down** are also available in the song menu.

In an editable playlist, Tab reveals each Suggestions control as it receives focus. Press Enter on **Refresh** for a new batch or on **Add to playlist** to save a song. Suggested songs stay out of the playlist's count and Play all until YouTube confirms an add. If the song is already saved, use Tab to reach **Add anyway** or Escape to return to the song.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for building from source, tests and running a development build next to your installed app. Report security issues privately as described in [SECURITY.md](SECURITY.md).

## License

MIT. Third-party attributions are in [NOTICE](NOTICE).
