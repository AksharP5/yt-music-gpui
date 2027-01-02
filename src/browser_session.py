"""Read the explicitly confirmed browser profile's YouTube session only."""

from __future__ import annotations

import base64
import configparser
from contextlib import closing, contextmanager
import ctypes
import functools
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import time

YOUTUBE_HOSTS = ('.youtube.com', 'youtube.com', '.music.youtube.com',
                 'music.youtube.com', '.www.youtube.com', 'www.youtube.com')
# Browser: (desktop entries, user data directory under XDG_CONFIG_HOME, Secret Service application).
CHROMIUM = {
    "Chromium": (("chromium.desktop", "chromium-browser.desktop", "org.chromium.Chromium.desktop"),
                 "chromium", "chromium"),
    "Google Chrome": (("google-chrome.desktop", "com.google.Chrome.desktop"), "google-chrome", "chrome"),
    "Brave": (("brave-browser.desktop", "com.brave.Browser.desktop"), "BraveSoftware/Brave-Browser", "brave"),
    "Vivaldi": (("vivaldi-stable.desktop", "com.vivaldi.Vivaldi.desktop"), "vivaldi", "chrome"),
    "Microsoft Edge": (("microsoft-edge.desktop", "com.microsoft.Edge.desktop"), "microsoft-edge", "chromium"),
    # Helium and Ardia keep Chromium's unbranded Safe Storage item.
    "Ardia": (("ardia.desktop",), "ardia", "chromium"),
    "Helium": (("helium.desktop", "net.imput.helium.desktop"), "net.imput.helium", "chromium"),
}
# Snap desktop entry: (browser, profile root under ~/snap).
SNAPS = {
    "firefox_firefox.desktop": ("Firefox", "firefox/common/.mozilla/firefox"),
    "chromium_chromium.desktop": ("Chromium", "chromium/common/chromium"),
    "brave_brave.desktop": ("Brave", "brave/current/.config/BraveSoftware/Brave-Browser"),
}
# Bundle identifier: (browser, user data directory under ~/Library/Application Support).
MACOS = {
    "app.zen-browser.zen": ("Zen", "zen"),
    "org.mozilla.firefox": ("Firefox", "Firefox"),
    "org.chromium.Chromium": ("Chromium", "Chromium"),
    "com.google.Chrome": ("Google Chrome", "Google/Chrome"),
    "com.brave.Browser": ("Brave", "BraveSoftware/Brave-Browser"),
    "net.imput.helium": ("Helium", "net.imput.helium"),
    "com.ardia.browser": ("Ardia", "com.ardia.browser/Chromium"),
}
# ProgID that opens links, without its per-install suffix: (browser, user data directory under %LOCALAPPDATA%).
WINDOWS_CHROMIUM = {
    "ChromiumHTM": ("Chromium", "Chromium/User Data"),
    "HeliumHTM": ("Helium", "imput/Helium/User Data"),
    "ChromeHTML": ("Google Chrome", "Google/Chrome/User Data"),
    "BraveHTML": ("Brave", "BraveSoftware/Brave-Browser/User Data"),
    "MSEdgeHTM": ("Microsoft Edge", "Microsoft/Edge/User Data"),
}
# Zen registers Firefox's ProgIDs, so the program tells them apart: (browser, profile root under %APPDATA%).
WINDOWS_FIREFOX = {"firefox.exe": ("Firefox", "Mozilla/Firefox"), "zen.exe": ("Zen", "zen")}
FIREFOX = ("Firefox", "Zen", "LibreWolf")
UNAMBIGUOUS = "The browser has no unambiguous default profile. Set its default profile and retry."
# Fixed paths, so a program earlier on PATH never receives the browser's key.
SECRET_TOOL = "/usr/bin/secret-tool"
KWALLET_QUERY = "/usr/bin/kwallet-query"
DBUS_SEND = "/usr/bin/dbus-send"
# The app stops the whole browser read after 30 s, so all keyring lookups share
# a shorter deadline. On KDE, Secret Service gets only part of it, so KWallet
# still has time to answer when Secret Service hangs.
KEYRING_SECONDS = 24
KDE_SECRET_SERVICE_SECONDS = 10
UNDECRYPTABLE = "Could not decrypt the browser's YouTube session. " + (
    "Allow access to the browser's Keychain item and retry." if sys.platform == "darwin"
    else "Sign in to YouTube Music in that browser again, then retry." if sys.platform == "win32"
    else "Unlock your desktop keyring and retry.")
# Windows Chrome, Edge and Brave tie their cookies to the browser program itself.
# That is a security boundary, so the app never tries to get around it.
APP_BOUND = "{browser} doesn't let other apps read its sign-in on Windows."
UNKNOWN_BROWSER = "Your default browser isn't supported for sign-in."
OTHER_BROWSER = " Sign in to YouTube Music in Firefox or Zen, then try again."
IN_USE = ("{browser} keeps its sign-in locked while it's open. "
          "Close every {browser} window, then try again.")
UNSUPPORTED = UNKNOWN_BROWSER + " Sign in to YouTube Music in one of these, then try again: " + (
    "Zen, Firefox, Chromium, Google Chrome, Brave" if sys.platform == "darwin" else
    "Zen, Firefox, LibreWolf, Chromium, Google Chrome, Brave, Vivaldi, Microsoft Edge"
) + ", Helium or Ardia."
FIREFOX_APP = "org.mozilla.firefox"
LINUX_FIREFOX = ("firefox.desktop", "firefox-esr.desktop", f"{FIREFOX_APP}.desktop")
ZEN_FLATPAK = "app.zen_browser.zen.desktop"
ZEN = ("zen.desktop", "zen-browser.desktop")
LIBREWOLF = ("librewolf.desktop", "io.gitlab.librewolf-community.desktop")
LINUX_BROWSERS = (*LINUX_FIREFOX, *ZEN, ZEN_FLATPAK, *LIBREWOLF, *SNAPS,
                  *(desktop for desktops, _, _ in CHROMIUM.values() for desktop in desktops))
NATIVE_FIREFOX = (
    "/usr/bin/firefox",
    "/usr/lib/firefox/firefox",
    "/usr/lib64/firefox/firefox",
    "/usr/lib64/firefox/firefox.sh",
    "/opt/firefox/firefox",
    "/usr/lib/firefox-esr/firefox-esr",
)
FIREFOX_TARBALL_LINK = "/usr/local/bin/firefox"
FLATPAK = "/usr/bin/flatpak"
FIREFOX_PROFILE_OVERRIDES = {"XRE_PROFILE_PATH", "XUL_APP_FILE", "SELECTABLE_PROFILE_RESET_PATH"}
UNSUPPORTED_FIREFOX_ENV = "Firefox sign-in cannot use a custom profile environment."
UNSUPPORTED_FIREFOX = (
    "Firefox sign-in needs a stock native or Mozilla Flatpak launcher. "
    "Set one as your default browser and retry."
)
UNSUPPORTED_FIREFOX_FLATPAK = (
    "Could not verify the Mozilla Firefox Flatpak profile location. "
    "Check its filesystem and environment permissions and retry."
)


def browser_profile(desktop: str, installed: list[str], home: Path, config: Path) -> dict:
    """Resolve the default browser's profile. When it can't be read, name an installed browser that can."""
    try:
        return default_profile(desktop, home, config)
    except Unreadable:
        linux = sys.platform == "linux"
        for handler in LINUX_BROWSERS if linux else installed:
            try:
                if linux:
                    _, GLib, app = linux_app(handler)
                    profile = linux_profile(GLib, app, handler, home, config)
                else:
                    profile = default_profile(handler, home, config)
            except (ValueError, OSError, AttributeError, TypeError, configparser.Error):
                continue
            return offer(handler, profile["browser"], UNKNOWN_BROWSER)
        raise


def offer(handler: str, browser: str, reason: object) -> dict:
    return {"handler": handler, "browser": browser,
            "reason": f"{reason} You can sign in with {browser} instead."}


def default_profile(desktop, home, config):
    if sys.platform == "darwin":
        return macos_profile(desktop, home / "Library/Application Support")
    if desktop == ZEN_FLATPAK:
        # Flatpak's --persist=.zen maps the profile root into the app's data directory.
        return firefox_profile("Zen", (home / ".var/app/app.zen_browser.zen/.zen",))
    if desktop in ZEN or is_generated_aur_zen_launcher(desktop, home):
        return firefox_profile("Zen", (config / "zen", home / ".zen"))
    if desktop in LIBREWOLF:
        app = app_config(desktop, home, config)
        # Flatpak's --persist=.librewolf keeps the folder of earlier versions in the app's data directory.
        earlier = home if app == config else app.parent
        return firefox_profile("LibreWolf", (app / "librewolf/librewolf", earlier / ".librewolf"))
    if desktop in SNAPS:
        browser, directory = SNAPS[desktop]
        root = home / "snap" / directory
        return firefox_profile(browser, (root,)) if browser == "Firefox" else chromium_profile(browser, root)
    for browser, (desktops, directory, _) in CHROMIUM.items():
        if desktop in desktops:
            root = app_config(desktop, home, config) / directory
            if browser == "Ardia":
                root = ardia_root(home, root)
            return chromium_profile(browser, root)
    raise Unreadable(UNSUPPORTED)


def app_config(desktop: str, home: Path, config: Path) -> Path:
    """Flatpak gives each app its own config folder. Chrome and Brave name their native entries alike."""
    app = desktop.removesuffix(".desktop")
    if desktop_entry(desktop, home).get("X-Flatpak") == app:
        return home / ".var/app" / app / "config"
    return config


def data_dirs() -> tuple[Path, ...]:
    # The XDG spec says to ignore empty or relative paths and fall back to the defaults.
    dirs = tuple(
        path
        for raw in os.environ.get("XDG_DATA_DIRS", "").split(":")
        if raw and (path := Path(raw)).is_absolute()
    )
    return dirs or (Path("/usr/local/share"), Path("/usr/share"))


def desktop_entry(desktop: str, home: Path):
    for folder in (data_home(home), *data_dirs()):
        launcher = folder / "applications" / desktop
        if launcher.is_file():
            return read_entry(launcher)
    return {}


def read_entry(launcher: Path):
    entry = configparser.ConfigParser(interpolation=None, delimiters=("=",), default_section=None)
    entry.optionxform = str
    try:
        entry.read(launcher, encoding="utf-8")
        return entry["Desktop Entry"]
    except (configparser.Error, UnicodeError, KeyError):
        return {}


def ardia_root(home: Path, earlier: Path) -> Path:
    if os.environ.get("ARDIA_DATA_DIR"):
        raise ValueError("Ardia sign-in cannot use a custom data directory.")
    # Match ardia-launch: upgrades keep the earlier profile only for a regular Local State file.
    state = earlier / "Local State"
    if state.is_file() and not state.is_symlink():
        return earlier
    return data_home(home) / "ardia-gpui/Chromium"


def open_linux_browser(desktop: str, uri: str, home: Path, config: Path) -> dict:
    """Validate the browser's profile, then open the URI with the same desktop entry."""
    Gio, GLib, app = linux_app(desktop)
    profile = linux_profile(GLib, app, desktop, home, config)
    # Keep the browser's output out of the account helper's JSON response.
    context = Gio.AppLaunchContext()
    flags = GLib.SpawnFlags.STDOUT_TO_DEV_NULL | GLib.SpawnFlags.STDERR_TO_DEV_NULL
    try:
        launched = app.launch_uris_as_manager([uri], context, flags, None, None, None, None)
    except GLib.Error as error:
        raise ValueError(f"Could not open {profile['browser']}: {error.message}") from error
    if not launched:
        raise ValueError(f"Could not open {profile['browser']}.")
    return profile


def linux_profile(GLib, app, desktop: str, home: Path, config: Path) -> dict:
    if desktop in LINUX_FIREFOX:
        return linux_firefox_profile(GLib, app, desktop, home, config)
    return default_profile(desktop, home, config)


def linux_app(desktop: str):
    try:
        import gi

        gi.require_version("Gio", "2.0")
        from gi.repository import Gio, GLib

        # Newer GLib versions expose desktop entries in GioUnix.
        if hasattr(Gio, "DesktopAppInfo"):
            desktop_info = Gio.DesktopAppInfo
        else:
            gi.require_version("GioUnix", "2.0")
            from gi.repository import GioUnix

            desktop_info = GioUnix.DesktopAppInfo
    except (ImportError, ValueError, AttributeError) as error:
        raise ValueError(
            "Sign-in with this browser requires the system Python GObject bindings (PyGObject) and GIO."
        ) from error

    try:
        app = desktop_info.new(desktop)
    except TypeError:
        # PyGObject can raise instead of returning None for a missing entry.
        app = None
    if app is None or app.get_is_hidden():
        raise ValueError("The browser's launcher is missing or hidden. Set your default browser again and retry.")
    return Gio, GLib, app


def linux_firefox_profile(GLib, app, desktop: str, home: Path, config: Path) -> dict:
    flatpak = firefox_launcher(app, desktop)
    if not os.environ.get("HOME") or not home.is_absolute() or any(
        os.environ.get(key)
        for key in FIREFOX_PROFILE_OVERRIDES | {"GIO_LAUNCH_DESKTOP"}
    ):
        raise ValueError(UNSUPPORTED_FIREFOX_ENV)
    force_legacy = os.environ.get("MOZ_LEGACY_HOME", "").startswith("1")
    if flatpak:
        if os.environ.get("FLATPAK_BWRAP"):
            raise ValueError(UNSUPPORTED_FIREFOX_FLATPAK)
        downloads = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DOWNLOAD)
        root = firefox_flatpak_root(flatpak, home, config, downloads, force_legacy)
        if any((root / name).is_symlink() for name in ("profiles.ini", "installs.ini")):
            raise ValueError(UNSUPPORTED_FIREFOX_FLATPAK)
    else:
        if os.environ.get("MOZ_APP_DATA"):
            raise ValueError(UNSUPPORTED_FIREFOX_ENV)
        root = native_firefox_root(home, config, force_legacy)

    profile = firefox_profile("Firefox", (root,))
    if flatpak and not Path(profile["path"]).is_relative_to(root.resolve()):
        raise ValueError(UNSUPPORTED_FIREFOX_FLATPAK)
    return profile


def firefox_launcher(app, desktop: str) -> str | None:
    """Return the architecture for a stock Flatpak export, or None for native."""
    # D-Bus activation bypasses Exec. The supported stock entries use Exec.
    if (
        app.get_boolean("DBusActivatable")
        or app.get_boolean("Terminal")
        or app.get_string("Path")
    ):
        raise ValueError(UNSUPPORTED_FIREFOX)
    command = app.get_string("Exec") or ""
    marker = app.get_string("X-Flatpak")
    if marker is None and not app.has_key("X-Flatpak"):
        for executable in ("firefox", "firefox-esr", *NATIVE_FIREFOX, FIREFOX_TARBALL_LINK):
            if command in (f"{executable} %u", f"{executable} %U"):
                installed = shutil.which(executable)
                if installed and str(Path(installed).resolve()) in NATIVE_FIREFOX:
                    return None
    if marker == FIREFOX_APP and desktop == f"{FIREFOX_APP}.desktop":
        match = re.fullmatch(
            rf"{re.escape(FLATPAK)} run --branch=stable --arch=(x86_64|aarch64)"
            rf" --command=firefox --file-forwarding {re.escape(FIREFOX_APP)} @@u %u @@",
            command,
        )
        if match:
            return match[1]
    raise ValueError(UNSUPPORTED_FIREFOX)


def native_firefox_root(home: Path, config: Path, force_legacy: bool) -> Path:
    """Mirror the stock Firefox 161 legacy checks before using XDG_CONFIG_HOME."""
    legacy = home / ".mozilla/firefox"
    # Firefox checks for the path itself, including empty directories. The
    # MOZ_USER_DIR fallback is a marker, and still selects .mozilla/firefox.
    if force_legacy or legacy.exists() or (home / "mozilla").exists():
        return legacy
    return config / "mozilla/firefox"


def firefox_flatpak_root(
    arch: str, home: Path, config: Path, downloads: str | None, force_legacy: bool
) -> Path:
    """Verify effective Flatpak mounts and map its profile root to the host."""
    try:
        output = subprocess.run(
            [FLATPAK, "info", "--show-permissions", f"app/{FIREFOX_APP}/{arch}/stable"],
            check=True,
            capture_output=True,
            text=True,
            timeout=5,
        ).stdout
        permissions = configparser.ConfigParser(interpolation=None)
        permissions.optionxform = str
        permissions.read_string(output)
    except (OSError, subprocess.SubprocessError, UnicodeError, configparser.Error) as error:
        raise ValueError(UNSUPPORTED_FIREFOX_FLATPAK) from error

    def context_values(key: str) -> set[str]:
        return set(permissions.get("Context", key, fallback="").split(";")) - {""}

    # Flatpak reports merged app and user/system overrides. Additional mounts
    # can expose host home or replace sandbox directories; accept stock mounts.
    filesystems = context_values("filesystems")
    stock_filesystems = {
        "xdg-config/gtk-3.0:ro",
        "xdg-download",
        "xdg-download:rw",
        "/run/.heim_org.h5l.kcm-socket",
        "/run/udev:ro",
        "xdg-run/speech-dispatcher:ro",
    }
    profile_env = FIREFOX_PROFILE_OVERRIDES | {"HOME", "XDG_CONFIG_HOME", "MOZ_LEGACY_HOME"}
    environment = permissions["Environment"] if "Environment" in permissions else {}
    unset_environment = context_values("unset-environment")
    if (
        context_values("persistent") != {".mozilla"}
        or filesystems - stock_filesystems
        or profile_env.intersection(environment)
        or profile_env.intersection(unset_environment)
    ):
        raise ValueError(UNSUPPORTED_FIREFOX_FLATPAK)
    # Flatpak applies packaged environment settings over the inherited values.
    if "MOZ_APP_DATA" not in unset_environment and environment.get(
        "MOZ_APP_DATA", os.environ.get("MOZ_APP_DATA", "")
    ):
        raise ValueError(UNSUPPORTED_FIREFOX_ENV)

    # The stock download/GTK paths can be redirected to unusual host locations.
    shared = []
    if downloads and {"xdg-download", "xdg-download:rw"} & filesystems:
        shared.append(Path(downloads))
    if "xdg-config/gtk-3.0:ro" in filesystems:
        shared.append(config / "gtk-3.0")
    real_home = home.resolve()
    app_home = real_home / ".var/app" / FIREFOX_APP
    profile_mounts = (Path("mozilla"), Path(".mozilla"), app_home.relative_to(real_home))
    for path in shared:
        if path in (home, real_home):  # Flatpak skips disabled XDG user directories.
            continue
        for base, shared_path in ((home, path), (real_home, path.resolve())):
            for mount in profile_mounts:
                private = base / mount
                if shared_path.is_relative_to(private) or private.is_relative_to(shared_path):
                    raise ValueError(UNSUPPORTED_FIREFOX_FLATPAK)

    legacy = app_home / ".mozilla/firefox"
    modern = app_home / "config/mozilla/firefox"
    # Flatpak mounts .mozilla and the app's config directory independently.
    # A symlink can have a different target on the host and inside the sandbox.
    if any(path.resolve() != path for path in (legacy, modern)):
        raise ValueError(UNSUPPORTED_FIREFOX_FLATPAK)
    return legacy if force_legacy or legacy.exists() else modern


def is_generated_aur_zen_launcher(desktop: str, home: Path) -> bool:
    # GIO can register the browser executable under a generated userapp-* ID.
    if not desktop.startswith("userapp-") or not desktop.endswith(".desktop") or "/" in desktop:
        return False
    entry = read_entry(data_home(home) / "applications" / desktop)
    return entry.get("Type") == "Application" and entry.get("Exec") in (
        "/opt/zen-browser-bin/zen-bin %u", "/usr/lib/zen-browser/zen %u")


def macos_profile(bundle, support):
    # Safari keeps its cookies where only apps with Full Disk Access can read them.
    if bundle not in MACOS:
        raise Unreadable(UNSUPPORTED)
    browser, directory = MACOS[bundle]
    if browser in FIREFOX:
        return firefox_profile(browser, (support / directory,))
    return chromium_profile(browser, support / directory)


class Unreadable(ValueError):
    """This browser can never be read here, so another one has to be used."""


def windows_browser(chosen=""):
    """Resolve the browser that opens links, or the one the user chose instead.

    When the default can't be read, name an installed browser that can."""
    handler = chosen or default_link_handler()
    try:
        return {"program": str(link_program(handler)), "profile": windows_profile(handler)}
    except Unreadable as error:
        for handler in () if chosen else installed_link_handlers():
            try:
                browser = windows_profile(handler)["browser"]
            except (ValueError, OSError, AttributeError, TypeError, configparser.Error):
                continue
            return offer(handler, browser, error)
        raise ValueError(f"{error}{OTHER_BROWSER}") from None


def windows_profile(handler):
    program = link_program(handler)
    if program.name.lower() in WINDOWS_FIREFOX:
        browser, folder = WINDOWS_FIREFOX[program.name.lower()]
        # FirefoxURL-<install>: every installation has its own default profile.
        return firefox_profile(browser, (windows_folder("APPDATA") / folder,), handler.partition("-")[2])
    if handler.partition(".")[0] not in WINDOWS_CHROMIUM:
        raise Unreadable(UNKNOWN_BROWSER)
    browser, folder = WINDOWS_CHROMIUM[handler.partition(".")[0]]
    root = windows_folder("LOCALAPPDATA") / folder
    profile = chromium_profile(browser, root)
    # Only browsers that bind cookies to themselves keep this key.
    if "app_bound_encrypted_key" in local_state(root).get("os_crypt", {}):
        raise Unreadable(APP_BOUND.format(browser=browser))
    return profile


def windows_folder(variable):
    folder = Path(os.environ.get(variable, ""))
    if not folder.is_absolute():
        raise ValueError("Windows did not say where your browser keeps its profile.")
    return folder


def default_link_handler():
    """The ProgID Windows opens https links with: the user's choice, or the system's default."""
    query = ctypes.WinDLL("shlwapi").AssocQueryStringW
    query.argtypes = (ctypes.c_uint32, ctypes.c_int, ctypes.c_wchar_p, ctypes.c_wchar_p,
                      ctypes.c_wchar_p, ctypes.POINTER(ctypes.c_uint32))
    handler = ctypes.create_unicode_buffer(1024)
    size = ctypes.c_uint32(len(handler))
    if query(0, 20, "https", None, handler, ctypes.byref(size)) != 0:  # ASSOCSTR_PROGID
        raise Unreadable("Could not identify your default browser.")
    return handler.value


def installed_link_handlers():
    """ProgIDs of the installed browsers. Chromium's come last: they lock their cookies while open."""
    import winreg
    handlers = []
    for hive in (winreg.HKEY_CURRENT_USER, winreg.HKEY_LOCAL_MACHINE):
        try:
            with winreg.OpenKey(hive, r"Software\RegisteredApplications") as applications:
                paths = [winreg.EnumValue(applications, index)[1]
                         for index in range(winreg.QueryInfoKey(applications)[1])]
        except OSError:
            continue
        for path in paths:
            try:
                with winreg.OpenKey(hive, f"{path}\\URLAssociations") as links:
                    handlers.append(winreg.QueryValueEx(links, "https")[0])
            except (OSError, TypeError):
                continue
    return sorted(handlers, key=lambda handler: handler.partition(".")[0] in WINDOWS_CHROMIUM)


def link_program(handler):
    import winreg
    try:
        command = winreg.QueryValue(winreg.HKEY_CLASSES_ROOT, rf"{handler}\shell\open\command")
    except OSError:
        raise Unreadable(UNKNOWN_BROWSER) from None
    program = re.match(r'"([^"]+)"', command)
    if not program:
        raise Unreadable(UNKNOWN_BROWSER)
    return Path(program[1])


def local_state(root):
    return json.loads((root / "Local State").read_text(encoding="utf-8"))


def chromium_profile(browser, root):
    try:
        state = local_state(root)
    except FileNotFoundError:
        raise ValueError("Could not identify one browser profile directory. Open your browser once, then retry.") from None
    profiles = state.get("profile", {})
    # Links from other apps open in the profile that was used last.
    directory = profiles.get("last_used") or "Default"
    if not isinstance(directory, str) or directory == ".." or Path(directory).name != directory:
        raise ValueError(UNAMBIGUOUS)
    path = root / directory
    if not path.is_dir():
        raise ValueError("The configured browser profile is unavailable. Open the browser and retry.")
    name = profiles.get("info_cache", {}).get(directory, {}).get("name") or directory
    # A snap's "current" link moves on with each update, so keep it in the path.
    return {"browser": browser, "name": str(name), "path": str(path)}


def firefox_profile(browser, roots, install=""):
    roots = [root for root in roots if (root / "profiles.ini").is_file()]
    if len(roots) != 1:
        raise ValueError("Could not identify one browser profile directory. Open your browser once, then retry.")
    root = roots[0]
    profiles = configparser.ConfigParser(interpolation=None)
    profiles.read(root / "profiles.ini", encoding="utf-8")
    installs = configparser.ConfigParser(interpolation=None)
    installs.read(root / "installs.ini", encoding="utf-8")
    defaults = {section["Default"] for section in installs.values() if "Default" in section}
    defaults.update(section["Default"] for key, section in profiles.items()
                    if key.startswith("Install") and "Default" in section)
    if installs.has_option(install, "Default"):
        defaults = {installs[install]["Default"]}
    if len(defaults) > 1:
        raise ValueError(UNAMBIGUOUS)
    candidates = [section for key, section in profiles.items()
                  if key.startswith("Profile") and "Path" in section]
    if defaults:
        candidates = [section for section in candidates if section["Path"] in defaults]
    else:
        candidates = [section for section in candidates if section.get("Default") == "1"]
    if len(candidates) != 1:
        raise ValueError(UNAMBIGUOUS)
    profile = candidates[0]
    path = Path(profile["Path"])
    if profile.get("IsRelative") == "1":
        path = root / path
    if not path.is_absolute() or not path.is_dir():
        raise ValueError("The configured browser profile is unavailable. Open the browser and retry.")
    return {"browser": browser, "name": profile.get("Name", path.name), "path": str(path.resolve())}


@contextmanager
def read_transaction(database, mode):
    with closing(sqlite3.connect(database.as_uri() + "?mode=" + mode, uri=True, timeout=0.1)) as connection:
        connection.execute("PRAGMA temp_store=MEMORY")
        connection.execute("BEGIN")
        yield connection


def youtube_rows(connection, query, *parameters):
    rows = connection.execute(query.format(hosts=", ".join("?" * len(YOUTUBE_HOSTS))),
                              (*YOUTUBE_HOSTS, *parameters)).fetchall()
    if len(rows) > 256:
        raise ValueError("The browser returned too many YouTube cookies.")
    return rows


def read_firefox_cookies(database, mode="ro"):
    with read_transaction(database, mode) as connection:
        # Firefox schema 16 changed expiry from seconds to milliseconds.
        scale = 1000 if connection.execute("PRAGMA user_version").fetchone()[0] >= 16 else 1
        rows = youtube_rows(connection, """
            SELECT name, value, host, path, isSecure, expiry FROM moz_cookies
            WHERE host IN ({hosts}) AND originAttributes = '' AND path = '/' AND (expiry = 0 OR expiry > ?)
            ORDER BY creationTime LIMIT 257
        """, int(time.time() * scale))
    return [{"name": name, "value": value, "domain": domain, "path": path,
             "secure": bool(secure), "expires": expires // scale}
            for name, value, domain, path, secure, expires in rows]


def read_chromium_cookies(database, application, mode="ro"):
    # Chromium stores expiry in microseconds since 1601-01-01.
    epoch = 11644473600
    with read_transaction(database, mode) as connection:
        try:
            version = int(connection.execute("SELECT value FROM meta WHERE key = 'version'").fetchone()[0])
        except (TypeError, ValueError):
            raise ValueError("The browser's cookie database is in an unsupported format.") from None
        rows = youtube_rows(connection, """
            SELECT name, value, encrypted_value, host_key, path, is_secure, expires_utc FROM cookies
            WHERE host_key IN ({hosts}) AND top_frame_site_key = '' AND path = '/'
              AND (expires_utc = 0 OR expires_utc > ?)
            ORDER BY creation_utc LIMIT 257
        """, (int(time.time()) + epoch) * 1_000_000)
    return [{"name": name, "value": decrypt_chromium_value(application, version, domain, value, encrypted),
             "domain": domain, "path": path, "secure": bool(secure),
             "expires": max(expires // 1_000_000 - epoch, 0)}
            for name, value, encrypted, domain, path, secure, expires in rows]


def decrypt_chromium_value(application, version, domain, value, encrypted):
    if not encrypted:
        return value
    prefix, ciphertext = encrypted[:3], encrypted[3:]
    if sys.platform == "win32" and prefix == b"v20":
        raise ValueError(APP_BOUND.format(browser="This browser") + OTHER_BROWSER)
    if prefix not in (b"v10", b"v11"):
        raise ValueError("The browser encrypts cookies in an unsupported format.")
    if sys.platform == "win32":
        plaintext = aes_256_gcm_decrypt(windows_chromium_key(application), ciphertext)
    else:
        plaintext = aes_128_cbc_decrypt(chromium_key(application, prefix), ciphertext)
    # Cookie database version 24 binds each value to its host with a SHA-256 prefix.
    if version >= 24:
        if plaintext[:32] != hashlib.sha256(domain.encode()).digest():
            raise ValueError(UNDECRYPTABLE)
        plaintext = plaintext[32:]
    try:
        return plaintext.decode("ascii")
    except UnicodeDecodeError:
        raise ValueError(UNDECRYPTABLE) from None


@functools.cache
def chromium_key(application, prefix):
    if sys.platform == "darwin":
        # macOS uses only v10, keyed by the keychain's Safe Storage password.
        if prefix != b"v10":
            raise ValueError("The browser encrypts cookies in an unsupported format.")
        return hashlib.pbkdf2_hmac("sha1", safe_storage_password(application), b"saltysalt", 1003, 16)
    # v10 uses Chromium's fixed fallback password; v11 uses the Secret Service "Safe Storage" item.
    password = b"peanuts" if prefix == b"v10" else safe_storage_password(application)
    return hashlib.pbkdf2_hmac("sha1", password, b"saltysalt", 1, 16)


@functools.cache
def windows_chromium_key(user_data):
    """Decrypt the key a Chromium browser saved for this Windows user."""
    key = local_state(user_data).get("os_crypt", {}).get("encrypted_key", "")
    key = base64.b64decode(key)
    if not key.startswith(b"DPAPI"):
        raise ValueError(UNDECRYPTABLE)

    class Blob(ctypes.Structure):
        _fields_ = [("size", ctypes.c_uint32), ("data", ctypes.c_void_p)]

    unprotect = ctypes.WinDLL("crypt32").CryptUnprotectData
    unprotect.argtypes = (ctypes.POINTER(Blob), ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p,
                          ctypes.c_void_p, ctypes.c_uint32, ctypes.POINTER(Blob))
    free = ctypes.WinDLL("kernel32").LocalFree
    free.argtypes, free.restype = (ctypes.c_void_p,), ctypes.c_void_p
    protected = ctypes.create_string_buffer(key[5:], len(key) - 5)
    source, output = Blob(len(protected), ctypes.addressof(protected)), Blob()
    # CRYPTPROTECT_UI_FORBIDDEN: fail instead of showing a prompt.
    if not unprotect(ctypes.byref(source), None, None, None, None, 1, ctypes.byref(output)):
        raise ValueError(UNDECRYPTABLE)
    key = ctypes.string_at(output.data, output.size)
    ctypes.memset(output.data, 0, output.size)
    free(output.data)
    return key


def safe_storage_password(application):
    if sys.platform == "darwin":
        # The app reads the keychain item itself and sends the password on stdin.
        password = sys.stdin.buffer.read(1024)
        if not password:
            raise ValueError(UNDECRYPTABLE)
        return password
    deadline = time.monotonic() + KEYRING_SECONDS
    kde = is_kde()
    secret_service = min(deadline, time.monotonic() + KDE_SECRET_SERVICE_SECONDS) if kde else deadline
    password = key_lookup([SECRET_TOOL, "lookup", "application", application], secret_service)
    if not password and kde:
        password = kwallet_password(application, deadline)
    if not password:
        raise ValueError("Could not read the browser's Safe Storage key from your desktop keyring. "
                         "Unlock the keyring and retry.")
    return password


def key_lookup(command, deadline):
    timeout = deadline - time.monotonic()
    if timeout <= 0:
        return None
    try:
        result = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return result.stdout if result.returncode == 0 else None


def is_kde():
    return "KDE" in os.environ.get("XDG_CURRENT_DESKTOP", "").split(":")


def kwallet_password(application, deadline):
    # On KDE, Chromium keeps the key in KWallet's "<Name> Keys" folder of the
    # network wallet, outside Secret Service. yt-dlp reads it the same way.
    name = application.capitalize()
    password = key_lookup([KWALLET_QUERY, "--read-password", f"{name} Safe Storage",
                           "--folder", f"{name} Keys", network_wallet(deadline)], deadline)
    if not password or password.lower().startswith(b"failed to read"):
        return None
    return password.rstrip(b"\n")


def network_wallet(deadline):
    for daemon in ("kwalletd6", "kwalletd5"):
        wallet = key_lookup([DBUS_SEND, "--session", "--print-reply=literal", f"--dest=org.kde.{daemon}",
                             f"/modules/{daemon}", "org.kde.KWallet.networkWallet"], min(deadline, time.monotonic() + 5))
        if wallet and wallet.strip():
            return wallet.strip().decode()
    return "kdewallet"


@functools.cache
def openssl():
    # The standard library has no AES, so use the system OpenSSL that Python itself links.
    crypto = ctypes.CDLL("libcrypto.so.3")
    crypto.EVP_CIPHER_CTX_new.restype = ctypes.c_void_p
    crypto.EVP_CIPHER_CTX_free.argtypes = (ctypes.c_void_p,)
    crypto.EVP_aes_128_cbc.restype = ctypes.c_void_p
    crypto.EVP_DecryptInit_ex.argtypes = (ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p,
                                          ctypes.c_char_p, ctypes.c_char_p)
    crypto.EVP_CIPHER_CTX_set_padding.argtypes = (ctypes.c_void_p, ctypes.c_int)
    crypto.EVP_DecryptUpdate.argtypes = (ctypes.c_void_p, ctypes.c_char_p, ctypes.POINTER(ctypes.c_int),
                                         ctypes.c_char_p, ctypes.c_int)
    return crypto


def openssl_decrypt(key, ciphertext):
    crypto = openssl()
    context = crypto.EVP_CIPHER_CTX_new()
    if not context:
        raise MemoryError
    output = ctypes.create_string_buffer(len(ciphertext))
    written = ctypes.c_int()
    try:
        decrypted = (crypto.EVP_DecryptInit_ex(context, crypto.EVP_aes_128_cbc(), None, key, b" " * 16) == 1
                     and crypto.EVP_CIPHER_CTX_set_padding(context, 0) == 1
                     and crypto.EVP_DecryptUpdate(context, output, ctypes.byref(written),
                                                  ciphertext, len(ciphertext)) == 1)
    finally:
        crypto.EVP_CIPHER_CTX_free(context)
    return output.raw[:written.value] if decrypted else b""


def common_crypto_decrypt(key, ciphertext):
    # macOS has no system libcrypto for apps; CommonCrypto is part of libSystem.
    crypt = ctypes.CDLL("/usr/lib/libSystem.B.dylib").CCCrypt
    crypt.restype = ctypes.c_int32
    crypt.argtypes = (ctypes.c_uint32, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_char_p, ctypes.c_size_t,
                      ctypes.c_char_p, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_char_p, ctypes.c_size_t,
                      ctypes.POINTER(ctypes.c_size_t))
    output = ctypes.create_string_buffer(len(ciphertext))
    written = ctypes.c_size_t()
    # kCCDecrypt, kCCAlgorithmAES, no padding option: the padding is checked by the caller.
    status = crypt(1, 0, 0, key, len(key), b" " * 16, ciphertext, len(ciphertext),
                   output, len(ciphertext), ctypes.byref(written))
    return output.raw[:written.value] if status == 0 else b""


def aes_128_cbc_decrypt(key, ciphertext):
    if not ciphertext or len(ciphertext) % 16:
        raise ValueError(UNDECRYPTABLE)
    # Chromium uses a fixed IV of 16 spaces and PKCS#7 padding, checked below.
    decrypt = common_crypto_decrypt if sys.platform == "darwin" else openssl_decrypt
    plaintext = decrypt(key, ciphertext)
    padding = plaintext[-1] if plaintext else 0
    if len(plaintext) != len(ciphertext) or not 1 <= padding <= 16 \
            or plaintext[-padding:] != bytes([padding]) * padding:
        raise ValueError(UNDECRYPTABLE)
    return plaintext[:-padding]


def aes_256_gcm_decrypt(key, ciphertext):
    # The standard library has no AES, so use Windows' own. The nonce is 12 bytes and the tag 16.
    if len(key) != 32 or len(ciphertext) < 28:
        raise ValueError(UNDECRYPTABLE)
    nonce, body, tag = ciphertext[:12], ciphertext[12:-16], ciphertext[-16:]

    class CipherMode(ctypes.Structure):  # BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO
        _fields_ = [("size", ctypes.c_uint32), ("version", ctypes.c_uint32),
                    ("nonce", ctypes.c_char_p), ("nonce_size", ctypes.c_uint32),
                    ("header", ctypes.c_char_p), ("header_size", ctypes.c_uint32),
                    ("tag", ctypes.c_char_p), ("tag_size", ctypes.c_uint32),
                    ("mac", ctypes.c_char_p), ("mac_size", ctypes.c_uint32),
                    ("header_total", ctypes.c_uint32), ("body_total", ctypes.c_uint64),
                    ("flags", ctypes.c_uint32)]

    crypto = ctypes.WinDLL("bcrypt")
    crypto.BCryptGenerateSymmetricKey.argtypes = (
        ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p), ctypes.c_void_p, ctypes.c_uint32,
        ctypes.c_char_p, ctypes.c_uint32, ctypes.c_uint32)
    crypto.BCryptDecrypt.argtypes = (
        ctypes.c_void_p, ctypes.c_char_p, ctypes.c_uint32, ctypes.POINTER(CipherMode), ctypes.c_void_p,
        ctypes.c_uint32, ctypes.c_char_p, ctypes.c_uint32, ctypes.POINTER(ctypes.c_uint32), ctypes.c_uint32)
    crypto.BCryptDestroyKey.argtypes = (ctypes.c_void_p,)
    handle, written = ctypes.c_void_p(), ctypes.c_uint32()
    # BCRYPT_AES_GCM_ALG_HANDLE
    if crypto.BCryptGenerateSymmetricKey(0x1E1, ctypes.byref(handle), None, 0, key, len(key), 0) != 0:
        raise ValueError(UNDECRYPTABLE)
    mode = CipherMode(size=ctypes.sizeof(CipherMode), version=1, nonce=nonce, nonce_size=12, tag=tag, tag_size=16)
    output = ctypes.create_string_buffer(len(body) + 1)
    try:
        status = crypto.BCryptDecrypt(handle, body, len(body), ctypes.byref(mode), None, 0,
                                      output, len(body), ctypes.byref(written), 0)
    finally:
        crypto.BCryptDestroyKey(handle)
    if status != 0:
        raise ValueError(UNDECRYPTABLE)
    return output.raw[:written.value]


def open_shared(path):
    if sys.platform != "win32":
        return path.open("rb")
    # Python's own open would stop the browser from deleting or replacing the file meanwhile.
    import msvcrt
    create = ctypes.WinDLL("kernel32", use_last_error=True).CreateFileW
    create.restype = ctypes.c_void_p
    create.argtypes = (ctypes.c_wchar_p, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_void_p,
                       ctypes.c_uint32, ctypes.c_uint32, ctypes.c_void_p)
    # GENERIC_READ, all sharing, OPEN_EXISTING.
    handle = create(str(path), 0x80000000, 7, None, 3, 0, None)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    return os.fdopen(msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY), "rb")


def snapshot_database(database, destination):
    paths = [Path(str(database) + suffix) for suffix in ("", "-wal", "-journal")]
    limit = 64 * 1024 * 1024

    def metadata():
        result = []
        for path in paths:
            try:
                stat = path.stat()
                result.append((stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns))
            except FileNotFoundError:
                result.append(None)
        return result

    def read_family(state):
        remaining = limit
        files = []
        for path, info in zip(paths, state):
            if info is None:
                files.append(None)
                continue
            with open_shared(path) as source:
                content = source.read(remaining + 1)
            remaining -= len(content)
            if remaining < 0:
                raise ValueError("The browser cookie database is too large to read safely.")
            files.append(content)
        return files

    # Zen holds an exclusive SQLite lock. Check the whole DB/WAL/journal family
    # twice before recovering a private copy; a DB-only copy can miss a new login.
    for _ in range(3):
        before = metadata()
        try:
            first = read_family(before)
            middle = metadata()
            second = read_family(middle)
        except FileNotFoundError:
            continue
        if before == middle == metadata() and first == second and first[0] is not None:
            for path, content in zip(paths, first):
                if content is not None:
                    with os.fdopen(os.open(destination / path.name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as output:
                        output.write(content)
            return destination / database.name
        time.sleep(0.05)
    raise ValueError("The browser session changed while reading it. Finish signing in and retry.")


def youtube_cookies(browser, profile, snapshot):
    profile = Path(profile)
    if browser in FIREFOX:
        database, read = profile / "cookies.sqlite", read_firefox_cookies
    elif browser in CHROMIUM:
        # Chromium 96 moved the database into Network/; some builds still use the profile root.
        database = profile / "Network/Cookies"
        if not database.exists():
            database = profile / "Cookies"
        # The key is in the desktop keyring under an application name, or on Windows in the user data directory.
        application = profile.parent if sys.platform == "win32" else CHROMIUM[browser][2]
        read = functools.partial(read_chromium_cookies, application=application)
    else:
        raise ValueError("Unknown browser.")
    if sys.platform == "win32":
        try:
            open_shared(database).close()
        except PermissionError as error:
            if error.winerror != 32:  # ERROR_SHARING_VIOLATION
                raise
            raise ValueError(IN_USE.format(browser=browser)) from None
    try:
        return read(database)
    except sqlite3.OperationalError as error:
        # Apple's Python 3.9, which macOS source builds use, has no SQLite error codes.
        code = getattr(error, "sqlite_errorcode", None)
        busy = code & 0xff in (sqlite3.SQLITE_BUSY, sqlite3.SQLITE_LOCKED) if code is not None \
            else "locked" in str(error)
        if not busy:
            raise
    # SQLite rebuilds the WAL index and recovers a hot journal on this copy only.
    return read(snapshot_database(database, Path(snapshot)), mode="rw")


def data_home(home: Path) -> Path:
    data = Path(os.environ.get("XDG_DATA_HOME", ""))
    return data if data.is_absolute() else home / ".local/share"


def config_home(home):
    # The XDG spec says to ignore empty or relative values.
    config = Path(os.environ.get("XDG_CONFIG_HOME", ""))
    return config if config.is_absolute() else home / ".config"


def main():
    try:
        mode, *arguments = sys.argv[1:]
        if mode == "windows-browser" and sys.platform == "win32":
            result = windows_browser(*arguments)
        elif mode == "profile":
            home = Path.home()
            desktop, *installed = arguments
            result = browser_profile(desktop, installed, home, config_home(home))
        elif mode == "open" and sys.platform == "linux":
            home = Path.home()
            result = open_linux_browser(*arguments, home, config_home(home))
        elif mode == "cookies":
            # exec resets Linux's dumpable flag, so set it before reading cookies here.
            if sys.platform == "linux" and ctypes.CDLL(None).prctl(4, 0, 0, 0, 0) != 0:  # PR_SET_DUMPABLE
                raise ValueError("Could not disable browser reader crash dumps.")
            # Keep cookies in memory out of Windows error reports: WER_FAULT_REPORTING_FLAG_NOHEAP.
            if sys.platform == "win32" and ctypes.WinDLL("kernel32").WerSetFlags(1) < 0:
                raise ValueError("Could not disable browser reader crash dumps.")
            result = youtube_cookies(*arguments)
        else:
            raise ValueError("Unknown browser connection operation.")
        print(json.dumps(result))
    except (OSError, sqlite3.Error, configparser.Error, json.JSONDecodeError, subprocess.SubprocessError,
            AttributeError, TypeError):
        sys.exit("Could not read the browser session. Use a normal browser window, finish signing in, and retry.")
    except ValueError as error:
        sys.exit(str(error))


if __name__ == "__main__":
    main()
