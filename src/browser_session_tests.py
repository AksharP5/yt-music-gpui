import base64
from collections.abc import Callable
from contextlib import closing
import ctypes
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
import unittest.mock
from pathlib import Path
from types import SimpleNamespace

helper = {"__name__": "browser_session"}
exec(compile(sys.stdin.read(), "browser_session.py", "exec"), helper)


@unittest.skipIf(sys.platform == "win32", "Linux launchers")
class LinuxLauncherTests(unittest.TestCase):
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
        self.native_xdg = self.config / "mozilla/firefox"
        app_home = self.home / ".var/app/org.mozilla.firefox"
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

    def open(self, desktop=None, *, home=None):
        home = self.home if home is None else home
        return helper["open_linux_browser"](
            desktop or self.desktop, self.uri, home, helper["config_home"](home)
        )

    def _check_profile_states(
        self, root: Path, browser: str, select: Callable[[], dict[str, str]], *, launches=None
    ) -> None:
        def reject(error: str) -> None:
            with self.subTest(profile=error):
                if launches is not None:
                    launches.reset_mock()
                with self.assertRaisesRegex(ValueError, error):
                    select()
                if launches is not None:
                    self.assertEqual(launches.mock_calls, [])

        reject("Open your browser once")
        release = root / "fixture.Default (release)"
        (root / "old").mkdir(parents=True)
        (root / "profiles.ini").write_text(
            "[Profile0]\nName=Music\nPath=old\nIsRelative=1\nDefault=1\n"
            f"[Profile1]\nName=Music\nPath={release.name}\nIsRelative=1\n"
            f"[InstallA]\nDefault={release.name}\n"
        )
        reject("profile is unavailable")
        release.mkdir()
        installs = root / "installs.ini"
        installs.write_text("[B]\nDefault=old\n")
        reject("no unambiguous default profile")
        installs.write_text(f"[B]\nDefault={release.name}\n")
        if launches is not None:
            launches.reset_mock()
        self.assertEqual(select(), {"browser": browser, "name": "Music", "path": str(release)})
        if launches is not None:
            self.assertEqual(
                launches.mock_calls,
                [unittest.mock.call.selected([self.uri], self.context, 3, None, None, None, None)],
            )

    def test_firefox_launcher_and_profile_belong_to_the_selected_installation(self) -> None:
        native_legacy = ".mozilla/firefox"
        native_xdg = "custom-config/mozilla/firefox"
        flatpak_legacy = ".var/app/org.mozilla.firefox/.mozilla/firefox"
        flatpak_xdg = ".var/app/org.mozilla.firefox/config/mozilla/firefox"
        # Each row gives the expected root, the selected desktop entry and its inputs.
        for root, desktop, command, legacy, arch in (
            (native_xdg, self.desktop, self.native_exec, "01", None),
            (native_legacy, "firefox.desktop", self.native_exec, "directory", None),
            (native_legacy, "firefox.desktop", self.native_exec, "marker", None),
            (native_legacy, self.desktop, self.native_exec, "10", None),
            (flatpak_xdg, self.desktop, self.flatpak_exec, "01", "x86_64"),
            (flatpak_legacy, self.desktop, self.flatpak_exec, "directory", "x86_64"),
            (
                flatpak_legacy, self.desktop,
                self.flatpak_exec.replace("x86_64", "aarch64"), "10", "aarch64",
            ),
        ):
            with (
                self.subTest(root=root, desktop=desktop, legacy=legacy, arch=arch),
                tempfile.TemporaryDirectory(dir=self.home) as directory,
                unittest.mock.patch.dict(os.environ),
            ):
                home = Path(directory)
                os.environ.update(HOME=str(home), XDG_CONFIG_HOME=str(home / "custom-config"))
                if legacy == "directory":
                    (home / root).mkdir(parents=True)
                elif legacy == "marker":
                    (home / "mozilla").touch()
                else:
                    os.environ["MOZ_LEGACY_HOME"] = legacy

                for decoy in (native_xdg, flatpak_xdg):
                    if decoy != root:
                        self.profile(home / decoy, "Music")
                if arch:
                    self.profile(home / native_legacy, "Music")
                    (home / "mozilla").mkdir()

                selected = self.launcher(command, "org.mozilla.firefox" if arch else None)
                if desktop == self.desktop:
                    other_id, other = "firefox.desktop", self.launcher(self.native_exec)
                else:
                    other_id, other = self.desktop, self.launcher(self.flatpak_exec, "org.mozilla.firefox")
                self.resolve.side_effect = {desktop: selected, other_id: other}.get
                launches = unittest.mock.Mock()
                launches.attach_mock(selected.launch_uris_as_manager, "selected")
                launches.attach_mock(other.launch_uris_as_manager, "other")

                def select() -> dict[str, str]:
                    self.resolve.reset_mock()
                    self.flatpak_info.reset_mock()
                    try:
                        return self.open(desktop, home=home)
                    finally:
                        self.resolve.assert_called_once_with(desktop)
                        if arch:
                            self.flatpak_info.assert_called_once_with(
                                ["/usr/bin/flatpak", "info", "--show-permissions",
                                 f"app/org.mozilla.firefox/{arch}/stable"],
                                check=True, capture_output=True, text=True, timeout=5,
                            )
                        else:
                            self.flatpak_info.assert_not_called()

                self._check_profile_states(home / root, "Firefox", select, launches=launches)
                self.assertEqual(self.context.mock_calls, [])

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

    def test_debian_firefox_esr_opens_its_own_launcher(self):
        profile = self.profile(self.native_xdg, "default-esr")
        app = self.launcher(f"{self.executable('usr/lib/firefox-esr/firefox-esr')} %u")
        self.assertEqual(self.open("firefox-esr.desktop"), profile)
        app.launch_uris_as_manager.assert_called_once()

    def test_failed_launcher_resolution_never_reads_profile_or_launches(self):
        with unittest.mock.patch.dict(helper, {"firefox_profile": unittest.mock.Mock()}):
            other = self.launcher(self.native_exec)
            self.resolve.side_effect = {"firefox.desktop": other}.get
            with self.assertRaisesRegex(ValueError, "missing or hidden"):
                self.open()
            other.launch_uris_as_manager.assert_not_called()
            self.resolve.side_effect = None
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

    def test_snap_and_flatpak_browsers_use_the_profile_inside_their_own_folder(self) -> None:
        shared = self.home / "exports"
        (shared / "applications").mkdir(parents=True)
        (self.home / "snap/brave/723").mkdir(parents=True)
        (self.home / "snap/brave/current").symlink_to("723")
        flatpaks = {
            "com.google.Chrome": ("Google Chrome", "google-chrome"),
            "com.brave.Browser": ("Brave", "BraveSoftware/Brave-Browser"),
            "org.chromium.Chromium": ("Chromium", "chromium"),
            "com.microsoft.Edge": ("Microsoft Edge", "microsoft-edge"),
            "com.vivaldi.Vivaldi": ("Vivaldi", "vivaldi"),
        }
        snaps = {
            "chromium_chromium": ("Chromium", "snap/chromium/common/chromium"),
            "brave_brave": ("Brave", "snap/brave/current/.config/BraveSoftware/Brave-Browser"),
        }

        def selected(name, browser, folder):
            (folder / "Default").mkdir(parents=True)
            (folder / "Local State").write_text("{}")
            self.assertEqual(
                helper["default_profile"](f"{name}.desktop", self.home, self.config),
                {"browser": browser, "name": "Default", "path": str(folder / "Default")},
            )

        with (
            unittest.mock.patch.object(sys, "platform", "linux"),
            unittest.mock.patch.dict(os.environ, {"XDG_DATA_DIRS": str(shared)}),
        ):
            for app, (browser, folder) in flatpaks.items():
                # Chrome's and Brave's native packages install an entry with the same name.
                entry = shared / f"applications/{app}.desktop"
                entry.write_text("[Desktop Entry]\nExec=/usr/bin/browser %U\n")
                selected(app, browser, self.config / folder)
                entry.write_text(f"[Desktop Entry]\nX-Flatpak={app}\n")
                selected(app, browser, self.home / ".var/app" / app / "config" / folder)
            for name, (browser, folder) in snaps.items():
                selected(name, browser, self.home / folder)
            self._check_profile_states(
                self.home / "snap/firefox/common/.mozilla/firefox",
                "Firefox",
                lambda: helper["default_profile"]("firefox_firefox.desktop", self.home, self.config),
            )
            app = "io.gitlab.librewolf-community"
            (shared / f"applications/{app}.desktop").write_text(f"[Desktop Entry]\nX-Flatpak={app}\n")
            data = self.home / ".var/app" / app
            current = (self.config / "librewolf/librewolf", data / "config/librewolf/librewolf")
            earlier = (self.home / ".librewolf", data / ".librewolf")
            for roots in (current, earlier):
                # The Flatpak's folder is checked while the native browser already has a profile.
                for name, root in zip(("librewolf", app), roots):
                    self._check_profile_states(
                        root,
                        "LibreWolf",
                        lambda: helper["default_profile"](f"{name}.desktop", self.home, self.config),
                    )
                for root in roots:
                    shutil.rmtree(root)

    def test_an_unsupported_default_browser_offers_an_installed_one_that_has_a_profile(self) -> None:
        launchers = set()

        def launcher(desktop):
            if desktop not in launchers:
                raise ValueError("The browser's launcher is missing or hidden.")
            return None, None, None

        def resolve():
            return helper["browser_profile"]("opera.desktop", [], self.home, self.config)

        with (
            unittest.mock.patch.object(sys, "platform", "linux"),
            unittest.mock.patch.dict(os.environ, {"XDG_DATA_DIRS": str(self.home / "exports")}),
            unittest.mock.patch.dict(helper, linux_app=launcher),
        ):
            root = self.config / "BraveSoftware/Brave-Browser"
            (root / "Default").mkdir(parents=True)
            (root / "Local State").write_text("{}")
            # Chromium is installed but was never opened, and Brave's profile outlived it.
            launchers.add("chromium.desktop")
            with self.assertRaisesRegex(ValueError, "Sign in to YouTube Music in one of these"):
                resolve()
            launchers.add("brave-browser.desktop")
            offer = resolve()
        self.assertEqual((offer["handler"], offer["browser"]), ("brave-browser.desktop", "Brave"))
        self.assertIn("You can sign in with Brave instead.", offer["reason"])

    def test_desktop_entry_ignores_empty_and_relative_xdg_data_dirs(self) -> None:
        cwd = self.home / "cwd"
        (cwd / "applications").mkdir(parents=True)
        (cwd / "applications/com.brave.Browser.desktop").write_text(
            "[Desktop Entry]\nX-Flatpak=from-cwd\n"
        )
        (cwd / "rel/applications").mkdir(parents=True)
        (cwd / "rel/applications/com.brave.Browser.desktop").write_text(
            "[Desktop Entry]\nX-Flatpak=from-rel\n"
        )
        shared = self.home / "shared"
        (shared / "applications").mkdir(parents=True)
        (shared / "applications/com.brave.Browser.desktop").write_text(
            "[Desktop Entry]\nX-Flatpak=com.brave.Browser\n"
        )
        previous = Path.cwd()
        os.chdir(cwd)
        try:
            with unittest.mock.patch.dict(os.environ, {"XDG_DATA_DIRS": f":rel:{shared}"}):
                self.assertEqual(
                    helper["desktop_entry"]("com.brave.Browser.desktop", self.home).get("X-Flatpak"),
                    "com.brave.Browser",
                )
            with unittest.mock.patch.dict(os.environ, {"XDG_DATA_DIRS": ":rel:"}):
                self.assertEqual(
                    helper["data_dirs"](),
                    (Path("/usr/local/share"), Path("/usr/share")),
                )
                self.assertNotEqual(
                    helper["desktop_entry"]("com.brave.Browser.desktop", self.home).get("X-Flatpak"),
                    "from-cwd",
                )
        finally:
            os.chdir(previous)

    def test_ardia_prefers_an_existing_linux_profile_over_the_new_gpui_layout(self) -> None:
        os.environ["XDG_DATA_HOME"] = str(self.home / "data")
        current = self.home / "data/ardia-gpui/Chromium"
        earlier = self.config / "ardia"
        for root in (current, earlier):
            (root / "Default").mkdir(parents=True)
        (current / "Local State").write_text("{}")

        def select():
            return helper["default_profile"]("ardia.desktop", self.home, self.config)

        with unittest.mock.patch.object(sys, "platform", "linux"):
            self.assertEqual(select(), {"browser": "Ardia", "name": "Default", "path": str(current / "Default")})
            state = earlier / "Local State"
            state.symlink_to(current / "Local State")
            self.assertEqual(select()["path"], str(current / "Default"))
            state.unlink()
            state.write_text("{}")
            self.assertEqual(select()["path"], str(earlier / "Default"))
            os.environ["ARDIA_DATA_DIR"] = str(self.home / "custom")
            with self.assertRaisesRegex(ValueError, "custom"):
                select()

    def test_ardia_uses_the_default_data_home_for_a_fresh_install(self) -> None:
        root = self.home / ".local/share/ardia-gpui/Chromium"
        (root / "Profile 2").mkdir(parents=True)
        (root / "Local State").write_text(json.dumps({"profile": {"last_used": "Profile 2"}}))
        with unittest.mock.patch.object(sys, "platform", "linux"):
            profile = helper["default_profile"]("ardia.desktop", self.home, self.config)
            self.assertEqual(profile["path"], str(root / "Profile 2"))
            with self.assertRaisesRegex(ValueError, "isn't supported"):
                helper["default_profile"]("ardia-little.desktop", self.home, self.config)

    def test_zen_profile_belongs_to_the_selected_installation(self) -> None:
        native_xdg = ".config/zen"
        native_legacy = ".zen"
        flatpak = ".var/app/app.zen_browser.zen/.zen"
        launchers = self.home / "data/applications"
        launchers.mkdir(parents=True)
        for desktop, root, command in (
            ("zen.desktop", native_xdg, None),
            ("zen-browser.desktop", native_legacy, None),
            ("userapp-Zen-TEST01.desktop", native_xdg, "/opt/zen-browser-bin/zen-bin %u"),
            ("userapp-Firefox-TEST01.desktop", native_legacy, "/usr/lib/zen-browser/zen %u"),
            ("app.zen_browser.zen.desktop", flatpak, None),
        ):
            with (
                self.subTest(desktop=desktop, root=root),
                tempfile.TemporaryDirectory(dir=self.home) as directory,
                unittest.mock.patch.object(sys, "platform", "linux"),
                unittest.mock.patch.dict(os.environ, {"XDG_DATA_HOME": str(launchers.parent)}),
            ):
                home = Path(directory)
                if command:
                    (launchers / desktop).write_text(
                        "[Desktop Entry]\nType=Application\nName=Firefox\n"
                        f"NoDisplay=true\nExec={command}\n"
                    )
                self.profile(home / (native_xdg if root == flatpak else flatpak), "Music")

                def select() -> dict[str, str]:
                    return helper["default_profile"](desktop, home, home / ".config")

                self._check_profile_states(home / root, "Zen", select)
                if root == native_xdg:
                    self.profile(home / native_legacy, "Music")
                    with self.assertRaisesRegex(ValueError, "Open your browser once"):
                        select()

    def test_generated_zen_entry_requires_a_recognized_command(self) -> None:
        desktop = "userapp-Zen-TEST01.desktop"
        launchers = self.home / ".local/share/applications"
        launchers.mkdir(parents=True)
        self.profile(self.config / "zen", "Music")
        with unittest.mock.patch.object(sys, "platform", "linux"):
            for command in (None, "/usr/bin/firefox %u", "/opt/zen-browser-bin/zen-bin -P other %u"):
                with self.subTest(command=command):
                    if command:
                        (launchers / desktop).write_text(
                            f"[Desktop Entry]\nType=Application\nName=Zen\nExec={command}\n"
                        )
                    with self.assertRaisesRegex(ValueError, "Your default browser isn't supported"):
                        helper["default_profile"](desktop, self.home, self.config)


class BrowserSessionTests(unittest.TestCase):
    @unittest.skipIf(sys.platform == "win32", "XDG folders")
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
            with self.assertRaises((sqlite3.OperationalError, FileNotFoundError)):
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
                    if sys.platform != "win32":  # There, the folder's own access rules keep the copy private.
                        self.assertTrue(all(path.stat().st_mode & 0o077 == 0 for path in Path(snapshot).iterdir()))
                finally:
                    writer.communicate("q", timeout=5)

    @unittest.skipUnless(sys.platform == "linux", "Linux browser layout and keyring")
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

    @unittest.skipUnless(sys.platform == "linux", "Linux browser layout and keyring")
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

    @staticmethod
    def tool(directory, name, script):
        path = Path(directory) / name
        path.write_text("#!/bin/sh\n" + script)
        path.chmod(0o700)
        return str(path)

    @unittest.skipUnless(sys.platform == "linux", "Linux browser layout and keyring")
    def test_kde_chromium_key_comes_from_the_network_wallet_when_secret_service_has_none(self):
        keyring_value = b"v11" + bytes.fromhex(
            "17f911b7385fa70e4798db5cb6372e68ddbc329eed3cb9bd5f65b6e36d08947f8a1b6ce029fd87b07591b838f9cafe67")
        with tempfile.TemporaryDirectory() as profile, tempfile.TemporaryDirectory() as tools:
            # Chromium on KDE never writes to Secret Service, so secret-tool finds nothing.
            secret_tool = self.tool(tools, "secret-tool", "exit 1\n")
            dbus_send = self.tool(tools, "dbus-send", 'echo "   Music Wallet"\n')
            kwallet_query = self.tool(tools, "kwallet-query", """
                [ "$*" = "--read-password Chrome Safe Storage --folder Chrome Keys Music Wallet" ] || exit 1
                echo synthetic-safe-storage
            """)
            self.chromium_profile(profile, 24, [(".youtube.com", "", "SAPISID", keyring_value, "/", 0)])
            helper["chromium_key"].cache_clear()
            self.addCleanup(helper["chromium_key"].cache_clear)
            paths = {"SECRET_TOOL": secret_tool, "DBUS_SEND": dbus_send, "KWALLET_QUERY": kwallet_query}
            with unittest.mock.patch.dict(helper, paths), \
                    unittest.mock.patch.dict(os.environ, {"XDG_CURRENT_DESKTOP": "KDE"}):
                cookies = helper["youtube_cookies"]("Google Chrome", profile, Path(profile) / "snapshot")
            self.assertEqual([(cookie["name"], cookie["value"]) for cookie in cookies], [("SAPISID", "keyring-sapisid")])

    @unittest.skipUnless(sys.platform == "linux", "Linux keyring")
    def test_kde_lookups_finish_inside_the_app_limit_when_secret_service_hangs(self):
        # Scaled down: the app's limit stands in for KEYRING_SECONDS.
        limits = {"KEYRING_SECONDS": 1.5, "KDE_SECRET_SERVICE_SECONDS": 0.5}
        for kwallet, answered in [("echo synthetic-safe-storage\n", True), ("exec sleep 30\n", False)]:
            with self.subTest(answered=answered), tempfile.TemporaryDirectory() as tools:
                paths = {"SECRET_TOOL": self.tool(tools, "secret-tool", "exec sleep 30\n"),
                         "DBUS_SEND": self.tool(tools, "dbus-send", "echo kdewallet\n"),
                         "KWALLET_QUERY": self.tool(tools, "kwallet-query", kwallet)}
                with unittest.mock.patch.dict(helper, paths | limits), \
                        unittest.mock.patch.dict(os.environ, {"XDG_CURRENT_DESKTOP": "KDE"}):
                    start = time.monotonic()
                    if answered:
                        self.assertEqual(helper["safe_storage_password"]("chrome"), b"synthetic-safe-storage")
                    else:
                        with self.assertRaisesRegex(ValueError, "Unlock the keyring"):
                            helper["safe_storage_password"]("chrome")
                    self.assertLess(time.monotonic() - start, limits["KEYRING_SECONDS"] + 0.5)

    def test_unreadable_chromium_cookie_database_version_is_reported_plainly(self):
        with tempfile.TemporaryDirectory() as profile:
            database = self.chromium_profile(profile, "unknown", [])
            with self.assertRaisesRegex(ValueError, "^The browser's cookie database is in an unsupported format"):
                helper["read_chromium_cookies"](database, "chrome")

    @unittest.skipUnless(sys.platform == "linux", "Linux browser layout and keyring")
    def test_chromium_values_bound_to_another_host_or_key_are_rejected(self):
        keyring_value = b"v11" + bytes.fromhex(
            "17f911b7385fa70e4798db5cb6372e68ddbc329eed3cb9bd5f65b6e36d08947f8a1b6ce029fd87b07591b838f9cafe67")
        for host, password in [("music.youtube.com", b"synthetic-safe-storage"), (".youtube.com", b"wrong")]:
            with self.subTest(host=host, password=password), tempfile.TemporaryDirectory() as profile:
                self.chromium_profile(profile, 24, [(host, "", "SAPISID", keyring_value, "/", 0)])
                self.keyring(password)
                with self.assertRaisesRegex(ValueError, "decrypt"):
                    helper["youtube_cookies"]("Chromium", profile, Path(profile) / "snapshot")

    @unittest.skipUnless(sys.platform == "linux", "Linux browser layout and keyring")
    def test_chromium_cookies_before_version_24_have_no_host_prefix(self):
        legacy_value = b"v11" + bytes.fromhex("e4b28f92b6254c10848c12f6856fd5fa")
        with tempfile.TemporaryDirectory() as profile:
            self.chromium_profile(profile, 23, [(".youtube.com", "", "SAPISID", legacy_value, "/", 0)])
            lookups = self.keyring(b"synthetic-safe-storage")
            cookies = helper["youtube_cookies"]("Brave", profile, Path(profile) / "snapshot")
            self.assertEqual([(cookie["name"], cookie["value"]) for cookie in cookies], [("SAPISID", "legacy-sapisid")])
            self.assertEqual(lookups, ["brave"])

    @unittest.skipUnless(sys.platform == "linux", "Linux browser layout and keyring")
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
            home = Path(temporary).resolve()
            support = home / "Library/Application Support"
            for bundle, (browser, directory) in helper["MACOS"].items():
                root = support / directory
                (root / "Default").mkdir(parents=True)
                if browser in ("Zen", "Firefox"):
                    (root / "profiles.ini").write_text("[Profile0]\nName=Music\nPath=Default\nIsRelative=1\nDefault=1\n")
                else:
                    (root / "Local State").write_text(json.dumps({"profile": {"info_cache": {"Default": {"name": "Music"}}}}))
                profile = helper["default_profile"](bundle, home, home / ".config")
                self.assertEqual(profile, {"browser": browser, "name": "Music", "path": str(root / "Default")})
            for bundle in ("com.apple.Safari", "org.mozilla.firefox.evil"):
                with self.assertRaisesRegex(ValueError, "isn't supported"):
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

    @unittest.skipUnless(sys.platform == "win32", "Windows browser registrations")
    def test_windows_offers_a_readable_browser_only_when_the_default_is_not(self):
        with tempfile.TemporaryDirectory() as temporary:
            folder = Path(temporary).resolve()
            edge, helium, firefox, zen = "MSEdgeHTM", "HeliumHTM.AB12", "FirefoxURL-AAAA", "FirefoxURL-BBBB"
            programs = {edge: "msedge.exe", helium: "chrome.exe", firefox: "firefox.exe", zen: "zen.exe",
                        "OperaStable": "opera.exe"}
            for handler, crypt in ((edge, {"app_bound_encrypted_key": "synthetic"}), (helium, {})):
                root = folder / helper["WINDOWS_CHROMIUM"][handler.partition(".")[0]][1]
                (root / "Default").mkdir(parents=True)
                (root / "Local State").write_text(json.dumps({"os_crypt": crypt}))
            for name, install in (("Mozilla/Firefox", "AAAA"), ("zen", "BBBB")):
                (folder / name / "music").mkdir(parents=True)
                (folder / name / "profiles.ini").write_text(
                    "[Profile0]\nName=Music\nPath=music\nIsRelative=1\n[Profile1]\nName=Other\nPath=other\nIsRelative=1\n")
                # Another installation has its own default, which must not be picked or block this one.
                (folder / name / "installs.ini").write_text(f"[{install}]\nDefault=music\n[CCCC]\nDefault=other\n")

            def resolve(default, installed, chosen=""):
                registry = {"default_link_handler": lambda: default, "installed_link_handlers": lambda: installed,
                            "link_program": lambda handler: folder / programs[handler]}
                with unittest.mock.patch.dict(helper, registry), unittest.mock.patch.dict(
                        os.environ, {"APPDATA": str(folder), "LOCALAPPDATA": str(folder)}):
                    return helper["windows_browser"](chosen)

            for handler, browser, path in ((firefox, "Firefox", "Mozilla/Firefox/music"), (zen, "Zen", "zen/music"),
                                           (helium, "Helium", "imput/Helium/User Data/Default")):
                for chosen in ("", handler):
                    found = resolve(edge if chosen else handler, [], chosen)
                    self.assertEqual(found["program"], str(folder / programs[handler]))
                    self.assertEqual((found["profile"]["browser"], found["profile"]["path"]), (browser, str(folder / path)))
            offer = resolve(edge, [edge, firefox])
            self.assertEqual((offer["handler"], offer["browser"]), (firefox, "Firefox"))
            self.assertIn("Microsoft Edge doesn't let other apps read", offer["reason"])
            self.assertEqual(resolve("OperaStable", [zen])["browser"], "Zen")
            with self.assertRaisesRegex(ValueError, "Firefox or Zen"):
                resolve(edge, [edge])

    def windows_chromium_profile(self, folder, value):
        """A profile whose key is protected for this Windows user, as Chromium does."""
        class Blob(ctypes.Structure):
            _fields_ = [("size", ctypes.c_uint32), ("data", ctypes.c_char_p)]
        output = Blob()
        self.assertTrue(ctypes.windll.crypt32.CryptProtectData(
            ctypes.byref(Blob(32, bytes(range(32)))), None, None, None, None, 1, ctypes.byref(output)))
        # c_char_p would stop at the first zero byte, so read the blob by its size.
        key = ctypes.string_at(ctypes.cast(ctypes.byref(output, Blob.data.offset),
                                           ctypes.POINTER(ctypes.c_void_p))[0], output.size)
        (folder / "Local State").write_text(json.dumps(
            {"os_crypt": {"encrypted_key": base64.b64encode(b"DPAPI" + key).decode()}}))
        profile = folder / "Default"
        profile.mkdir()
        database = self.chromium_profile(profile, 24, [(".youtube.com", "", "SAPISID", value, "/", 0)])
        return profile, database

    # AES-256-GCM of the host's SHA-256 and "windows-sapisid" with key 00..1f and nonce 00..0b,
    # made with the cryptography package.
    windows_value = bytes.fromhex(
        "000102030405060708090a0b7bb0b7456ccd5aad2224450824c85317781f9c1e0d7d51fd5bb6cdca9e03effb7679c098"
        "c0b661b507c50f84fbee4c34e24551467c387ca1397bd0df30c5ec")

    @unittest.skipUnless(sys.platform == "win32", "Windows DPAPI and CNG")
    def test_windows_chromium_cookies_decrypt_for_this_user_and_app_bound_ones_are_refused(self):
        tampered = self.windows_value[:-1] + bytes([self.windows_value[-1] ^ 1])
        for value, error in ((b"v10" + self.windows_value, None), (b"v10" + tampered, "Could not decrypt"),
                             (b"v20" + self.windows_value, "doesn't let other apps read")):
            with self.subTest(error=error), tempfile.TemporaryDirectory() as temporary:
                profile, _ = self.windows_chromium_profile(Path(temporary), value)
                read = lambda: helper["youtube_cookies"]("Helium", profile, Path(temporary) / "snapshot")
                if error:
                    with self.assertRaisesRegex(ValueError, error):
                        read()
                else:
                    self.assertEqual([(cookie["name"], cookie["value"]) for cookie in read()],
                                     [("SAPISID", "windows-sapisid")])

    @unittest.skipUnless(sys.platform == "win32", "Windows file sharing")
    def test_an_open_windows_chromium_browser_asks_to_be_closed(self):
        create = ctypes.WinDLL("kernel32").CreateFileW
        create.restype = ctypes.c_void_p
        with tempfile.TemporaryDirectory() as temporary:
            profile, database = self.windows_chromium_profile(Path(temporary), b"v10" + self.windows_value)
            # GENERIC_READ, no sharing, OPEN_EXISTING: how a running Chromium holds its cookies.
            handle = ctypes.c_void_p(create(str(database), 0x80000000, 0, None, 3, 0, None))
            try:
                with self.assertRaisesRegex(ValueError, "Close every Helium window"):
                    helper["youtube_cookies"]("Helium", profile, Path(temporary) / "snapshot")
            finally:
                ctypes.windll.kernel32.CloseHandle(handle)

    def test_snapshot_rejects_oversized_database(self):
        with tempfile.TemporaryDirectory() as profile, tempfile.TemporaryDirectory() as snapshot:
            database = Path(profile) / "cookies.sqlite"
            with database.open("wb") as output:
                output.truncate(64 * 1024 * 1024 + 1)
            with self.assertRaisesRegex(ValueError, "too large"):
                helper["snapshot_database"](database, Path(snapshot))
            self.assertEqual(list(Path(snapshot).iterdir()), [])


unittest.main(argv=["browser_session_tests"])
