# Security policy

YouTube Music GPUI signs in with your browser's YouTube session, so a bug that leaks or misuses that session is a security issue.

## Reporting a vulnerability

Report it privately through [GitHub's private vulnerability reporting](https://github.com/AksharP5/yt-music-gpui/security/advisories/new), not in a public issue. Include the version or commit, your OS (and desktop on Linux), and the steps to reproduce. Don't include real cookies, tokens or account details; a description of where they appear is enough.

You'll get a reply within a week. Fixes land on `main`; there are no maintained release branches.

## What the app does with your session

- It reads YouTube cookies from your default browser profile when you connect an account, and saves the confirmed session in your desktop keyring through Secret Service on Linux, or in your login keychain on macOS. It reads that same profile again only when YouTube rejects the saved session, at launch or while you use the app, and keeps the renewed session only if it belongs to the same account. On macOS, with a Chromium-family browser, that read can ask again for the browser's Safe Storage key.
- On macOS the session is a generic password item named `yt-music-gpui`. Its access list holds only the app build that saved it, so another program, or a newer build of the app, has to ask you before reading it. Saving removes any existing item and adds a fresh one with its own access list. If another item appears before the add, saving fails. For Chromium-family browsers the app itself reads the browser's Safe Storage key from your keychain, so macOS asks on the app's behalf, and passes it to the browser reader on its stdin. The reader runs on the app's own Python, or Apple's `/usr/bin/python3` for source builds, never a Python in your home folder. Choosing **Always Allow** trusts only that build of the app, never Python or the `security` tool. Safari is not supported: its cookies are readable only by apps with Full Disk Access.
- On Linux, if no Secret Service is running, it saves nothing until you choose **Save without a keyring**. That stores the session unencrypted in `account-session` in the app's data folder (`$XDG_DATA_HOME/yt-music-gpui`, usually `~/.local/share/yt-music-gpui`), with mode 0600. The file is written to a new private temporary file and renamed into place, and the app refuses to read it if it is a link, belongs to another user or is readable by anyone else. Firefox, and Chromium-family browsers without a keyring, keep the same cookies unencrypted in your home folder. A renewed session is written back only while the existing session file passes those checks and can be decoded. Once a keyring saves the account, the file is deleted.
- Without that choice it never writes cookies to disk in plaintext, except the copy of a locked browser database on macOS described below. The browser reader hands the session back through a pipe on macOS and an in-memory file on Linux. Signed-in playback writes the cookies and the account to play as to yt-dlp's stdin. They never appear in its command line, its environment or a file, and yt-dlp keeps them in memory with no cookie file to save them back to.
- libmpv verifies HTTPS certificates when it fetches media streams and captions.
- Playback runtime files (the mpv socket and the extractor script) live in a private directory under `$XDG_RUNTIME_DIR` (on macOS, a directory under `/tmp` that the app checks is owned by you and closed to everyone else). The app sets a zero core dump limit for itself and its children. On Linux it also disables dumping in the kernel before reading account credentials, including in the browser reader and the account playback extractor. This covers systems with a crash reporter such as Apport. External tools such as the desktop keyring helper run under their system's crash reporting policy.
- When the browser holds its cookie database locked, the app reads a copy instead. On Linux the copy is in `$XDG_RUNTIME_DIR`, and sign-in stops unless that directory is RAM-backed. macOS has no RAM-backed folder, so the copy goes to a new folder only you can open in your per-user temporary directory and is deleted as soon as it is read. If the app crashes during that read, the `yt-music-session-*` folder stays in the temporary directory until macOS clears it. Firefox and Zen keep that database unencrypted in your home folder anyway; Chromium-family values stay encrypted in the copy.
- Signing out removes the saved session from the keyring and deletes the session file. Switching accounts replaces it.
- To make cold launches and first tab switches fast, the app caches public display fields for Home, sidebar playlists, Library and Liked Music under `<cache>/pages` (`0700` directory, `0600` files on Unix, written atomically with symlink refusal and a 7-day expiry). Cookies, credentials, visitor IDs, read continuations and server mutation tokens are never written to this cache. Entries are scoped by guest mode or a non-reversible domain-separated hash of the signed-in account identity; signing out or switching accounts wipes the directory atomically and cancels pending writes.
- An empty `account-saved` file in the app's data folder records that the keyring holds an account, so a keyring that can't be read is reported only to people who signed in. It holds no account data, and signing out removes it.
- Automatic update checks send a read-only HTTPS request to `github.com/AksharP5/yt-music-gpui/releases/latest` without following redirects and without cookies or account data, validating that the redirect points to a stable `vX.Y.Z` tag in this repository. Automatic checks can be turned off in **Settings → About**.

In scope: anything that exposes, persists or sends the session somewhere other than YouTube; local privilege or file-permission problems; code execution through crafted service responses. Out of scope: YouTube's own services, and anything that requires an already-compromised user account on your machine.

## Release installer

The installer trusts this repository's release build, its build dependencies, GitHub's HTTPS service and your distribution's package repositories. The app tarball and checksum come from the same GitHub Release. That checksum detects corrupted or partial downloads, not a compromised maintainer account or release. Each release file also has a GitHub build provenance attestation that records the workflow run, tag and commit that built it. To check that a download came from this repository's release workflow for the release you meant, run this with that release's tag:

```sh
gh attestation verify FILE --hostname github.com --repo AksharP5/yt-music-gpui \
  --signer-workflow AksharP5/yt-music-gpui/.github/workflows/release.yml \
  --source-ref refs/tags/vX.Y.Z
```

With `--repo` alone, any file this repository's workflows built passes, including an older release's. The check shows where a file was built, not that the source is safe.

A downloaded yt-dlp zipapp must match its upstream checksum and the hash reviewed in `src/ytdlp_account.py`. During upgrades, the installer can reuse an existing private copy if its ownership, permissions and reviewed hash all match. The optional private Deno archive must match its reviewed hash too. These pins reject changed upstream assets; they cannot protect against a compromised app release that changes the pins. Updating helpers requires a new reviewed app release and re-running the installer. The app never downloads tools or JavaScript solver scripts.

The app removes inherited Python import-path overrides from its yt-dlp commands. The warm resolver uses Python's isolated mode, as does the Python bundled with the macOS app.

Signed-in and some guest playback runs YouTube's player JavaScript through Deno with yt-dlp's flags, which grant no file, process, network or environment permissions; only Deno's own cache and storage area are writable. This is Deno's permission sandbox, not an operating-system sandbox: a bug in Deno's JavaScript engine could give that code your user's access. Keep a system Deno updated; the private copy updates when you re-run the installer.

The installer refuses root, asks before running any package command with sudo, rejects archive paths and links, and anchors destination writes to checked directory descriptors. The app only prefers private tools whose file and parent directories through `HOME` belong to the current user and are not writable by group or others. This does not defend against root or another process already running as your user. Uninstall checks its manifest and file hashes; it keeps modified files, library data, settings and saved accounts.

### In-app Linux home-folder updates

On x86_64 Linux installs created in your home folder with `install.sh`, the app can install newer stable releases directly from **Settings → About** or via the separate opt-in **Install updates automatically** toggle (off by default). It never downloads or runs `install.sh`, never invokes `sudo`, and never falls back to checksum-only installation:

- Resolves the exact `vX.Y.Z` tag through GitHub's git-ref API (peeling annotated tags to the exact commit SHA) and downloads the tarball, `.sha256`, and Sigstore attestation bundle over HTTPS with a strict GitHub host allowlist and no cookies or credentials.
- Verifies both the archive's SHA-256 checksum and its signed Sigstore SLSA v1 build provenance attestation natively in Rust (`src/updates/sigstore.rs`) against pinned Sigstore Public Good Fulcio Root/Intermediate CAs and Rekor v1/v2 log keys, with zero `unsafe` code and no external `gh` CLI. Verification requires a valid Rekor Signed Entry Timestamp (SET) authenticating `integratedTime` and the canonicalized log entry, verifies the RFC 6962 Merkle inclusion proof and C2SP signed-note checkpoint whenever present, validates the X.509 `codeSigning` chain at `integratedTime` and `DSSEv1` signature, enforces all Fulcio GitHub Actions OIDC extensions (issuer, `github-hosted` runner, repository URI, exact `refs/tags/vX.Y.Z` ref, exact commit SHA and release workflow signer URI), and checks that the SLSA v1 statement subject matches the exact archive filename and SHA-256.
- Unpacks the archive in Rust without following links or path segments, checks `runtime-pins.json` against the installed `yt-dlp` hash and Deno version, checks required shared libraries, and verifies the staged binary's `--version` output before replacing anything. It stages in a hidden folder under `~/.local/share/yt-music-gpui`, not `/tmp`, which is often mounted `noexec`.
- Requires a valid `install-manifest.json`, safe user-owned non-group/world-writable directories (`O_NOFOLLOW`), and an unmodified installed binary. User-modified non-binary files are preserved, replacements follow the installer's two-phase `previous_sha256` atomic write protocol with rollback on error, and restarts happen only when you click **Restart to update**. If verification or runtime checks fail, the installation stays untouched and the app offers **Open release**.

### In-app macOS updates

On Apple silicon Macs, the app downloads the release `.dmg`, its `.sha256` and its attestation bundle the same way, and verifies them with the same native pure-Rust Sigstore SLSA v1 verifier, with no external `gh` CLI needed. Only then does it mount the image read-only with `hdiutil`, check that the app inside reports the expected `--version`, and copy it into a hidden folder beside the installed app with `ditto`. Any failure up to here leaves the installed app untouched and offers **Open release**. When you click **Restart to update** or quit, the two bundles swap in one `renamex_np` call, so the running app never uses the new release's files. The hidden copy is named for the version it was staged for, so the next launch can tell what happened: it deletes the old bundle after a swap, and if the swap failed it deletes the unused copy, keeps the previous app and offers **Open release** for that version. It deletes only hidden update folders your account owns, never links.

## Packages

The `.deb` and `.rpm` come from the same release build and binary as the tarball and trust the same sources, plus the nFPM packaging tool, pinned by version and SHA-256. The build downloads the yt-dlp zipapp and Deno and fails unless both match the reviewed hashes in `src/ytdlp_account.py`, then ships them in `/usr/lib/yt-music-gpui`.

The packages are not signed. Their `.sha256` files come from the same GitHub Release, so they detect corrupted downloads, not a compromised maintainer account or release. Installing a local package as root runs no package scripts from this project. The bundled yt-dlp and Deno change only when you install a newer package; your distribution does not update them, so Deno security fixes reach packaged installs only through a new app release.

The app uses the packaged helpers only when each file and every directory up to `/` belongs to root and is not writable by group or others. The packaged app prefers them over installer copies in your home folder; the script-installed app and source builds prefer their own.

Each release build installs the `.deb` in clean Ubuntu 24.04 and Debian 13 containers and the `.rpm` in clean Fedora 43 and openSUSE Tumbleweed containers. It checks that dependencies resolve, the packaged app prefers the bundled helpers over a trusted copy in HOME while a copy outside `/usr/bin` prefers the HOME copy, the app refuses the bundled helpers once their directory is writable by others or owned by another user, yt-dlp accepts the bundled Deno, and removal leaves none of the package's files. The test plays a silent local file through libmpv with no audio output; it does not exercise graphics, audio devices, sign-in or online playback.

## macOS app

The `.dmg` comes from the same release workflow, built on GitHub's macOS 15 runner. The app is signed ad hoc, not with an Apple Developer ID, and is not notarized, so macOS asks you to approve it once. Its `.sha256` detects corrupted downloads, not a compromised maintainer account or release. Like every release file, it has a build provenance attestation you can check with `gh attestation verify`, as described under [Release installer](#release-installer).

Its libmpv and dependencies are built in the release workflow from sources pinned by SHA-256 in `packaging/macos-libmpv.sh`. The resulting library loads only macOS frameworks. `Contents/Resources/licenses/LIBRARIES.txt` lists the sources, versions and licenses. The yt-dlp zipapp and Deno must match the reviewed hashes in `src/ytdlp_account.py`, and the Python that runs yt-dlp must match the hash in `packaging/macos-dmg.py`. All of these update only with a new app release.

The app uses the yt-dlp, Deno and Python in its own `Contents/Resources` only when each file and every directory up to the `.app` belongs to the owner of the app's executable and is not writable by group or others. Anyone who could change them could change the app itself. Otherwise it falls back to a trusted copy in your home folder, then `PATH`.

## Windows portable archive

`yt-music-gpui-X.Y.Z-x86_64-windows.zip` comes from the same release workflow, built on GitHub's `windows-2025` runner with `packaging/windows-zip.py`. It bundles mpv's official LGPL `libmpv-2.dll`, downloaded and checked against the SHA-256 pinned in `.github/actions/setup/action.yml`, and fails the build unless FFmpeg reports LGPL and mpv reports `-Dgpl=false`. Like every release asset, it ships with a `.sha256` file and a GitHub build provenance attestation you can verify with `gh attestation verify`.
