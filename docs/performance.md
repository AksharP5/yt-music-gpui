# Performance

The [v0.2.108 Linux executable](https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.108) is **23.8 MB**.

[Startup and playback](#startup-and-playback) · [Playback controls](#playback-controls) · [Playlists](#playlists) · [Liked Music](#liked-music) · [Saved albums](#saved-albums) · [Saving a queue](#saving-a-queue) · [Volume and seeking](#volume-and-seeking) · [Speed and repeat](#playback-speed-and-repeat) · [Restoring a queue](#restoring-a-queue)

## Startup and playback

| Desktop | Songs liked and queued | First frame | First cached playlist title visible |
| --- | ---: | ---: | ---: |
| Sway | 100 | 230 ms → 198 ms | 242 ms → 210 ms |
| Sway | 10,000 | 229 ms → 202 ms | 243 ms → 219 ms |
| Hyprland | 100 | 252 ms → 202 ms | 261 ms → 212 ms |
| Hyprland | 10,000 | 239 ms → 206 ms | 249 ms → 213 ms |

Times show [v0.2.107](https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.107) → [v0.2.108](https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.108). We alternated the published Linux builds offline in guest mode on Sway and nested Hyprland, each at 1200 × 752. Each median covers 12 launches per build and configuration with a warm cache. Each launch restored the same song at 0:43.

The first frame sent to Wayland can arrive before the playlists appear. We matched the first title against a reference image to measure when you can read it. The README reports this time on Sway with 100 songs. In v0.2.108, [the first window can open while the app scans installed fonts](https://github.com/AksharP5/yt-music-gpui/pull/1586).

### Playback

On Arch Linux, a benchmark build of v0.2.108 reported the first progress update a median of **52 ms** after the player received a play request (15 starts) and **50 ms** after switching tracks (600 changes). The test plays two silent files in turn with audio output disabled. It excludes network time.

Follow the [performance test setup](../CONTRIBUTING.md#performance-checks) and run the test three times.

```sh
bin/test --profile bench -- --ignored --exact player::tests::measure_local_guest_playback --nocapture
```

Pool the three sets of samples before taking the median of each field. `first_position_ms` measures the first play per player. `warm_switch_ms` measures the next 40 plays.

### Earlier streaming tests

| Linux guest mode | Median |
| --- | ---: |
| Resume saved queue | **138 ms** |
| Next song | **14 ms** |

The [streaming tests](https://github.com/AksharP5/yt-music-gpui/pull/1113) used [build `d722bb3`](https://github.com/AksharP5/yt-music-gpui/commit/d722bb39ed1e25e2af6a3e4cff658bd836497335) on Arch Linux with an Intel Core i5-14400F, NVIDIA RTX 5060 and headless Sway. We ran the release build with `--cfg ytm_perf` and muted audio. Each figure is the median of seven MPRIS requests after one warm-up.

Resume measured from Play until mpv’s clock advanced past the saved position. We sent Play about five seconds after Home appeared. The clock reports in roughly 50 ms steps. We sent Next after 15 seconds of playback and timed how long mpv took to report the new song playing.

### Saving the library

Resuming the last song in guest mode [skips a duplicate History update](https://github.com/AksharP5/yt-music-gpui/pull/1415) when its details are unchanged. With 10,000 songs liked and queued, this cut library writes from two to one (16.73 MB → 8.36 MB). Both builds saved progress on quit. These are medians from four resumes per optimized Linux build using silent local audio.

A separate [change to the library format](https://github.com/AksharP5/yt-music-gpui/pull/1420) omits empty fields. With the same library size, saving a playback speed change wrote 7.66 MB in v0.2.103, down from 8.36 MB in v0.2.102. Both versions could reopen each other’s files.

## Playback controls

| Input to next frame, median | [v0.2.97](https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.97) | [v0.2.98](https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.98) |
| --- | ---: | ---: |
| Seek forward five seconds | 3.81 ms | **2.28 ms** |
| Change repeat mode | 3.68 ms | **2.17 ms** |
| Adjust volume | 3.69 ms | **2.11 ms** |
| Scroll Liked Music | 4.32 ms | **2.83 ms** |
| Scroll the queue | 5.19 ms | **3.00 ms** |

We alternated the published Linux builds for eight runs each, offline in guest mode with 10,000 songs liked and queued. We timed each Wayland input until the app submitted its next frame to Sway (1200 × 750). Each build received 416 keypresses and 480 wheel events per list. We verified each keyboard action through MPRIS.

Across the three shortcuts, the 95th percentile fell from 6.03 to 4.39 ms. [GPUI now sorts focus targets when you press Tab](https://github.com/AksharP5/yt-music-gpui/pull/1344). Startup took longer. The median time to first frame rose from 238 to 252 ms over ten launches per build with the same library.

After a volume change, the [library writer](https://github.com/AksharP5/yt-music-gpui/pull/1321) made **128 write calls** per save, down from 1,022. Both versions wrote 8.36 MB. These are medians over 24 saves per build on Btrfs.

At 1060 × 720, [volume and repeat sit behind a menu](https://github.com/AksharP5/yt-music-gpui/pull/1331). With the menu closed, 40 volume changes and 13 repeat changes over MPRIS drew 43 frames in v0.2.95 and **zero** in v0.2.96. Median CPU time on the main thread fell from 44.1 ms to **1.5 ms** per run. We alternated six runs per build using the same paused queue and verified the settings when we opened the menu.

Once the app detects an outage, [only the offline banner checks for a connection](https://github.com/AksharP5/yt-music-gpui/pull/1403). A local proxy counted 5 attempts in 15 seconds, down from 10 with a song paused or waiting to play. A stopped player made 5 attempts in both builds.

## Playlists

### Opening a cached playlist

| Mouse release to first song | [v0.2.100](https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.100) | [v0.2.101](https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.101) |
| --- | ---: | ---: |
| Country Hotlist, 51 songs | 7.7&nbsp;ms | **6.6&nbsp;ms** |
| 1,000 songs | 8.5&nbsp;ms | **6.1&nbsp;ms** |
| 8,000 songs | 29.8&nbsp;ms | **10.5&nbsp;ms** |
| 8,000 songs, return visit | 27.4&nbsp;ms | **9.3&nbsp;ms** |

These medians use a 55 ms press. In v0.2.101 the app [starts reading on mouse down](https://github.com/AksharP5/yt-music-gpui/pull/1394) and [reuses unchanged playlists](https://github.com/AksharP5/yt-music-gpui/pull/1393). With a 14 ms press on an 8,000-song playlist, the wait fell from 28.9 to 21.8 ms. With no delay between press and release, the wait rose from 29.8 to 32.2 ms.

We alternated the Linux builds offline in guest mode on Sway (1200 × 750, focused). We timed the first visible title on 12 visits per build to each smaller playlist. The larger lists used synthetic songs. For 8,000 songs we timed 18 first visits each at 55 and 14 ms, 30 immediate clicks and 36 returns at 55 ms.

After 36 visits across three 8,000-song playlists, memory use fell from 395.5 MiB to 281.7 MiB (median proportional set size over four runs per release).

### Reopening a playlist after Back

After Back, [v0.2.102 reuses the previous copy](https://github.com/AksharP5/yt-music-gpui/pull/1406) when you click the same card and the saved playlist is unchanged.

| 8,000 songs, mouse release to first visible title | v0.2.101 | v0.2.102 |
| --- | ---: | ---: |
| 55 ms press | 11.4&nbsp;ms | **7.5&nbsp;ms** |
| 14 ms press | 22.5&nbsp;ms | **20.7&nbsp;ms** |
| Immediate release | 30.3&nbsp;ms | **7.6&nbsp;ms** |

We alternated the published Linux builds offline in guest mode on Sway at 1200 × 750. Each cell is the median of 24 returns to a synthetic playlist. Smaller lists changed little. With a 55 ms press and 100 songs, the median rose from 4.0 to 4.7 ms over 10 returns per build.

### Choosing a song

| Click to next frame, median | [v0.2.99](https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.99) | [v0.2.100](https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.100) |
| --- | ---: | ---: |
| [First click](https://github.com/AksharP5/yt-music-gpui/pull/1385) | 14.06&nbsp;ms | **9.09&nbsp;ms** |
| [Choose another song](https://github.com/AksharP5/yt-music-gpui/pull/1371) | 6.80&nbsp;ms | **5.23&nbsp;ms** |

In v0.2.100, the queue shares song details with the playlist from the first click. [Play next and Add to queue](https://github.com/AksharP5/yt-music-gpui/pull/1389) reuse the same data. In both versions, [the rows stayed in place](https://github.com/AksharP5/yt-music-gpui/pull/1372) on all 48 returns from the player.

We opened a cached playlist of 8,000 synthetic songs in offline guest mode on Sway (1200 × 750). We launched each Linux release 32 times, alternating which ran first. On eight launches per release we also switched songs six times. We timed each click from mouse release to the next frame submitted to Wayland, excluding audio startup. We checked the selected song and saved queue order after each run.

### Saving a rating

For a playlist with 5,000 songs, [moving song copies to the cache writer](https://github.com/AksharP5/yt-music-gpui/pull/1401) cut the median time the UI thread spent applying a confirmed rating from 3.57 to 0.61 ms. We measured 132 changes per Linux build with a simulated account. This excludes the network request.

## Liked Music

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

## Saved albums

We opened [Library](https://github.com/AksharP5/yt-music-gpui/pull/1247) offline in guest mode with 5,000 synthetic albums and two queued songs. The albums had no artwork. We alternated the published Linux builds in a 1200 × 750 Sway window.

| Median over 8 launches per build | v0.2.88 | v0.2.89 |
| --- | ---: | ---: |
| Click to frame | 15.29&nbsp;ms | **13.00&nbsp;ms** |
| Extra memory | 7.54&nbsp;MiB | **1.59&nbsp;MiB** |

We measured from mouse release to the next frame sent to Wayland. Extra memory is the change in the app’s proportional set size (PSS) from just before the click to about 0.6 seconds later.

## Saving a queue

| Save 5,000 songs on Linux | Before | In v0.2.90 |
| --- | ---: | ---: |
| UI time to open the picker and confirm | 3.83&nbsp;ms | **0.011&nbsp;ms** |
| Match the reply to the queue | 33.56&nbsp;ms | **3.32&nbsp;ms** |

The [playlist picker](https://github.com/AksharP5/yt-music-gpui/pull/1253) keeps the queue as it was when you clicked Save. In a GPUI window on Wayland with a test account, we timed the UI work to open the picker and confirm the selection.

The [reply test](https://github.com/AksharP5/yt-music-gpui/pull/1251) starts with a parsed response and ends when the background worker has matched each song to its playlist entry. The table uses a reply in queue order. When we sorted the reply by video ID in descending order, the median fell from 33.12&nbsp;ms to **4.02&nbsp;ms**. We checked every title, video ID and playlist entry ID.

Both tests used 5,000 songs with 10% repeats. Each figure is the median of 18 timed iterations after warm-up on Linux. We used Cargo's test profile and passed `-Copt-level=2` only to the app crate. Dependencies kept their test settings. The timings exclude drawing, time spent choosing a playlist and network requests.

## Volume and seeking

With 10,000 songs liked and queued, [v0.2.107 saves volume, speed and repeat changes](https://github.com/AksharP5/yt-music-gpui/pull/1578) in a small progress file. A normal quit folds those changes into the library.

| 12 changes before pressing Play | Bytes written in v0.2.106 | Bytes written in v0.2.107 | Writer CPU time |
| --- | ---: | ---: | ---: |
| Volume keys | 72,594,774 | 1,716 | 69.3 ms → 1.0 ms |
| Repeat | 72,594,749 | 1,428 | 69.4 ms → 1.2 ms |
| Playback speed | 72,594,755 | 1,500 | 71.6 ms → 1.0 ms |
| Next, seek, volume and speed, repeated three times | 72,595,444 | 2,535 | 68.9 ms → 1.1 ms |

These are medians from four runs per published Linux build in offline guest mode. We waited at least 380 ms between changes so all 12 saved separately. We counted bytes the library writer sent to the OS before quit, excluding the final save. After each run, we reopened the library with v0.2.106 and verified the selected song, position, volume, speed and repeat setting.

[Dragging straight up or down on the seek bar](https://github.com/AksharP5/yt-music-gpui/pull/1412) keeps the preview at the same time. In a 400 × 800 window, the app drew **zero extra frames** during that movement, down from 99. CPU time on the UI thread fell from 91 to **7.2 ms**. We sent 80 moves at 60 per second on Sway with 10,000 tracks queued. These medians cover four runs per optimized Linux build and exclude drags that change the preview time.

When you adjust the volume or seek before pressing Play, the player responds immediately. It [saves the final value](https://github.com/AksharP5/yt-music-gpui/pull/1270) after 200 ms without another adjustment. If you quit mid-drag, the app saves your last volume setting before it closes.

[Undoing a change within 200 ms](https://github.com/AksharP5/yt-music-gpui/pull/1339) now skips the save. With 10,000 songs liked and queued in Linux guest mode, five quick Right–Left pairs before playback rewrote `library.json` five times (41.8 MB) in v0.2.96 and **zero times** in v0.2.97. Both saved the final volume change on quit.

| Rewrites of `library.json` | v0.2.91 | v0.2.92 |
| --- | ---: | ---: |
| Raise the app’s volume from 10% to 90% in 40 steps | 40 | **1** |
| Press `=` eight times to raise the volume | 8 | **1** |
| Press Right eight times before playback | 8 | **1** |
| Press Left eight times at 0:00 | 8 | **0** |

We alternated the published Linux builds offline in guest mode, running each test five times with 100 and 10,000 synthetic songs. We sent volume updates through MPRIS every 25 ms and spaced key presses 70 ms apart. We counted file replacements on a memory-backed filesystem and checked the saved values and song order after quitting.

With 10,000 likes, the 40 volume changes wrote **1.90 MB** of library data, down from 75.86 MB. Median CPU time on the library writer thread fell from 112.5 ms to **2.9 ms**. The app responded to all 40 updates in both versions.

## Playback speed and repeat

Changing speed keeps a paused song in place. During playback, [desktop controls track the new speed between updates](https://github.com/AksharP5/yt-music-gpui/pull/1281). Speed and repeat changes apply immediately. The app saves them after 200 ms without another adjustment or when you quit, whichever comes first.

| Changing speed from 1× to 2× in 40 steps on Liked Music | v0.2.93 | v0.2.94 |
| --- | ---: | ---: |
| Library saves | 40 | **1** |
| Data written by the app | 334.6&nbsp;MB | **8.4&nbsp;MB** |
| Library writer CPU time | 382.78&nbsp;ms | **9.54&nbsp;ms** |
| Main thread CPU time | 84.95&nbsp;ms | **2.31&nbsp;ms** |
| Frames sent to Wayland during the adjustment | 30 | **0** |

Changing speed leaves the paused Liked Music page alone. The speed label in Playback settings still updates. On Home, sending the same repeat request 12 times saved the library **once**, down from 12 times.

We alternated the published Linux builds for five runs each, offline in guest mode with 10,000 synthetic songs liked and queued, playback paused and a 1200 × 750 Sway window. We sent speed updates over MPRIS every 25 ms and repeat requests every 80 ms. We read back each value, counted file replacements on a memory-backed filesystem and checked the saved settings, queue and position after quitting. The table shows medians.

## Restoring a queue

Since v0.2.93 the app [reads the saved library while the window opens](https://github.com/AksharP5/yt-music-gpui/pull/1273). In v0.2.94 a queued song can [share memory with a liked song after a shuffle](https://github.com/AksharP5/yt-music-gpui/pull/1277) when the ID and all song details match.

| Saved queue | First frame | App memory |
| --- | ---: | ---: |
| 100 likes in order | 254&nbsp;ms → 255&nbsp;ms | 225.3&nbsp;MiB → 227.7&nbsp;MiB |
| 10,000 likes in order | 275&nbsp;ms → 247&nbsp;ms | 261.4&nbsp;MiB → 247.0&nbsp;MiB |
| 10,000 songs outside the 10,000 likes | 315&nbsp;ms → 283&nbsp;ms | 261.0&nbsp;MiB → 263.4&nbsp;MiB |

Each row compares v0.2.92 with v0.2.93. We alternated the published Linux builds in a 1200 × 750 Sway window, offline in guest mode with synthetic songs. The medians cover ten launches per build for matching lists and six for different lists.

We timed from launch to the first frame sent to Wayland and sampled the app’s proportional set size (PSS) about 350 ms later. Every launch restored the last song at 0:43 with volume at 31% and left the saved file unchanged.

With **10,000 shuffled likes**, median memory fell from 256.4 MiB in v0.2.93 to **239.1 MiB** in v0.2.94. The first frame took 290 ms and 286 ms respectively. We alternated ten launches per build using the same shuffle and checked that the next save preserved the song order, playback position and a newer credit in the queue.

## Local operations

| Local work in v0.2.83 | Median |
| --- | ---: |
| [Build a 500-album shelf](https://github.com/AksharP5/yt-music-gpui/pull/1227) | **0.42&nbsp;ms** |
| [Build a 10,000-song queue](https://github.com/AksharP5/yt-music-gpui/pull/1228) | **7.91&nbsp;ms** |
| Update the current song's details in that queue | **0.095&nbsp;ms** |
| Remove a song from the middle of that queue | **0.054&nbsp;ms** |

Building the queue took 5.81 ms before the change that made edits faster. These local measurements exclude network requests, playback and drawing the rest of the window. See [Performance checks](../CONTRIBUTING.md#performance-checks) to measure startup, playback and memory use on your machine.
