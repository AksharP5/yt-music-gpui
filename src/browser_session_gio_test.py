"""Check desktop ID precedence and URI handoff with system GIO on Linux."""

import json
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

DESKTOP = "org.mozilla.firefox.desktop"
URI = "https://example.invalid/sign-in?q=a%20b&next=%2F"
SOURCE = Path(__file__).with_name("browser_session.py")

# Change only the executable paths so GIO can launch recorders in a scratch
# directory. The helper still resolves the ID, checks the entry and opens it.
RUN_HELPER = """
import sys
from pathlib import Path
source, native, flatpak = sys.argv[1:4]
sys.argv[1:4] = []
helper = {"__name__": "browser_session"}
exec(compile(Path(source).read_bytes(), source, "exec"), helper)
helper.update(NATIVE_FIREFOX=(native,), FLATPAK=flatpak)
helper["main"]()
"""
RECORDER = r"""#!/usr/bin/python3 -I
import json
import os
import sys
from pathlib import Path
if sys.argv[1:2] == ["info"]:
    assert sys.argv[2:] == ["--show-permissions", "app/org.mozilla.firefox/x86_64/stable"]
    print("[Context]\npersistent=.mozilla;\nfilesystems=xdg-download;xdg-config/gtk-3.0:ro;")
else:
    record = Path(os.environ["RECORD"])
    temporary = record.with_suffix(".tmp")
    temporary.write_text(json.dumps({
        "package": Path(sys.argv[0]).name,
        "desktop": os.environ["GIO_LAUNCHED_DESKTOP_FILE"],
        "arguments": sys.argv[1:],
        "legacy_home": os.environ.get("MOZ_LEGACY_HOME"),
    }))
    print("A browser can write to stdout without contaminating the helper response.")
    temporary.rename(record)
"""


class FirefoxGioTest(unittest.TestCase):
    def test_real_gio_opens_the_entry_that_owns_the_returned_profile(self):
        for first in ("native", "flatpak", "hidden"):
            with self.subTest(first=first), tempfile.TemporaryDirectory() as directory:
                home = Path(directory).resolve()
                record = home / "record.json"
                legacy_home = "10" if first == "flatpak" else "01"
                roots = {
                    "native": home / ".config/mozilla/firefox",
                    "flatpak": home / ".var/app/org.mozilla.firefox/.mozilla/firefox",
                }
                paths = {package: home / package for package in roots}
                for package, root in roots.items():
                    (root / "release").mkdir(parents=True)
                    (root / "profiles.ini").write_text(
                        f"[Profile0]\nName={package}\nPath=release\nIsRelative=1\nDefault=1\n"
                    )
                    paths[package].write_text(RECORDER)
                    paths[package].chmod(0o700)

                app_dirs = {package: home / "data" / package for package in (*roots, "hidden")}
                flatpak_args = [
                    "run", "--branch=stable", "--arch=x86_64",
                    "--command=firefox", "--file-forwarding", "org.mozilla.firefox",
                    "@@u", URI, "@@",
                ]
                for package, entry in (
                    ("native", f"Exec={paths['native']} %u\n"),
                    (
                        "flatpak",
                        f"Exec={paths['flatpak']} {' '.join(flatpak_args[:-2])} %u @@\n"
                        "X-Flatpak=org.mozilla.firefox\n",
                    ),
                    ("hidden", "Hidden=true\n"),
                ):
                    applications = app_dirs[package] / "applications"
                    applications.mkdir(parents=True)
                    (applications / DESKTOP).write_text(
                        f"[Desktop Entry]\nType=Application\nName=Firefox\n{entry}"
                    )
                output = subprocess.run(
                    [
                        sys.executable, "-I", "-B", "-c", RUN_HELPER, str(SOURCE),
                        str(paths["native"]), str(paths["flatpak"]), "open-firefox", DESKTOP, URI,
                    ],
                    capture_output=True,
                    text=True,
                    timeout=10,
                    env={
                        "HOME": str(home),
                        "PATH": "/usr/bin:/bin",
                        "XDG_DATA_HOME": str(app_dirs[first]),
                        "XDG_DATA_DIRS": ":".join(
                            str(app_dirs[package]) for package in roots if package != first
                        ),
                        "RECORD": str(record),
                        "MOZ_LEGACY_HOME": legacy_home,
                    },
                )
                if first == "hidden":
                    self.assertNotEqual(output.returncode, 0)
                    self.assertIn("missing or hidden", output.stderr)
                    self.assertEqual(output.stdout, "")
                    self.assertFalse(record.exists())
                    continue
                self.assertEqual(output.returncode, 0, output.stderr)
                self.assertEqual(
                    json.loads(output.stdout),
                    {"browser": "Firefox", "name": first, "path": str(roots[first] / "release")},
                )
                deadline = time.monotonic() + 5
                while not record.is_file() and time.monotonic() < deadline:
                    time.sleep(0.025)
                self.assertTrue(record.is_file(), "GIO never launched the URI recorder")
                self.assertEqual(
                    json.loads(record.read_text()),
                    {
                        "package": first,
                        "desktop": str(app_dirs[first] / "applications" / DESKTOP),
                        "arguments": flatpak_args if first == "flatpak" else [URI],
                        "legacy_home": legacy_home,
                    },
                )


if __name__ == "__main__":
    unittest.main()
