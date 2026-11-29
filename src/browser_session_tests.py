from contextlib import closing
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
import unittest.mock
from pathlib import Path
from types import SimpleNamespace

helper = {"__name__": "browser_session"}
exec(compile(sys.stdin.read(), "browser_session.py", "exec"), helper)


class LinuxFirefoxTests(unittest.TestCase):
    desktop = "org.mozilla.firefox.desktop"
    uri = "https://example.invalid/sign-in"
    native_exec = "firefox %u"
    flatpak_exec = (
        "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=firefox "
        "--file-forwarding org.mozilla.firefox @@u %u @@"
    )
    permissions = (
        "[Context]\npersistent=.mozilla;\nfilesystems=xdg-download;xdg-config/gtk-3.0:ro;\n"
        "[Environment]\nDICPATH=/usr/share/hunspell\n"
    )

    def setUp(self):
        self.home = Path(self.enter_fixture(tempfile.TemporaryDirectory())).resolve()
        self.native = self.executable("usr/bin/firefox")
        self.tarball = self.executable("opt/firefox/firefox")
        self.tarball_link = self.home / "usr/local/bin/firefox"
        self.tarball_link.parent.mkdir(parents=True)
        self.tarball_link.symlink_to(self.tarball)
        self.enter_fixture(
            unittest.mock.patch.dict(
                helper, {
                    "NATIVE_FIREFOX": tuple(
                        str(self.home / path.lstrip("/")) for path in helper["NATIVE_FIREFOX"]
                    ),
                    "FIREFOX_TARBALL_LINK": str(
                        self.home / helper["FIREFOX_TARBALL_LINK"].lstrip("/")
                    ),
                }
            )
        )
        self.enter_fixture(
            unittest.mock.patch.dict(
                os.environ, {"HOME": str(self.home), "PATH": str(self.native.parent)}, clear=True
            )
        )
        self.config = self.home / ".config"
        self.native_legacy = self.home / ".mozilla/firefox"
        self.native_xdg = self.config / "mozilla/firefox"
        app_home = self.home / ".var/app/org.mozilla.firefox"
        self.flatpak_legacy = app_home / ".mozilla/firefox"
        self.flatpak_xdg = app_home / "config/mozilla/firefox"
        self.resolve = unittest.mock.Mock()
        self.context = unittest.mock.Mock()
        gi = SimpleNamespace(require_version=unittest.mock.Mock())
        gio = SimpleNamespace(
            DesktopAppInfo=SimpleNamespace(new=self.resolve),
            AppLaunchContext=lambda: self.context,
        )
        glib = SimpleNamespace(
            SpawnFlags=SimpleNamespace(STDOUT_TO_DEV_NULL=1, STDERR_TO_DEV_NULL=2),
            Error=type("GioError", (Exception,), {"message": "synthetic failure"}),
            UserDirectory=SimpleNamespace(DIRECTORY_DOWNLOAD=1),
            get_user_special_dir=unittest.mock.Mock(return_value=str(self.home / "Downloads")),
        )
        self.glib = glib
        self.enter_fixture(
            unittest.mock.patch.dict(
                sys.modules, {"gi": gi, "gi.repository": SimpleNamespace(Gio=gio, GLib=glib)}
            )
        )
        self.flatpak_info = self.enter_fixture(
            unittest.mock.patch("subprocess.run", return_value=SimpleNamespace(stdout=self.permissions))
        )

    def enter_fixture(self, fixture):
        # unittest.TestCase.enterContext is only available from Python 3.11.
        value = fixture.__enter__()
        self.addCleanup(fixture.__exit__, None, None, None)
        return value

    def launcher(self, command, marker=None, *, hidden=False, dbus=False):
        app = unittest.mock.Mock()
        app.get_is_hidden.return_value = hidden
        app.get_string.side_effect = {"Exec": command, "X-Flatpak": marker}.get
        app.has_key.side_effect = lambda key: key == "X-Flatpak" and marker is not None
        app.get_boolean.side_effect = {"DBusActivatable": dbus}.get
        app.launch_uris_as_manager.return_value = True
        self.resolve.return_value = app
        return app

    def executable(self, name):
        path = self.home / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("#!/bin/false\n")
        path.chmod(0o700)
        return path

    def profile(self, root, name):
        (root / "release").mkdir(parents=True)
        (root / "profiles.ini").write_text(
            f"[Profile0]\nName={name}\nPath=release\nIsRelative=1\n"
            "[InstallA]\nDefault=release\n"
        )
        return {"browser": "Firefox", "name": name, "path": str(root / "release")}

    def open(self, desktop=None):
        return helper["open_linux_firefox"](
            desktop or self.desktop, self.uri, self.home, helper["config_home"](self.home)
        )

    def test_selected_package_owns_the_profile_with_both_installed(self):
        native = self.profile(self.native_xdg, "Native")
        flatpak = self.profile(self.flatpak_xdg, "Flatpak")
        for command, marker, expected in (
            (self.native_exec, None, native),
            (self.flatpak_exec, "org.mozilla.firefox", flatpak),
        ):
            with self.subTest(package=expected["name"]):
                app = self.launcher(command, marker)
                self.resolve.reset_mock()
                self.assertEqual(self.open(), expected)
                self.resolve.assert_called_once_with(self.desktop)
                app.launch_uris_as_manager.assert_called_once_with(
                    [self.uri], self.context, 3, None, None, None, None
                )

    def test_native_legacy_markers_and_xdg_paths(self):
        native = self.profile(self.native_xdg, "Native XDG")
        custom_config = self.home / "custom-config"
        custom = self.profile(custom_config / "mozilla/firefox", "Custom XDG")
        self.launcher(self.native_exec)
        for xdg in ("", "relative-config"):
            with unittest.mock.patch.dict(os.environ, {"XDG_CONFIG_HOME": xdg}):
                self.assertEqual(self.open("firefox.desktop"), native)
        with unittest.mock.patch.dict(os.environ, {"XDG_CONFIG_HOME": str(custom_config)}):
            self.assertEqual(self.open(), custom)

            # The fallback marker or a leading 1 forces legacy even before profiles.ini exists.
            for environment, marker in (({}, True), ({"MOZ_LEGACY_HOME": "10"}, False)):
                with self.subTest(environment=environment, marker=marker):
                    fallback = self.home / "mozilla"
                    if marker:
                        fallback.touch()
                    with unittest.mock.patch.dict(os.environ, environment):
                        with self.assertRaisesRegex(ValueError, "Open your browser once"):
                            self.open()
                    if marker:
                        fallback.unlink()
            self.native_legacy.mkdir(parents=True)
            with self.assertRaisesRegex(ValueError, "Open your browser once"):
                self.open()
            legacy = self.profile(self.native_legacy, "Native legacy")
            self.assertEqual(self.open(), legacy)

    def test_mozilla_tarball_launcher_resolves_to_the_trusted_executable(self):
        profile = self.profile(self.native_xdg, "Mozilla tarball")
        with unittest.mock.patch.dict(os.environ, {"PATH": str(self.tarball_link.parent)}):
            for executable in ("firefox", self.tarball_link, self.tarball):
                with self.subTest(executable=executable):
                    app = self.launcher(f"{executable} %u")
                    self.assertEqual(self.open("firefox.desktop"), profile)
                    app.launch_uris_as_manager.assert_called_once()

        # A lookalike on PATH still fails, even if its name is firefox.
        self.tarball_link.unlink()
        self.tarball_link.symlink_to(self.executable("untrusted/firefox"))
        app = self.launcher(f"{self.tarball_link} %u")
        with self.assertRaisesRegex(ValueError, "stock native or Mozilla Flatpak launcher"):
            self.open("firefox.desktop")
        app.launch_uris_as_manager.assert_not_called()

    def test_flatpak_uses_its_own_mounts_and_inherits_the_legacy_flag(self):
        self.profile(self.native_legacy, "Native legacy")
        (self.home / "mozilla").mkdir()
        flatpak = self.profile(self.flatpak_xdg, "Flatpak XDG")
        app = self.launcher(self.flatpak_exec, "org.mozilla.firefox")
        with unittest.mock.patch.dict(
            os.environ, {"MOZ_LEGACY_HOME": "01", "XDG_CONFIG_HOME": str(self.home / "custom")}
        ):
            self.assertEqual(self.open(), flatpak)
            self.flatpak_info.assert_called_once_with(
                ["/usr/bin/flatpak", "info", "--show-permissions", "app/org.mozilla.firefox/x86_64/stable"],
                check=True,
                capture_output=True,
                text=True,
                timeout=5,
            )
            app.launch_uris_as_manager.reset_mock()
            with unittest.mock.patch.dict(os.environ, {"MOZ_LEGACY_HOME": "10"}):
                with self.assertRaisesRegex(ValueError, "Open your browser once"):
                    self.open()
                app.launch_uris_as_manager.assert_not_called()
                legacy = self.profile(self.flatpak_legacy, "Flatpak legacy")
                self.assertEqual(self.open(), legacy)
            self.assertEqual(self.open(), legacy)
        self.assertEqual(self.context.mock_calls, [])

    def test_flatpak_existing_empty_legacy_directory_takes_precedence(self):
        self.profile(self.flatpak_xdg, "Flatpak XDG")
        app = self.launcher(self.flatpak_exec, "org.mozilla.firefox")
        self.flatpak_legacy.mkdir(parents=True)
        with self.assertRaisesRegex(ValueError, "Open your browser once"):
            self.open()
        app.launch_uris_as_manager.assert_not_called()

    def test_failed_launcher_resolution_never_reads_profile_or_launches(self):
        with unittest.mock.patch.dict(helper, {"firefox_profile": unittest.mock.Mock()}):
            self.resolve.return_value = None
            with self.assertRaisesRegex(ValueError, "missing or hidden"):
                self.open()
            app = self.launcher(self.native_exec, hidden=True)
            with self.assertRaisesRegex(ValueError, "missing or hidden"):
                self.open()
            app.launch_uris_as_manager.assert_not_called()
            for command, marker, dbus in (
                ("env MOZ_LEGACY_HOME=1 firefox %u", None, False),
                ("firefox -P Work %u", None, False),
                ("firefox --profile /elsewhere %u", None, False),
                ("/usr/bin/unknown-firefox %u", None, False),
                (self.native_exec, "org.mozilla.firefox", False),
                (self.flatpak_exec, None, False),
                (self.flatpak_exec, "org.mozilla.Other", False),
                (self.native_exec, None, True),
            ):
                with self.subTest(command=command, marker=marker, dbus=dbus):
                    app = self.launcher(command, marker, dbus=dbus)
                    with self.assertRaisesRegex(ValueError, "stock native or Mozilla Flatpak launcher"):
                        self.open()
                    app.launch_uris_as_manager.assert_not_called()
            app = self.launcher(self.native_exec)
            with unittest.mock.patch.dict(os.environ, {"XRE_PROFILE_PATH": str(self.home)}):
                with self.assertRaisesRegex(ValueError, "custom profile environment"):
                    self.open()
            app.launch_uris_as_manager.assert_not_called()
            helper["firefox_profile"].assert_not_called()

    def test_native_rejects_nonempty_moz_app_data_before_launch(self):
        profile = self.profile(self.native_xdg, "Native")
        app = self.launcher(self.native_exec)
        for value in ("/other/location", " "):
            with self.subTest(value=value), unittest.mock.patch.dict(os.environ, {"MOZ_APP_DATA": value}):
                with self.assertRaisesRegex(ValueError, "custom profile environment"):
                    self.open()
        app.launch_uris_as_manager.assert_not_called()
        with unittest.mock.patch.dict(os.environ, {"MOZ_APP_DATA": ""}):
            self.assertEqual(self.open(), profile)

    def test_flatpak_rejects_nonempty_effective_moz_app_data_before_launch(self):
        profile = self.profile(self.flatpak_xdg, "Flatpak")
        app = self.launcher(self.flatpak_exec, "org.mozilla.firefox")
        for inherited, packaged in (
            ("/other/location", ""),
            ("", "MOZ_APP_DATA=/sandbox/location\n"),
        ):
            with self.subTest(inherited=inherited, packaged=packaged):
                self.flatpak_info.return_value.stdout = self.permissions + packaged
                with unittest.mock.patch.dict(os.environ, {"MOZ_APP_DATA": inherited}):
                    with self.assertRaisesRegex(ValueError, "custom profile environment"):
                        self.open()
        app.launch_uris_as_manager.assert_not_called()

        for permissions in (
            self.permissions + "MOZ_APP_DATA=\n",
            self.permissions.replace(
                "[Environment]", "unset-environment=MOZ_APP_DATA;\n[Environment]"
            ),
        ):
            with self.subTest(permissions=permissions):
                self.flatpak_info.return_value.stdout = permissions
                with unittest.mock.patch.dict(os.environ, {"MOZ_APP_DATA": "/other/location"}):
                    self.assertEqual(self.open(), profile)
        self.assertEqual(self.context.mock_calls, [])

    def test_flatpak_profile_overrides_fail_before_open(self):
        app = self.launcher(self.flatpak_exec, "org.mozilla.firefox")
        for output in (
            self.permissions.replace("xdg-download;", "home;"),
            self.permissions.replace("persistent=.mozilla;", "persistent=mozilla;"),
            self.permissions.replace("[Environment]", "unset-environment=HOME;\n[Environment]"),
            self.permissions + "XDG_CONFIG_HOME=/other/location\n",
            self.permissions + "MOZ_LEGACY_HOME=1\n",
            self.permissions.replace(
                "[Environment]", "unset-environment=MOZ_LEGACY_HOME;\n[Environment]"
            ),
        ):
            with self.subTest(output=output):
                self.flatpak_info.return_value.stdout = output
                with self.assertRaisesRegex(ValueError, "verify the Mozilla Firefox Flatpak profile location"):
                    self.open()
        self.flatpak_info.side_effect = OSError("not installed")
        with self.assertRaisesRegex(ValueError, "verify the Mozilla Firefox Flatpak profile location"):
            self.open()
        app.launch_uris_as_manager.assert_not_called()

    def test_missing_ambiguous_or_unavailable_profile_never_launches(self):
        for command, marker, root in (
            (self.native_exec, None, self.native_xdg),
            (self.flatpak_exec, "org.mozilla.firefox", self.flatpak_xdg),
        ):
            with self.subTest(marker=marker):
                app = self.launcher(command, marker)
                with self.assertRaisesRegex(ValueError, "Open your browser once"):
                    self.open()
                root.mkdir(parents=True)
                (root / "profiles.ini").write_text("[Profile0]\nPath=missing\nIsRelative=1\nDefault=1\n")
                with self.assertRaisesRegex(ValueError, "profile is unavailable"):
                    self.open()
                (root / "installs.ini").write_text("[A]\nDefault=first\n[B]\nDefault=second\n")
                with self.assertRaisesRegex(ValueError, "no unambiguous default profile"):
                    self.open()
                app.launch_uris_as_manager.assert_not_called()

    def test_flatpak_profile_and_metadata_cannot_escape_the_mount(self):
        app = self.launcher(self.flatpak_exec, "org.mozilla.firefox")
        native = self.profile(self.native_xdg, "Native")
        self.flatpak_xdg.mkdir(parents=True)
        metadata = self.flatpak_xdg / "profiles.ini"
        metadata.symlink_to(self.native_xdg / "profiles.ini")
        with self.assertRaisesRegex(ValueError, "verify the Mozilla Firefox Flatpak profile location"):
            self.open()
        metadata.unlink()
        metadata.write_text("[Profile0]\nPath=release\nIsRelative=1\nDefault=1\n")
        (self.flatpak_xdg / "release").symlink_to(native["path"], target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "verify the Mozilla Firefox Flatpak profile location"):
            self.open()
        app.launch_uris_as_manager.assert_not_called()

    def test_validated_profile_is_returned_only_after_launch_succeeds(self):
        profile = self.profile(self.native_xdg, "Native")
        app = self.launcher(self.native_exec)
        app.launch_uris_as_manager.return_value = False
        with self.assertRaisesRegex(ValueError, "Could not open Firefox"):
            self.open()
        app.launch_uris_as_manager.assert_called_once()
        app.launch_uris_as_manager.side_effect = self.glib.Error()
        with self.assertRaisesRegex(ValueError, "synthetic failure"):
            self.open()
        app.launch_uris_as_manager.side_effect = None
        app.launch_uris_as_manager.return_value = True
        self.assertEqual(self.open(), profile)

    def test_gio_is_required_only_for_firefox_handoff(self):
        with unittest.mock.patch.dict(sys.modules, {"gi": None}):
            with self.assertRaisesRegex(ValueError, "Python GObject bindings"):
                self.open()
            self.resolve.assert_not_called()

            root = self.config / "chromium"
            (root / "Default").mkdir(parents=True)
            (root / "Local State").write_text("{}")
            with unittest.mock.patch.object(sys, "platform", "linux"):
                self.assertEqual(
                    helper["default_profile"]("chromium.desktop", self.home, self.config)["path"],
                    str(root / "Default"),
                )


class BrowserSessionTests(unittest.TestCase):
    def test_flatpak_zen_resolves_only_its_own_profile_root(self) -> None:
        desktop = "app.zen_browser.zen.desktop"
        for has_flatpak, has_native in ((True, False), (True, True), (False, True)):
            with (
                self.subTest(flatpak=has_flatpak, native=has_native),
                tempfile.TemporaryDirectory() as temporary,
                unittest.mock.patch.object(sys, "platform", "linux"),
            ):
                home = Path(temporary).resolve()
                config = home / ".config"
                flatpak = home / ".var/app/app.zen_browser.zen/.zen"
                native = config / "zen"
                for root, name, exists in (
                    (flatpak, "Flatpak", has_flatpak),
                    (native, "Native", has_native),
                ):
                    if exists:
                        (root / "release").mkdir(parents=True)
                        (root / "profiles.ini").write_text(
                            f"[Profile0]\nName={name}\nPath=release\nIsRelative=1\nDefault=1\n"
                        )

                if has_native:
                    for launcher in ("zen.desktop", "zen-browser.desktop"):
                        self.assertEqual(
                            helper["default_profile"](launcher, home, config),
                            {"browser": "Zen", "name": "Native", "path": str(native / "release")},
                        )
                if has_flatpak:
                    self.assertEqual(
                        helper["default_profile"](desktop, home, config),
                        {"browser": "Zen", "name": "Flatpak", "path": str(flatpak / "release")},
                    )
                else:
                    with self.assertRaisesRegex(ValueError, "Open your browser once"):
                        helper["default_profile"](desktop, home, config)

    def test_generated_default_launcher_resolves_aur_zen(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary).resolve()
            config = home / ".config"
            root = config / "zen"
            profile = root / "fixture.Default (release)"
            profile.mkdir(parents=True)
            (root / "profiles.ini").write_text(
                "[Profile0]\nName=Default (release)\nIsRelative=1\nPath=fixture.Default (release)\n"
                "[Install0123456789ABCDEF]\nDefault=fixture.Default (release)\nLocked=1\n"
            )
            launchers = home / "data/applications"
            launchers.mkdir(parents=True)
            expected = {"browser": "Zen", "name": "Default (release)", "path": str(profile)}
            with unittest.mock.patch.object(sys, "platform", "linux"), unittest.mock.patch.dict(
                "os.environ", {"XDG_DATA_HOME": str(launchers.parent)}
            ):
                for name, command in (
                    ("Zen", "/opt/zen-browser-bin/zen-bin"),
                    ("Firefox", "/usr/lib/zen-browser/zen"),
                ):
                    desktop = f"userapp-{name}-TEST01.desktop"
                    with self.subTest(desktop=desktop):
                        (launchers / desktop).write_text(
                            f"[Desktop Entry]\nType=Application\nName={name}\nNoDisplay=true\nExec={command} %u\n"
                        )
                        self.assertEqual(helper["default_profile"](desktop, home, config), expected)

                desktop = "userapp-Zen-TEST01.desktop"
                for command in ("/usr/bin/firefox %u", "/opt/zen-browser-bin/zen-bin -P other %u"):
                    with self.subTest(command=command):
                        (launchers / desktop).write_text(
                            f"[Desktop Entry]\nType=Application\nName=Zen\nExec={command}\n"
                        )
                        with self.assertRaisesRegex(ValueError, "Your default browser is not supported"):
                            helper["default_profile"](desktop, home, config)

    @unittest.skipIf(sys.platform == "darwin", "Linux browser layout and keyring")
    def test_install_default_wins_over_legacy_profile_default(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            root = home / ".config/zen"
            (root / "legacy").mkdir(parents=True)
            (root / "release").mkdir()
            (root / "profiles.ini").write_text("""
[Profile0]
Name=Legacy
Path=legacy
IsRelative=1
Default=1
[Profile1]
Name=Release profile
Path=release
IsRelative=1
[Install123]
Default=release
""")
            (root / "installs.ini").write_text("[123]\nDefault=release\n")
            profile = helper["default_profile"]("zen.desktop", home, home / ".config")
            self.assertEqual(profile, {"browser": "Zen", "name": "Release profile", "path": str(root / "release")})
            (root / "installs.ini").write_text("[123]\nDefault=release\n[456]\nDefault=legacy\n")
            with self.assertRaisesRegex(ValueError, "unambiguous"):
                helper["default_profile"]("zen.desktop", home, home / ".config")

    def test_empty_or_relative_config_home_falls_back_to_home(self):
        home = Path("/home/listener")
        for value in ("", "relative"):
            with unittest.mock.patch.dict("os.environ", {"XDG_CONFIG_HOME": value}):
                self.assertEqual(helper["config_home"](home), home / ".config")
        with unittest.mock.patch.dict("os.environ", {"XDG_CONFIG_HOME": "/custom"}):
            self.assertEqual(helper["config_home"](home), Path("/custom"))

    def test_live_wal_read_is_limited_to_normal_youtube_store(self):
        with tempfile.TemporaryDirectory() as temporary:
            database = Path(temporary) / "cookies.sqlite"
            with closing(sqlite3.connect(database)) as writer:
                writer.execute("PRAGMA journal_mode=WAL")
                writer.execute("PRAGMA wal_autocheckpoint=0")
                writer.execute("""CREATE TABLE moz_cookies (
                    name TEXT, value TEXT, host TEXT, path TEXT, isSecure INTEGER,
                    expiry INTEGER, originAttributes TEXT, creationTime INTEGER)""")
                writer.commit()
                rows = [
                    ("SAPISID", "synthetic", ".youtube.com", "/", 1, 4102444800, "", 1),
                    ("MUSIC", "synthetic", "music.youtube.com", "/", 1, 4102444800, "", 2),
                    ("WWW", "synthetic", "www.youtube.com", "/", 1, 4102444800, "", 3),
                    ("GOOGLE", "unrelated", ".google.com", "/", 1, 4102444800, "", 4),
                    ("LOOKALIKE", "unrelated", ".youtube.com.example", "/", 1, 4102444800, "", 5),
                    ("CONTAINER", "unrelated", ".youtube.com", "/", 1, 4102444800, "^userContextId=1", 6),
                    ("PARTITIONED", "unrelated", ".youtube.com", "/", 1, 4102444800, "^partitionKey=(https,other.example)", 7),
                    ("EXPIRED", "old", ".youtube.com", "/", 1, 1, "", 8),
                    ("OTHER_PATH", "unrelated", ".youtube.com", "/other", 1, 4102444800, "", 9),
                ]
                writer.executemany("INSERT INTO moz_cookies VALUES (?, ?, ?, ?, ?, ?, ?, ?)", rows)
                writer.commit()
                before = database.read_bytes()
                cookies = helper["youtube_cookies"]("Firefox", temporary, Path(temporary) / "snapshot")
                self.assertEqual([cookie["name"] for cookie in cookies], ["SAPISID", "MUSIC", "WWW"])
                self.assertEqual(database.read_bytes(), before)
                self.assertEqual(writer.execute("SELECT count(*) FROM moz_cookies").fetchone()[0], len(rows))

    def test_absent_database_is_not_created(self):
        with tempfile.TemporaryDirectory() as temporary:
            with self.assertRaises(sqlite3.OperationalError):
                helper["youtube_cookies"]("Zen", temporary, Path(temporary) / "snapshot")
            self.assertFalse((Path(temporary) / "cookies.sqlite").exists())

    def test_exclusive_wal_includes_latest_login_and_normalizes_modern_expiry(self):
        with tempfile.TemporaryDirectory() as profile, tempfile.TemporaryDirectory() as snapshot:
            database = Path(profile) / "cookies.sqlite"
            writer_code = """
import sqlite3, sys
connection = sqlite3.connect(sys.argv[1])
connection.execute('PRAGMA locking_mode=EXCLUSIVE')
connection.execute('PRAGMA journal_mode=WAL')
connection.execute('PRAGMA wal_autocheckpoint=0')
connection.execute('PRAGMA user_version=17')
connection.execute('CREATE TABLE moz_cookies (name TEXT, value TEXT, host TEXT, path TEXT, isSecure INTEGER, expiry INTEGER, originAttributes TEXT, creationTime INTEGER)')
connection.commit()
connection.execute('PRAGMA wal_checkpoint(TRUNCATE)')
connection.executemany('INSERT INTO moz_cookies VALUES (?, ?, ?, ?, ?, ?, ?, ?)', [
    ('SAPISID', 'latest-login', '.youtube.com', '/', 1, 4102444800000, '', 1),
    ('EXPIRED', 'old', '.youtube.com', '/', 1, 1600000000000, '', 2),
    ('SESSION', 'session', '.youtube.com', '/', 1, 0, '', 3),
    ('PRIVATE', 'other-site', '.google.com', '/', 1, 4102444800000, '', 4),
])
connection.commit()
print('ready', flush=True)
sys.stdin.read(1)
connection.close()
"""
            with subprocess.Popen([sys.executable, "-I", "-c", writer_code, str(database)],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as writer:
                try:
                    self.assertEqual(writer.stdout.readline().strip(), "ready")
                    self.assertFalse(Path(str(database) + "-shm").exists())
                    before = [Path(str(database) + suffix).read_bytes() for suffix in ("", "-wal")]
                    with self.assertRaisesRegex(sqlite3.OperationalError, "locked"):
                        helper["read_firefox_cookies"](database)
                    cookies = helper["youtube_cookies"]("Zen", profile, snapshot)
                    self.assertEqual([(cookie["name"], cookie["value"], cookie["expires"]) for cookie in cookies],
                                     [("SAPISID", "latest-login", 4102444800), ("SESSION", "session", 0)])
                    self.assertEqual([Path(str(database) + suffix).read_bytes() for suffix in ("", "-wal")], before)
                    self.assertTrue(all(path.stat().st_mode & 0o077 == 0 for path in Path(snapshot).iterdir()))
                finally:
                    writer.communicate("q", timeout=5)

    @unittest.skipIf(sys.platform == "darwin", "Linux browser layout and keyring")
    def test_chromium_default_profile_is_the_last_used_profile(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            root = home / ".config/chromium"
            (root / "Default").mkdir(parents=True)
            (root / "Profile 3").mkdir()
            state = {"profile": {"last_used": "Profile 3", "info_cache": {"Profile 3": {"name": "Music"}}}}
            (root / "Local State").write_text(json.dumps(state))
            profile = helper["default_profile"]("chromium.desktop", home, home / ".config")
            self.assertEqual(profile, {"browser": "Chromium", "name": "Music", "path": str(root / "Profile 3")})
            (root / "Local State").write_text("{}")
            profile = helper["default_profile"]("chromium.desktop", home, home / ".config")
            self.assertEqual(profile["path"], str(root / "Default"))
            (root / "Local State").write_text(json.dumps({"profile": {"last_used": "../chromium/Default"}}))
            with self.assertRaisesRegex(ValueError, "unambiguous"):
                helper["default_profile"]("chromium.desktop", home, home / ".config")
            with self.assertRaisesRegex(ValueError, "Open your browser once"):
                helper["default_profile"]("google-chrome.desktop", home, home / ".config")

    def chromium_profile(self, directory, version, rows):
        database = Path(directory) / "Network/Cookies"
        database.parent.mkdir()
        with closing(sqlite3.connect(database)) as writer:
            writer.execute("CREATE TABLE meta (key TEXT, value TEXT)")
            writer.execute("INSERT INTO meta VALUES ('version', ?)", (str(version),))
            writer.execute("""CREATE TABLE cookies (
                creation_utc INTEGER, host_key TEXT, top_frame_site_key TEXT, name TEXT, value TEXT,
                encrypted_value BLOB, path TEXT, expires_utc INTEGER, is_secure INTEGER)""")
            writer.executemany("INSERT INTO cookies VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                               [(index, host, partition, name, "", encrypted, path, expires, 1)
                                for index, (host, partition, name, encrypted, path, expires) in enumerate(rows)])
            writer.commit()
        return database

    def keyring(self, password):
        lookups = []
        helper["chromium_key"].cache_clear()
        self.addCleanup(helper["chromium_key"].cache_clear)
        original = helper["safe_storage_password"]
        self.addCleanup(helper.__setitem__, "safe_storage_password", original)
        helper["safe_storage_password"] = lambda application: lookups.append(application) or password
        return lookups

    @unittest.skipIf(sys.platform == "darwin", "Linux browser layout and keyring")
    def test_chromium_cookies_decrypt_v11_keyring_and_v10_fallback_values(self):
        # Encrypted with `openssl enc -aes-128-cbc` using Chromium's key derivation and IV.
        # v11: keyring password "synthetic-safe-storage"; v10: Chromium's fixed password.
        # Each plaintext starts with SHA-256 of its host, as in cookie database version 24.
        keyring_value = b"v11" + bytes.fromhex(
            "17f911b7385fa70e4798db5cb6372e68ddbc329eed3cb9bd5f65b6e36d08947f8a1b6ce029fd87b07591b838f9cafe67")
        fallback_value = b"v10" + bytes.fromhex(
            "aa98ae9044d479a531b64b16dbc66229d78cd05065b4f0c14fabc62f4fc86b5a"
            "5b8e45f65cb36c23ed7732b278a11b8a6a0da3bfabd7d3a4843ac00608c7bfd3")
        future = (4102444800 + 11644473600) * 1_000_000
        with tempfile.TemporaryDirectory() as profile:
            database = self.chromium_profile(profile, 24, [
                (".youtube.com", "", "SAPISID", keyring_value, "/", future),
                ("music.youtube.com", "", "MUSIC", fallback_value, "/", 0),
                (".youtube.com", "https://other.example", "PARTITIONED", keyring_value, "/", future),
                (".youtube.com", "", "EXPIRED", keyring_value, "/", 1),
                (".youtube.com", "", "OTHER_PATH", keyring_value, "/other", future),
                (".google.com", "", "GOOGLE", keyring_value, "/", future),
            ])
            lookups = self.keyring(b"synthetic-safe-storage")
            before = database.read_bytes()
            cookies = helper["youtube_cookies"]("Google Chrome", profile, Path(profile) / "snapshot")
            self.assertEqual(cookies, [
                {"name": "SAPISID", "value": "keyring-sapisid", "domain": ".youtube.com", "path": "/",
                 "secure": True, "expires": 4102444800},
                {"name": "MUSIC", "value": "basic-store-music", "domain": "music.youtube.com", "path": "/",
                 "secure": True, "expires": 0},
            ])
            self.assertEqual(lookups, ["chrome"])
            self.assertEqual(database.read_bytes(), before)
            # A running Chromium holds an exclusive lock, so the reader falls back to a private snapshot.
            with closing(sqlite3.connect(database)) as browser:
                browser.execute("PRAGMA locking_mode=EXCLUSIVE")
                browser.execute("UPDATE meta SET value = value")
                browser.commit()
                with self.assertRaisesRegex(sqlite3.OperationalError, "locked"):
                    helper["read_chromium_cookies"](database, "chrome")
                snapshot = Path(profile) / "snapshot"
                snapshot.mkdir()
                self.assertEqual(helper["youtube_cookies"]("Google Chrome", profile, snapshot), cookies)

    @unittest.skipIf(sys.platform == "darwin", "Linux browser layout and keyring")
    def test_chromium_values_bound_to_another_host_or_key_are_rejected(self):
        keyring_value = b"v11" + bytes.fromhex(
            "17f911b7385fa70e4798db5cb6372e68ddbc329eed3cb9bd5f65b6e36d08947f8a1b6ce029fd87b07591b838f9cafe67")
        for host, password in [("music.youtube.com", b"synthetic-safe-storage"), (".youtube.com", b"wrong")]:
            with self.subTest(host=host, password=password), tempfile.TemporaryDirectory() as profile:
                self.chromium_profile(profile, 24, [(host, "", "SAPISID", keyring_value, "/", 0)])
                self.keyring(password)
                with self.assertRaisesRegex(ValueError, "decrypt"):
                    helper["youtube_cookies"]("Chromium", profile, Path(profile) / "snapshot")

    @unittest.skipIf(sys.platform == "darwin", "Linux browser layout and keyring")
    def test_chromium_cookies_before_version_24_have_no_host_prefix(self):
        legacy_value = b"v11" + bytes.fromhex("e4b28f92b6254c10848c12f6856fd5fa")
        with tempfile.TemporaryDirectory() as profile:
            self.chromium_profile(profile, 23, [(".youtube.com", "", "SAPISID", legacy_value, "/", 0)])
            lookups = self.keyring(b"synthetic-safe-storage")
            cookies = helper["youtube_cookies"]("Brave", profile, Path(profile) / "snapshot")
            self.assertEqual([(cookie["name"], cookie["value"]) for cookie in cookies], [("SAPISID", "legacy-sapisid")])
            self.assertEqual(lookups, ["brave"])

    @unittest.skipIf(sys.platform == "darwin", "Linux browser layout and keyring")
    def test_helium_reads_its_profile_with_the_chromium_safe_storage_key(self):
        keyring_value = b"v11" + bytes.fromhex(
            "17f911b7385fa70e4798db5cb6372e68ddbc329eed3cb9bd5f65b6e36d08947f8a1b6ce029fd87b07591b838f9cafe67")
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            root = home / ".config/net.imput.helium"
            (root / "Default").mkdir(parents=True)
            (root / "Local State").write_text("{}")
            for desktop in ("helium.desktop", "net.imput.helium.desktop"):
                profile = helper["default_profile"](desktop, home, home / ".config")
                self.assertEqual(profile, {"browser": "Helium", "name": "Default", "path": str(root / "Default")})
            self.chromium_profile(profile["path"], 24, [(".youtube.com", "", "SAPISID", keyring_value, "/", 0)])
            lookups = self.keyring(b"synthetic-safe-storage")
            cookies = helper["youtube_cookies"]("Helium", profile["path"], Path(temporary) / "snapshot")
            self.assertEqual([(cookie["name"], cookie["value"]) for cookie in cookies], [("SAPISID", "keyring-sapisid")])
            self.assertEqual(lookups, ["chromium"])

    @unittest.skipUnless(sys.platform == "darwin", "macOS browser layout")
    def test_macos_default_browser_resolves_its_profile_and_safari_is_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            support = home / "Library/Application Support"
            for bundle, (browser, directory) in helper["MACOS"].items():
                root = support / directory
                (root / "Default").mkdir(parents=True)
                if browser in ("Zen", "Firefox"):
                    (root / "profiles.ini").write_text("[Profile0]\nName=Music\nPath=Default\nIsRelative=1\nDefault=1\n")
                else:
                    (root / "Local State").write_text(json.dumps({"profile": {"info_cache": {"Default": {"name": "Music"}}}}))
                profile = helper["default_profile"](bundle, home, home / ".config")
                self.assertEqual(profile, {"browser": browser, "name": "Music", "path": str((root / "Default").resolve())})
            for bundle in ("com.apple.Safari", "org.mozilla.firefox.evil"):
                with self.assertRaisesRegex(ValueError, "not supported"):
                    helper["default_profile"](bundle, home, home / ".config")

    @unittest.skipUnless(sys.platform == "darwin", "macOS Keychain key derivation and CommonCrypto")
    def test_macos_chromium_cookies_use_the_keychain_password(self):
        # Encrypted with `openssl enc -aes-128-cbc`: PBKDF2-SHA1 of "synthetic-safe-storage" with
        # 1003 rounds, as Chromium does on macOS, and a SHA-256 host prefix (database version 24).
        value = b"v10" + bytes.fromhex(
            "2545d8e39da1a18b5b4aa2b75a5e92bece6e2529d9e533850c4760d1fc19c7773be063f8c28dab2f65b6a3b1bef12188")
        with tempfile.TemporaryDirectory() as profile:
            self.chromium_profile(profile, 24, [(".youtube.com", "", "SAPISID", value, "/", 0)])
            lookups = self.keyring(b"synthetic-safe-storage")
            cookies = helper["youtube_cookies"]("Google Chrome", profile, Path(profile) / "snapshot")
            self.assertEqual([(cookie["name"], cookie["value"]) for cookie in cookies], [("SAPISID", "keyring-sapisid")])
            self.assertEqual(lookups, ["chrome"])
            self.keyring(b"wrong")
            with self.assertRaisesRegex(ValueError, "decrypt"):
                helper["youtube_cookies"]("Google Chrome", profile, Path(profile) / "snapshot")

    @unittest.skipUnless(sys.platform == "darwin", "macOS Keychain key derivation and CommonCrypto")
    def test_ardia_reads_cookies_from_its_profile_root(self):
        # Encrypted with `openssl enc -aes-128-cbc`, keyed by `openssl kdf PBKDF2` of "synthetic-ardia-storage"
        # with 1003 rounds, and a SHA-256 host prefix, the format Ardia 0.2 writes.
        value = b"v10" + bytes.fromhex(
            "6be6978b3cd6205f7c905ea0a2a6915285384d1ecf9cdbd7ef16a4968e81df4f7db1ba885a2e9755933e9044a3ba0cd0")
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            root = home / "Library/Application Support/com.ardia.browser/Chromium"
            (root / "Default").mkdir(parents=True)
            (root / "Local State").write_text("{}")
            profile = helper["default_profile"]("com.ardia.browser", home, home / ".config")
            # Ardia keeps Cookies in the profile root, not in Network/.
            database = self.chromium_profile(profile["path"], 24, [(".youtube.com", "", "SAPISID", value, "/", 0)])
            database.rename(Path(profile["path"]) / "Cookies")
            self.keyring(b"synthetic-ardia-storage")
            cookies = helper["youtube_cookies"](profile["browser"], profile["path"], home / "snapshot")
            self.assertEqual([(cookie["name"], cookie["value"]) for cookie in cookies], [("SAPISID", "ardia-sapisid")])

    def test_snapshot_rejects_oversized_database(self):
        with tempfile.TemporaryDirectory() as profile, tempfile.TemporaryDirectory() as snapshot:
            database = Path(profile) / "cookies.sqlite"
            with database.open("wb") as output:
                output.truncate(64 * 1024 * 1024 + 1)
            with self.assertRaisesRegex(ValueError, "too large"):
                helper["snapshot_database"](database, Path(snapshot))
            self.assertEqual(list(Path(snapshot).iterdir()), [])


unittest.main(argv=["browser_session_tests"])
