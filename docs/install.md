# Installation and updates

[Latest release](https://github.com/AksharP5/yt-music-gpui/releases/latest) · [Linux](#linux) · [macOS](#macos) · [Windows](#windows) · [Build from source](../CONTRIBUTING.md#setup)

## Linux

Use x86_64 Linux with glibc 2.39 or newer and a Vulkan or OpenGL driver. This includes Arch, Ubuntu 24.04+, Debian 13+, Fedora and openSUSE Tumbleweed. Launch the app from a desktop session with `XDG_RUNTIME_DIR` set. Sign-in requires that directory to be backed by RAM, as it normally is under `/run/user`.

Choose either a system package or a home-folder installation. Uninstalling keeps your library, settings and saved account.

### Home folder

Run the following command to install or upgrade. The script checks for missing packages and asks before running `sudo`.

```sh
curl -fsSL https://github.com/AksharP5/yt-music-gpui/releases/latest/download/install.sh | sh
```

To check an existing installation, download `install.sh` from the release and run `sh install.sh --check-deps`. It checks system dependencies, yt-dlp and Deno. Rerun the install command above to repair the playback tools.

For a local archive, keep the Linux `.tar.gz` and its matching `.sha256` file together. Run `sh install.sh --archive /path/to/release.tar.gz`. The installer may still download yt-dlp or Deno.

To uninstall, run `sh install.sh --uninstall` or use the published script.

```sh
curl -fsSL https://github.com/AksharP5/yt-music-gpui/releases/latest/download/install.sh | sh -s -- --uninstall
```

### System packages

Download the package for your distribution from the [latest release](https://github.com/AksharP5/yt-music-gpui/releases/latest). Run the matching command in the download directory.

| Distribution | Command |
| --- | --- |
| Debian or Ubuntu | `sudo apt install ./yt-music-gpui_*_amd64.deb` |
| Fedora | `sudo dnf install ./yt-music-gpui-*.x86_64.rpm` |
| openSUSE | `sudo zypper install --allow-unsigned-rpm ./yt-music-gpui-*.x86_64.rpm` |
| Arch or Omarchy | Copy [PKGBUILD](../packaging/PKGBUILD) to an empty directory and run `makepkg -si` there. |

The app tells you when a new version is available. Install the newer package or remove it with your package manager.

### Proxies

The app uses the proxy in `https_proxy` or `all_proxy`. To play songs through a SOCKS proxy, use mpv 0.42 or newer. Older versions play only through an HTTP proxy, which they read from `http_proxy`.

## macOS

Requires Apple Silicon and macOS 12 or newer. The disk image includes all dependencies.

1. Open `yt-music-gpui-*-aarch64-macos.dmg` and drag **YouTube Music** into **Applications**.
2. Launch the app. If macOS blocks it because it’s not notarized, choose **Done**.
3. Open **System Settings > Privacy & Security**, click **Open Anyway** next to YouTube Music and confirm. On macOS 14 and earlier, you can also Control-click the app in Applications and choose **Open** twice.

To upgrade manually, replace the app using a newer disk image. To uninstall, move the app to the Trash. Your library and settings stay in `~/Library/Application Support/yt-music-gpui`.

## Windows

Extract `yt-music-gpui-*-x86_64-windows.zip` to a writable folder. Run `yt-music-gpui.exe` there. Keep the bundled libraries and `helpers` folder with it.

The app creates a **YouTube Music** Start menu shortcut so Windows can name it in the media controls. If a browser shortcut already uses that name, the player puts its shortcut in the **YouTube Music GPUI** folder. Launch the player once after moving it to update the shortcut.

To upgrade manually, quit the player and extract the new archive over the existing folder. To uninstall, quit the player, remove the extracted files and delete only the Start menu shortcut that points to `yt-music-gpui.exe`. Your queue, settings and saved account stay in `%LOCALAPPDATA%\yt-music-gpui`.

## Signing in

See [supported browsers and sign-in steps](../README.md#sign-in). You can close the browser after verification. If your browser is unsupported, change the default browser and choose **Try again**, or close the dialog to stay in guest mode.

- **Linux** uses a Secret Service keyring such as GNOME Keyring or KWallet. Chromium-based browsers on KDE also use `kwallet-query`. Firefox needs an existing default profile. Source builds need the PyGObject and GIO packages listed in [Setup](../CONTRIBUTING.md#setup). Without a keyring, you can keep the session in memory. **Save without a keyring** stores it unencrypted in a user-only file.
- **macOS** uses Keychain. A Chromium-based browser may ask for access to its Safe Storage key. After an app update, Keychain may ask for your login password to read the saved session.
- **Windows** encrypts the session for your Windows account. If the app can’t read your default browser, it offers an installed browser it can read. Close Chromium or Helium before returning to the app so they release the session.

[Session storage and sign-out](../SECURITY.md#what-the-app-does-with-your-session)

## Updates

Open **Settings > About** to check for a stable release, retry a download or enable automatic installation. When automatic checks and installs are on, the first retry is after 15 minutes. The wait doubles on each failure up to six hours.

Linux home-folder installs, macOS and Windows verify the downloaded files and their signed build provenance. See the [update verification details](../SECURITY.md#in-app-linux-home-folder-updates). Select **Restart to update** to switch immediately.

### If the app offers Open release

- **Linux** keeps your install unchanged if verification fails or a system dependency is missing. Check dependencies and rerun the installer. The installer also updates yt-dlp and Deno when required. A staged update starts the next time you open the app.
- **macOS** needs write access to the app’s folder. The staged copy replaces the app when you restart or quit. If replacement fails, the previous version remains available and automatic installation skips that release. Replace the app from the disk image.
- **Windows** needs a writable folder on a filesystem that can replace a running app. FAT and exFAT can’t. Missing files also prevent installation. Extract a complete release to a supported folder. Updates run on restart or quit, resume at the next launch if interrupted, and keep files you added.

### Older versions

| Version | How to update |
| --- | --- |
| All platforms through 0.2.53 | Update manually once. These versions can’t check for updates. |
| macOS through 0.2.55 | Replace the app from a newer disk image. |
| Windows through 0.2.66 | Extract a newer archive over the existing installation. |
| Linux home-folder installs through 0.2.72 | Rerun the installer if an update needs newer playback tools. |

Starting with 0.2.60, in-app verification runs in Rust. Earlier versions with this feature required `gh` 2.68.0 or newer.
