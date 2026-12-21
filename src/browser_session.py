"""Read the explicitly confirmed browser profile's YouTube session only."""

from __future__ import annotations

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
    "Chromium": (("chromium.desktop", "chromium-browser.desktop"), "chromium", "chromium"),
    "Google Chrome": (("google-chrome.desktop",), "google-chrome", "chrome"),
    "Brave": (("brave-browser.desktop",), "BraveSoftware/Brave-Browser", "brave"),
    # Helium and Ardia keep Chromium's unbranded Safe Storage item.
    "Ardia": (("ardia.desktop",), "ardia", "chromium"),
    "Helium": (("helium.desktop", "net.imput.helium.desktop"), "net.imput.helium", "chromium"),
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
    else "Unlock your desktop keyring and retry.")
UNSUPPORTED = ("Your default browser is not supported for sign-in. Close this dialog to keep listening, "
               "or change your default browser before trying again.\n\n"
               "Supported browsers: Zen, Firefox, Chromium, Google Chrome, Brave, Helium and Ardia.")
FIREFOX_APP = "org.mozilla.firefox"
NATIVE_FIREFOX = (
    "/usr/bin/firefox",
    "/usr/lib/firefox/firefox",
    "/usr/lib64/firefox/firefox",
    "/opt/firefox/firefox",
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


def default_profile(desktop, home, config):
    if sys.platform == "darwin":
        return macos_profile(desktop, home / "Library/Application Support")
    if desktop == "app.zen_browser.zen.desktop":
        # Flatpak's --persist=.zen maps the profile root into the app's data directory.
        return firefox_profile("Zen", (home / ".var/app/app.zen_browser.zen/.zen",))
    if (
        desktop in ("zen.desktop", "zen-browser.desktop")
        or is_generated_aur_zen_launcher(desktop, home)
    ):
        return firefox_profile("Zen", (config / "zen", home / ".zen"))
    for browser, (desktops, directory, _) in CHROMIUM.items():
        if desktop in desktops:
            root = config / directory
            if browser == "Ardia":
                root = ardia_root(home, root)
            return chromium_profile(browser, root)
    raise ValueError(UNSUPPORTED)


def ardia_root(home: Path, earlier: Path) -> Path:
    if os.environ.get("ARDIA_DATA_DIR"):
        raise ValueError("Ardia sign-in cannot use a custom data directory.")
    # Match ardia-launch: upgrades keep the earlier profile only for a regular Local State file.
    state = earlier / "Local State"
    if state.is_file() and not state.is_symlink():
        return earlier
    return data_home(home) / "ardia-gpui/Chromium"


def open_linux_firefox(desktop: str, uri: str, home: Path, config: Path) -> dict:
    """Validate the default profile, then open the URI with the resolved Firefox entry."""
    if desktop not in ("firefox.desktop", f"{FIREFOX_APP}.desktop"):
        raise ValueError(UNSUPPORTED_FIREFOX)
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
            "Firefox sign-in requires the system Python GObject bindings (PyGObject) and GIO."
        ) from error

    try:
        app = desktop_info.new(desktop)
    except TypeError:
        # PyGObject can raise instead of returning None for a missing entry.
        app = None
    if app is None or app.get_is_hidden():
        raise ValueError("The default Firefox launcher is missing or hidden. Set it again and retry.")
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

    # Keep the browser's output out of the account helper's JSON response.
    context = Gio.AppLaunchContext()
    flags = GLib.SpawnFlags.STDOUT_TO_DEV_NULL | GLib.SpawnFlags.STDERR_TO_DEV_NULL
    try:
        launched = app.launch_uris_as_manager([uri], context, flags, None, None, None, None)
    except GLib.Error as error:
        raise ValueError(f"Could not open Firefox: {error.message}") from error
    if not launched:
        raise ValueError("Could not open Firefox.")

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
        for executable in ("firefox", *NATIVE_FIREFOX, FIREFOX_TARBALL_LINK):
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
    launcher = data_home(home) / "applications" / desktop
    if not launcher.is_file():
        return False
    entry = configparser.ConfigParser(interpolation=None, delimiters=("=",), default_section=None)
    entry.optionxform = str
    try:
        entry.read(launcher, encoding="utf-8")
    except (configparser.Error, UnicodeError):
        return False
    if entry.get("Desktop Entry", "Type", fallback=None) != "Application":
        return False
    command = entry.get("Desktop Entry", "Exec", fallback=None)
    return command in ("/opt/zen-browser-bin/zen-bin %u", "/usr/lib/zen-browser/zen %u")


def macos_profile(bundle, support):
    # Safari keeps its cookies where only apps with Full Disk Access can read them.
    if bundle not in MACOS:
        raise ValueError(UNSUPPORTED)
    browser, directory = MACOS[bundle]
    if browser in ("Zen", "Firefox"):
        return firefox_profile(browser, (support / directory,))
    return chromium_profile(browser, support / directory)


def chromium_profile(browser, root):
    try:
        state = json.loads((root / "Local State").read_text(encoding="utf-8"))
    except FileNotFoundError:
        raise ValueError("Could not identify one browser profile directory. Open your browser once, then retry.") from None
    profiles = state.get("profile", {})
    # Links from other apps open in the profile that was used last.
    directory = profiles.get("last_used") or "Default"
    if not isinstance(directory, str) or directory in (".", "..") or "/" in directory:
        raise ValueError(UNAMBIGUOUS)
    path = root / directory
    if not path.is_dir():
        raise ValueError("The configured browser profile is unavailable. Open the browser and retry.")
    name = profiles.get("info_cache", {}).get(directory, {}).get("name") or directory
    return {"browser": browser, "name": str(name), "path": str(path.resolve())}


def firefox_profile(browser, roots):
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
    if prefix not in (b"v10", b"v11"):
        raise ValueError("The browser encrypts cookies in an unsupported format.")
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
            with path.open("rb") as source:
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
    if browser in ("Zen", "Firefox"):
        database, read = profile / "cookies.sqlite", read_firefox_cookies
    elif browser in CHROMIUM:
        # Chromium 96 moved the database into Network/; some builds still use the profile root.
        database = profile / "Network/Cookies"
        if not database.exists():
            database = profile / "Cookies"
        read = functools.partial(read_chromium_cookies, application=CHROMIUM[browser][2])
    else:
        raise ValueError("Unknown browser.")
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
        if mode == "profile":
            home = Path.home()
            result = default_profile(*arguments, home, config_home(home))
        elif mode == "open-firefox" and sys.platform == "linux":
            home = Path.home()
            result = open_linux_firefox(*arguments, home, config_home(home))
        elif mode == "cookies":
            # exec resets Linux's dumpable flag, so set it before reading cookies here.
            if sys.platform == "linux" and ctypes.CDLL(None).prctl(4, 0, 0, 0, 0) != 0:  # PR_SET_DUMPABLE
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
