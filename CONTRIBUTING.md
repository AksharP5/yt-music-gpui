# Contributing

Bug reports, fixes and focused features are welcome. For a larger change, open an issue first so we can agree on the approach before you write it.

## Setup

To build on Linux, use stable Rust, a C compiler, pkg-config, the libmpv headers and development files for EGL, GLES, Wayland, X11, Xext, xcb, xkbcommon, xkbcommon-x11, fontconfig and FreeType. On Arch, install `base-devel` and use the dependency lists in [`packaging/PKGBUILD`](packaging/PKGBUILD). On Debian and Ubuntu, [the CI setup](https://github.com/AksharP5/yt-music-gpui/blob/main/.github/actions/setup/install-linux) lists the build packages.

To run the Linux app, you need a working Vulkan driver. Playback requires `libmpv.so.2`, which the player thread loads once the first frame has drawn, or at the first play if that comes sooner. `--help` and `--version` work without it. Put `yt-dlp` and `deno` on your desktop session's `PATH`. The player won't start without yt-dlp, even in guest mode. yt-dlp uses Deno when a stream needs JavaScript.

Sign-in on Linux needs system Python 3, xdg-utils and libsecret's `secret-tool`, plus KWallet's `kwallet-query` on KDE Plasma for Chromium-family browsers. Firefox also needs PyGObject and GIO introspection (`python-gobject` and `glib2` on Arch, `python3-gi` and `gir1.2-glib-2.0` on Debian and Ubuntu). Without a Secret Service keyring, you can keep the session in memory or choose **Save without a keyring** (see [SECURITY.md](SECURITY.md)).

On macOS, install Xcode's command line tools and `brew install mpv yt-dlp deno`, then build with `cargo build --release --locked`. See [Release](#release) to package it as an app. Source builds use Homebrew's libmpv; the macOS app ships an LGPL libmpv built from source (see [Release](#release)). On macOS, sign-in runs the browser reader with Apple's `/usr/bin/python3` from the command line tools; the app uses its bundled Python. Media keys and Control Center's Now Playing work on macOS, and CI checks the build on Apple Silicon with macOS 15.

On Windows, install Rust with the MSVC toolchain, build with `cargo build --release --locked`, and put `libmpv-2.dll` from mpv's release `libmpv-*-x86_64-w64-mingw32-lgpl.zip` next to the executable or in an absolute directory on `PATH`. `--help` and `--version` work before the DLL is installed. The app opens no console window, embeds its icon and keeps its title bar dark in Windows' Light mode; PowerShell waits for its output only in a pipeline, as in `yt-music-gpui --version | Out-String`. [The CI setup](https://github.com/AksharP5/yt-music-gpui/blob/main/.github/actions/setup/action.yml) pins the DLL version CI and `packaging/windows-zip.py` use. The release archive bundles yt-dlp, Deno and Python in `helpers` next to the executable; a build without that folder uses the `yt-dlp.exe` and `deno.exe` on your `PATH` and can't sign in, because the browser reader runs only on the bundled Python. To sign in from a source build, copy `helpers` from a release archive next to the executable. The Windows build plays audio and video, which needs libmpv 0.42 or newer for its Direct3D 11 renderer, with System Media Transport Controls (SMTC), including cover art in the media flyout, and notification-area background playback. CI builds it, runs its tests, plays signed-out audio and draws video on Windows Server 2025.

## Build and install from source

```sh
git clone https://github.com/AksharP5/yt-music-gpui
cd yt-music-gpui
bin/build
bin/install
```

To check a change in the running app, use `bin/build --quick` and open `target/quick/yt-music-gpui`. It is optimized like a release, but skips the whole-program pass that makes every release build take minutes, so it rebuilds in seconds. Use `bin/build` only for the app you install, ship or measure for size.

On Linux, `bin/install` copies the app to `~/.local/bin` and the launcher, icon and licenses under `${XDG_DATA_HOME:-~/.local/share}`. It does not install dependencies or the reviewed yt-dlp; with any other yt-dlp version, signed-in lookups fall back to guest extraction. Deno runs the player JavaScript for yt-dlp, including when guest playback falls back to yt-dlp. Node, Bun and QuickJS are never used (see [SECURITY.md](SECURITY.md)).

The Linux launcher works even if `~/.local/bin` is missing from the desktop's `PATH`. Run `~/.local/bin/yt-music-gpui --version` to see the app version and the yt-dlp and Deno paths the app detects in your shell.

## How playback works

The player runs on its own thread (`src/player.rs`). It blocks on mpv's IPC socket, a command eventfd and the extractor's output. A stopped player blocks without a timer when it has no prepared track or active lookup.

A clicked song uses a native, cookie-free player request (`src/player/native.rs`) on a persistent lookup worker (`src/player/stream.rs`) that skips the watch page and never waits on yt-dlp. YouTube gives some guest sessions only the start of most songs, so the first lookup of a session asks for its stream's last byte, and a refusal gets a new session before anything plays. yt-dlp keeps its own guest session, and `src/ytdlp_resolver.py` checks it the same way. A retry after playback fails checks the guest stream again even if another song just passed. Live streams play from the HLS playlists the same request names. If the lookup fails, or the chosen format needs JavaScript to decode its URL, the same play falls back to yt-dlp. The next song is prepared in the background.

At launch, `HomePrefetch` starts guest Home or account restore. A GPUI worker reads the library and queue while the window opens. The app applies the saved content settings before it uses any prefetched Home results. The app shows saved Home and sidebar data while it fetches fresh copies. It prefetches History after Home arrives.

The disk cache (`src/page_cache.rs`) also stores Explore, Library, Liked Music and up to 200 recently visited browse pages, including playlists, albums, artists, charts, discographies and podcast shows. The browse pages share a 16 MiB limit. The app evicts the least recently used pages first. A sort or filter that reloads a page in place leaves the saved default view intact. See [the security policy](SECURITY.md) for what the cache stores and when it expires.

Once the first page has loaded, the app also prepares the song Play would start while nothing plays, such as the one restored at launch, or with an empty queue fetches the visitor ID the first click needs and opens its connection to the player host. Signed-in High audio quality and video above 1080p always go through yt-dlp, which uses your account to get Premium formats. Signed in, yt-dlp also asks a TV client. YouTube holds a TV client's stream until its pre-roll ad would have ended and refuses it before then, so the player waits for the time yt-dlp reports, at most a minute, before opening it. Signed out, yt-dlp skips the TV client, so no play waits.

While the pointer rests on a song's Play control, the app finds the song's stream, unless yt-dlp would have to. Pages, queues and the player's tabs load from their controls the same way (`src/app/read_ahead.rs`).

Starting a playlist, album or mix fetches its queue on a separate worker so it can start while song details or radio recommendations are still loading. A second worker lets the next click start while an earlier queue is still loading. The latest playback request decides which queue the app uses.

Signed out, YouTube Music lists most album songs as their music videos, which can be different recordings. Each row's credits still name the song, so album pages play that (`Track::prefer_credited_song`). An album's queue has no credits, so the app reads the album's own playlist alongside it and takes the songs from there (`AlbumSongs` in `src/watch.rs`). The **Song/Video** switch still offers the videos.

Account playback uses an extractor (`src/ytdlp_account.py`) reviewed against one yt-dlp release, pinned in that file. If the version differs, the app falls back to guest streams and says so. It does the same when yt-dlp takes more than three seconds to give its version, after a second try if the first was made during launch. A weekly CI job tests each new yt-dlp release so the pin can be bumped. The app hands the account to the extractor as one JSON line on its stdin. Credentials never appear in an argument, an environment variable or a file.

Playback sockets and the extractor live in a private directory under `$XDG_RUNTIME_DIR` (`/tmp` on macOS, where `$TMPDIR` can be too long for a socket path; `%LOCALAPPDATA%\yt-music-gpui\runtime` on Windows), removed on normal shutdown, SIGTERM and SIGINT. The queue, preferences and guest library live in `${XDG_DATA_HOME:-~/.local/share}/yt-music-gpui/library.json` (`~/Library/Application Support/yt-music-gpui/library.json` on macOS, `%LOCALAPPDATA%\yt-music-gpui\library.json` on Windows).

Skipping tracks changes the selection immediately. Guest History adds each song when playback starts. Skips and repeated shuffles of upcoming songs save after 200 ms without further input. Quitting flushes pending changes. An abrupt exit during a burst can lose the latest selection, History entries or shuffle order. Episode bookmarks and explicit library edits keep their earlier save deadlines.

Moving through an unchanged queue can save its index and guest History alongside resume positions in `library.progress.json`. Volume, playback speed and repeat changes can use the same file. This works from the first change if `library.json` already has a checkpoint ID. The player recovers the smaller file only when the IDs match. Quit normally before switching to an older version so the latest changes reach `library.json`. If copying a running profile, keep both files together.

Pausing, seeking or quitting saves the current song's position for the next launch. When quitting during playback, the app uses the desktop clock between player samples. Starting that song elsewhere still plays it from the beginning. Episodes also keep individual bookmarks and update them every 30 seconds during playback.

If the app can't read an existing `library.json`, it leaves the file untouched and shows a warning until you dismiss it. Hover over the warning for details. Guest likes, queue edits and preference changes last until you quit.

If a song still won't open after a retry, the app stops mpv and keeps that song selected, even if mpv already started the next one.

YouTube slows a request for more than about 10 MB to 30 KB/s, so podcasts, long mixes and videos download in parts of 10 MB. This needs mpv 0.42 with curl, or FFmpeg 8.1. Older versions still play, but can take seconds to seek.

libmpv can report a truncated download as the end of a track. When playback stops well before the measured duration, the app requests a fresh stream and resumes the same track at its last confirmed position. It retries again only after 30 seconds of playback since the last retry; seeking doesn't count as playback, so a stream that keeps failing at the same spot stops with an error. Play then tries again from where it stopped.

New queue entries save the artist runs with their public browse destinations. An empty `details.credits` means the field had no links. Older entries have only `details.links`, which also includes secondary columns. A lone Alex link could have come from the visible subtitle or from a hidden field. Both inputs produced the same file, so Alex stays plain until playback supplies a fresh credit.

For older files, the player restores a multi-artist credit when all valid artist IDs have distinct titles and their ordered titles cover the entire artist field, separated by ` & `, `, `, ` feat. `, ` and `, or ` x `. This preserves both links in “Björk feat. Arca”. It assumes those links belong to the displayed credit. Even a complete list could have come from a secondary column in the old format. Album links require a single matching album destination.

### Profiling a packaged build

`bin/profile APP_PID 30` samples a running Linux release build for 30 seconds. Launch with `--guest` to keep process statistics available to the profiler. It sums proportional set size (PSS) and CPU time across the app and its child processes.

To compare two builds, use a fresh guest profile for each run with the same window size, public track and volume, and turn off autoplay so each run plays the same thing. Check the executable checksum. Let the window and artwork settle, sample idle memory, then start playback and sample again once the position advances. Run each build several times, alternating the order.

## Validate

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
bin/test
bin/test-install
```

Outside tests, Clippy rejects the calls that can crash the app: `unwrap`, `expect`, `panic!`, `unreachable!`, `todo!`, `unimplemented!`, byte-index string slicing and unchecked `Instant`/`SystemTime` subtraction (see `[lints.clippy]` in `Cargo.toml`). Handle the failure instead. For a true invariant, put `#[expect(clippy::..., reason = "...")]` on the narrowest item that needs it.

CI runs the same checks on every pull request. Files that already passed aren't checked again (`.github/files-hash` picks the ones that count). So after a merge, `main` skips the checks, unless the merge changed `Cargo.toml`, `Cargo.lock` or `.github`. A pull request that only edits the guides skips them too, if its title starts with `docs`. Editing the README's keyboard shortcuts still runs them, as a test compares those with the app. To land several pull requests quickly, branch each one from the one before: their checks run at the same time, and rebasing after each merge then takes seconds to pass. A daily run on `main` covers everything. A weekly job fails if a library in `Cargo.lock` has a published vulnerability; update that library to a fixed version, usually with `cargo update -p NAME`. `bin/build` and `bin/test` use two jobs unless `CARGO_BUILD_JOBS` is set.

In a new Git worktree, `bin/build`, `bin/test` and `bin/test-native` first copy the main checkout's compiled dependencies with `bin/seed-target`, so only the app itself compiles. On Btrfs, XFS and APFS the copy shares disk space with the original. Run `bin/seed-target` yourself before plain `cargo` commands. It does nothing once the worktree has a `target` folder.

## Integration tests

Tests that need the network, libmpv, yt-dlp, a keyring or a desktop session are marked `#[ignore]`, and each ignore reason says what the test needs and what it touches. List them and run one by name:

```sh
bin/test -- --ignored --list
bin/test -- --ignored --exact player::tests::embedded_extractor_binds_the_selected_account
```

No test signs in to a real Google account. Do not add one that does. Use synthetic cookies and accounts, as the existing tests do.

- **yt-dlp contracts** (`quality_selectors_respect_audio_classes_and_video_caps`, `embedded_extractor_binds_the_selected_account`) run offline but need a Python with the yt-dlp version pinned in `src/ytdlp_account.py`. Set `YT_DLP_TEST_PYTHON` to that interpreter if `python3` has a different version, or `YT_DLP_TEST_ZIPAPP` to an absolute path of the official zipapp to test that instead of a pip install. CI runs both on every pull request.
- **Resolver reuse** (Linux and macOS). Run `bin/test -- --ignored player::stream::tests::warm_` to check process reuse and account changes offline. These tests use `YT_DLP_TEST_ZIPAPP` when set. Otherwise they use the same yt-dlp as the app.
- **libmpv** (`plays_with_the_installed_libmpv`) checks the player's options against the installed libmpv with a short silent file. On all three platforms, `verifies_https_with_the_installed_libmpv` checks that it rejects a self-signed loopback server and plays a public Google audio sample over HTTPS. On macOS and Windows, `reads_long_streams_in_parts_with_the_installed_libmpv` checks that it downloads a long file in parts. The Linux CI job also renders a local timed caption at 720p, 1080p and 1440p with CC on and off. That check needs a libmpv build with a PNG encoder.
- **Live tests** use public YouTube Music endpoints as a guest, run synthetic extractors offline, or use the local desktop services listed below. `catalog::tests::live_owned_playlist_suggestions` reads with your saved account and needs `YT_MUSIC_LIVE_PLAYLIST` set to an editable playlist's `VLPL…` browse ID. It sends no edits and does not save refreshed credentials.
- **Keyring and browser tests** (`live_keyring_removal_is_idempotent`, `live_default_browser_profile_resolves_omarchy_launcher`) use your desktop session. They create only a synthetic keyring entry and read only browser profile metadata.
- **macOS Keychain** (`live_keychain_saves_reads_and_forgets_the_account`) saves, reads and removes a synthetic account under the app's real item name, so it refuses to run unless `HOME` is a scratch home that holds every keychain on its search list. Create one with `HOME=$scratch security create-keychain -p PASSWORD $scratch/Library/Keychains/login.keychain`, which becomes that home's default, then run `CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup" HOME="$scratch" bin/test -- --ignored --exact auth::tests::live_keychain_saves_reads_and_forgets_the_account` and remove the folder afterwards.

### Native window tests

The tests in `src/app/native_tests/` and the `native_` tests in `src/app/player_page/comments.rs` open real windows. They refuse to run unless:

- `YT_MUSIC_NATIVE_TESTS=1` is set,
- `XDG_RUNTIME_DIR` is a directory you own, mode 0700, directly under `/tmp`,
- `XDG_DATA_HOME` and `XDG_CACHE_HOME` are separate directories inside it,
- the session bus comes from `dbus-run-session`.

Together these keep the tests away from your library, saved account, keyring and media keys. GPUI's application loop cannot restart within one process, so each test needs its own process and a fresh runtime. The tests set their own volume to 0.

For the full suite on Linux, use a RAM-backed `/tmp` as CI does. The tests that exercise sign-in need it.

On Linux the screen reader check needs `at-spi2-core`, `dbus-daemon` and `busctl`. It starts a private AT-SPI bus so it can activate the registry without the desktop’s systemd session.

On Linux, `bin/test-native` loads the bundled Roboto before system fonts so a different installed version won't change the pixel checks. It sets `FONTCONFIG_FILE` only for the test run and keeps system fonts available for fallback.

The Linux tests default to 1× so the display's DPI doesn't change pixel comparisons or round a window across a layout breakpoint. Tests named `*_at_fractional_scale` still use 1.5×. To check another scale, run a focused test with `GPUI_X11_SCALE_FACTOR=1.25 bin/test-native app::native_tests::search::an_album_songs_number_plays_it_like_its_title`.

`bin/test-native` runs them that way, one after another on your display, and keeps going after a failure. With `--displays N` it runs N at a time, each on its own Xvfb display that refreshes 240 times a second, which finishes the suite in about two minutes on four cores. That needs `xvfb` and `xrandr`. It unsets `WAYLAND_DISPLAY`, because some tests compare window pixels through X11 and ImageMagick's `import`, and stops a test that hangs for ten minutes.

```sh
bin/test-native                    # every native test except the two timing measurements below
bin/test-native --offline          # also skip the tests that reach YouTube
bin/test-native --offline --displays 8  # on Linux, eight at a time on virtual displays
bin/test-native app::native_tests::search::tab_reaches_the_clear_button
```

Each run's files, including screenshots from the render checks, stay in the `/tmp/yt-music-native.*` directory it prints. Remove them when you are done.

CI runs `bin/test-native --offline` on every pull request, on eight virtual displays. YouTube blocks GitHub’s runners. List tests that need YouTube in the `online` array in `bin/test-native`. `--offline` skips those tests and rejects a named run that includes one.

On Linux with Sway 1.12 and `wtype`, run `bin/test-wayland target/debug/yt-music-gpui` after building. It opens the player on a private headless display before the keyboard layout arrives, reconnects a keyboard, checks that the input method follows the search caret, then quits with Ctrl+Q.

### Performance checks

Run these with `--profile bench` and `--nocapture`, and compare results on the same machine. The native ones need the same private environment as the native tests above.

```sh
bin/test --profile bench -- --ignored --exact player::tests::measure_local_guest_playback --nocapture
bin/test --profile bench player::tests::local_actor_wakeups_and_latency -- --ignored --nocapture --test-threads=1
bin/test --profile bench -- --ignored --exact library::tests::large_queue_preference_save_latency --nocapture
bin/test --profile bench -- --ignored --exact app::native_tests::performance::carousel_render_work_and_height_stay_bounded_while_scrolling --nocapture
bin/test --profile bench -- --ignored --exact app::native_tests::suggestions::suggestions_refresh_cost_with_loaded_playlist --nocapture
```

The two player measurements use silent local audio and null audio output; give `measure_local_guest_playback` a private, RAM-backed `XDG_RUNTIME_DIR`. Set `YT_MUSIC_COMMENTS_PROFILE=1` when running the native comments test to sample the app with `bin/profile`.

The Linux performance job in CI compares the pull request with its base commit on:

- the stripped binary size, built without link-time optimization,
- local playback timings and playback-test memory (`measure_local_guest_playback`), with the app's two-arena glibc cap,
- how many requests the fast lookup sends between Play and mpv opening the stream, for a prepared play, the first unprepared play and a later one (`measure_play_requests`, against a local server),
- launch to the first frame and to the first Home frame, and memory on a settled Home. The app is built with `--cfg ytm_perf`, which prints frame timestamps and reads Home from the fixture in `YTM_PERF_HOME`. It runs under a private bus, with every connection sent to a closed port. Each launch gets a fresh profile, but each build keeps its Mesa shader cache across launches and fills it in one unrecorded launch, as a user's machine would; recompiling GPUI's shaders in software adds about 300 ms and 20 MiB.

CI enforces the size and request limits in `bin/performance-budget.json`. It warns about playback timing regressions and reports startup times and memory use. Shared runners vary, and Xvfb uses software rendering.

The playback and package tests use `--profile bench`. The startup check builds the app with `--release` and `--cfg ytm_perf`. Both use 16 code generation units and disable link-time optimization. Published binaries use one code generation unit and fat LTO. To compare builds locally, run `bin/check-performance BASE_COMMIT`. Pass the reviewed yt-dlp zipapp as the second argument to skip the download.

Use `--only size`, `--only playback` or `--only startup` for a single measurement. Startup requires `DISPLAY` and opens windows on that display. CI measures the full release size on `main` daily and after merges that change `Cargo.toml`, `Cargo.lock` or `.github`.

CI runs the three on separate machines and saves each candidate build for 14 days, named by the files and compiler that made it. The base is the candidate of the pull request merged before, so its saved build is measured instead of building it again.

## Run an isolated instance

On Windows, the app allows one instance per login session and locks `%LOCALAPPDATA%\yt-music-gpui\library.lock` to prevent two sessions from writing to the same library.

On Linux, the app allows one instance per runtime directory and per library directory. Run this from your Linux desktop session after `bin/build --quick`. The development build gets its own home, runtime, library and cache under your session's RAM-backed `XDG_RUNTIME_DIR`. The private session bus keeps it away from your saved account and media keys.

```sh
case "${WAYLAND_DISPLAY:-}" in
  ""|/*) wayland="${WAYLAND_DISPLAY:-}" ;;
  *) wayland="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ;;
esac
runtime=$(mktemp -d "${XDG_RUNTIME_DIR:?Run this from your Linux desktop session}/yt-music-dev.XXXXXX") &&
mkdir -p "$runtime/home" "$runtime/data/yt-music-gpui" "$runtime/cache" &&
printf '%s\n' '{"volume":0}' > "$runtime/data/yt-music-gpui/library.json" &&
HOME="$runtime/home" \
WAYLAND_DISPLAY="$wayland" \
PIPEWIRE_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
PULSE_RUNTIME_PATH="$XDG_RUNTIME_DIR/pulse" \
XDG_RUNTIME_DIR="$runtime" \
XDG_CONFIG_HOME="$runtime/home/.config" \
XDG_DATA_HOME="$runtime/data" \
XDG_CACHE_HOME="$runtime/cache" \
  dbus-run-session --config-file=bin/private-bus.conf -- target/quick/yt-music-gpui --guest
```

`mktemp -d` creates the directory with mode 0700. The initial library mutes playback. `WAYLAND_DISPLAY`, `PIPEWIRE_RUNTIME_DIR` and `PULSE_RUNTIME_PATH` still point to your desktop session. `dbus-run-session` gives the instance a private bus, so it cannot reach your keyring or claim the media keys, and `bin/private-bus.conf` stops that bus from starting desktop portals that would outlive the run. `--guest` skips the saved account. Remove `$runtime` after the development instance exits.

## Commits and pull requests

Use one to three lowercase words separated by hyphens for branch names, such as `guest-likes`. Release branches use `release-X-Y-Z`.

Pull request titles and commits follow [Conventional Commits](https://www.conventionalcommits.org/) with a scope when one fits, for example `fix(auth): read signed-in Zen sessions while the browser is open` or `feat(playback): embed video`. Common types are `feat`, `fix`, `perf`, `docs`, `ci` and `build`.

Keep each pull request to one change. Say what was broken or missing from a user's point of view, how you fixed it, and how you checked it in the running app. Include a screenshot or recording for UI changes. Name tests for the behavior they check.

CI checks branch names, pull request titles, and attribution in commits and descriptions. Leave out co-author trailers, generator footers and bot commits. To update a branch, run `git fetch origin` and `git merge origin/main` locally.

Never commit cookies, account data or keyring contents.

## Release

Releases are x86_64 Linux binaries built on Ubuntu 24.04, an Apple Silicon macOS app built on GitHub's macOS 15 runner, and a portable x86_64 Windows archive built on GitHub's `windows-2025` runner. Merging only runs CI; it never publishes a release or deploys anything. Releases are immutable once published, only repository admins can create or move `v*` tags, and the release build refuses a tag whose commit is not on `main`.

1. Set the release version in `Cargo.toml` and refresh `Cargo.lock` with `cargo check`. Merge the reviewed version change.
2. Tag that commit with `git tag vX.Y.Z`, matching `Cargo.toml`, then `git push origin vX.Y.Z`.
3. The Release workflow builds with `--locked`, tests the tarball, `.deb` and `.rpm` in Ubuntu, Debian, Fedora and openSUSE containers, builds the macOS `.dmg` and Windows `.zip` (`packaging/windows-zip.py`), signs build provenance attestations, checks that the updater in installed apps accepts them, and publishes them with their SHA-256 checksums, `install.sh` and a dependency report.

The tagged run stops before signing or publishing if a build or package test fails. Fix the problem and release the next version. When a release changes packaging, dependencies or the release workflow, find problems before using up a version: run the Release workflow with `workflow_dispatch` on the branch. It uploads the same files as the `linux-x86_64`, `macos-aarch64` and `windows-x86_64` artifacts without creating a release. Check `dependencies.txt` for direct dynamic dependencies and the highest required glibc symbol version.

Download the artifact and test the installer without touching an existing installation. Keep the matching `.tar.gz.sha256` beside the tarball:

```sh
home=$(mktemp -d)
HOME="$home" XDG_DATA_HOME="$home/data" sh install.sh --archive /absolute/path/yt-music-gpui-X.Y.Z-x86_64-linux.tar.gz
HOME="$home" XDG_DATA_HOME="$home/data" sh install.sh --check-deps
HOME="$home" XDG_DATA_HOME="$home/data" sh install.sh --uninstall
rm -r -- "$home"
```

To build the macOS app locally, first build the LGPL libmpv it ships. `packaging/macos-libmpv.sh` builds mpv with `-Dgpl=false` and FFmpeg without GPL or nonfree parts, from sources pinned by SHA-256, into one `libmpv.2.dylib` that loads only macOS frameworks, and fails if either is configured otherwise. Install Xcode's command line tools and pkg-config (`brew install pkgconf`). Use Python 3.13, 3.14 or 3.15 for the pinned build tools:

```sh
python3.13 -m venv /tmp/libmpv-tools
/tmp/libmpv-tools/bin/pip install --require-hashes -r packaging/macos-build-requirements.txt
PATH="/tmp/libmpv-tools/bin:$PATH" packaging/macos-libmpv.sh target/libmpv
LIBMPV_PREFIX=$PWD/target/libmpv cargo build --release --locked
/tmp/libmpv-tools/bin/python packaging/macos-dmg.py dist
```

`packaging/macos-dmg.py` puts that libmpv in the app, adds the pinned yt-dlp, Deno and Python, signs the app ad hoc and writes `dist/yt-music-gpui-X.Y.Z-aarch64-macos.dmg` with its `.sha256`. It fails unless every FFmpeg library in libmpv reports LGPL 2.1 and mpv reports `-Dgpl=false`, and if anything in the app loads a library from outside macOS. The app declares the newest minimum macOS among its binaries. CI builds and tests with the same libmpv, cached until the recipe changes. Test the app with Homebrew unreadable and a scratch home:

```sh
home=$(mktemp -d)
mkdir -p "$home/Library/Application Support/yt-music-gpui"
echo '{"volume":0}' > "$home/Library/Application Support/yt-music-gpui/library.json"
env -i HOME="$home" PATH=/usr/bin:/bin:/usr/sbin:/sbin TMPDIR="$(getconf DARWIN_USER_TEMP_DIR)" \
  sandbox-exec -p '(version 1)(allow default)(deny file-read* (subpath "/opt/homebrew") (subpath "/usr/local"))' \
  "/path/to/YouTube Music.app/Contents/MacOS/yt-music-gpui" --guest
```

Container `--version` checks do not prove that graphics, audio or sign-in work, so test playback with the installed binary using the isolated instance recipe above.

`src/ytdlp_account.py` holds the reviewed yt-dlp version and zipapp SHA-256, plus the fallback Deno version, archive SHA-256 and download size, and the SHA-256 of the Deno archives the macOS app and the Windows archive bundle. Packaging copies them into `runtime-pins.json`, which the release build, the installer and the in-app Linux updater read; nothing else pins these versions. The Python the macOS app runs yt-dlp with is pinned in `packaging/macos-dmg.py`, the Windows one and its root certificates in `packaging/windows-zip.py`, and libmpv's sources in `packaging/macos-libmpv.sh`. When changing them, verify the official release hashes, run `bin/test-install` and both yt-dlp contracts, and test the zipapp's resident resolver and bundled EJS solver. The in-app Linux updater downloads the pinned yt-dlp and Deno when a release changes them; the app downloads no other tools and no solver scripts. `cargo test live_v0_2_72 -- --ignored` runs a real update into a temporary home folder.
