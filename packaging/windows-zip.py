#!/usr/bin/env python3
"""Builds the portable Windows x86-64 .zip and .sha256 from a release build.

    cargo build --release --locked --bin yt-music-gpui
    python packaging/windows-zip.py [dist]

Bundles yt-music-gpui.exe next to the exact pinned LGPL libmpv-2.dll from
.github/actions/setup/action.yml, along with the project and third-party
licenses. `helpers` holds the reviewed yt-dlp zipapp, Deno, a Python to run
yt-dlp with and the root certificates Python and libmpv need. Fails if a download
does not match its pinned SHA-256 or if libmpv-2.dll was not built as LGPL.
release-files.json lists every other file for the in-app updater, which refuses
an archive that differs from it (src/updates/windows.rs).
Downloads are kept in target/windows-downloads.
"""

import argparse
import ast
import hashlib
import json
import os
import re
import shutil
import sys
import tomllib
import urllib.request
import zipfile
from pathlib import Path

LIBMPV_URL_TEMPLATE = (
    "https://github.com/mpv-player/mpv/releases/download/{version}/"
    "libmpv-{version}-x86_64-w64-mingw32-lgpl.zip"
)
LIBMPV_SOURCE_TEMPLATE = (
    "https://github.com/mpv-player/mpv/archive/refs/tags/{version}.tar.gz"
)
# python.org's embeddable CPython for x86-64.
PYTHON_VERSION = "3.14.11"
PYTHON_URL = (
    f"https://www.python.org/ftp/python/{PYTHON_VERSION}/python-{PYTHON_VERSION}-embed-amd64.zip"
)
PYTHON_SHA256 = "52b9775fe08eb7344068fb2ea161482cd78fdccbbe921603271cd60aaaec5964"
# Mozilla's root certificates as a PEM file. A new PC's certificate store lacks YouTube's.
CACERT_URL = "https://curl.se/ca/cacert-2026-12-03.pem"
CACERT_SHA256 = "e356a5219f234da64b8589947e3a6f1ed9fc0906358c8d354d804bf3c0ff2f12"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as file:
        for chunk in iter(lambda: file.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def pinned_libmpv(root: Path) -> tuple[str, str]:
    action = root / ".github/actions/setup/action.yml"
    text = action.read_text(encoding="utf-8")
    match = re.search(
        r"name:\s*Install libmpv\b.*?VERSION:\s*(v[0-9.]+)\s+SHA256:\s*([0-9a-f]{64})",
        text,
        re.DOTALL,
    )
    if not match:
        sys.exit(f"Could not find the pinned Windows libmpv VERSION and SHA256 in {action}")
    return match.group(1), match.group(2)


def helper_pins(root: Path) -> dict[str, str]:
    """The yt-dlp and Deno pins every platform shares."""
    source = ast.parse((root / "src/ytdlp_account.py").read_text(encoding="utf-8"))
    return {
        node.targets[0].id: ast.literal_eval(node.value)
        for node in source.body
        if isinstance(node, ast.Assign) and isinstance(node.value, ast.Constant)
    }


def download(root: Path, url: str, expected_sha256: str) -> Path:
    cached = root / "target/windows-downloads" / expected_sha256
    if cached.is_file() and sha256_file(cached) == expected_sha256:
        return cached
    cached.parent.mkdir(parents=True, exist_ok=True)
    with urllib.request.urlopen(url) as response:
        data = response.read()
    actual = hashlib.sha256(data).hexdigest()
    if actual != expected_sha256:
        sys.exit(f"{url} has SHA-256 {actual}, expected {expected_sha256}")
    cached.write_bytes(data)
    return cached


def resolve_libmpv_zip(
    root: Path, version: str, expected_sha256: str, explicit: Path | None
) -> Path:
    if explicit is not None:
        if not explicit.is_file():
            sys.exit(f"libmpv archive not found: {explicit}")
        actual = sha256_file(explicit)
        if actual != expected_sha256:
            sys.exit(f"{explicit} has SHA-256 {actual}, expected {expected_sha256}")
        return explicit

    if runner_temp := os.environ.get("RUNNER_TEMP"):
        candidate = Path(runner_temp) / f"libmpv-{version}-x86_64-w64-mingw32-lgpl.zip"
        if candidate.is_file() and sha256_file(candidate) == expected_sha256:
            return candidate
    return download(root, LIBMPV_URL_TEMPLATE.format(version=version), expected_sha256)


def stage_helpers(root: Path, helpers: Path) -> str:
    """Fills `helpers` and returns its part of LIBRARIES.txt."""
    pins = helper_pins(root)
    ytdlp_url = (
        f"https://github.com/yt-dlp/yt-dlp/releases/download/{pins['REVIEWED_VERSION']}/yt-dlp"
    )
    deno_url = (
        f"https://github.com/denoland/deno/releases/download/v{pins['DENO_VERSION']}/"
        "deno-x86_64-pc-windows-msvc.zip"
    )
    helpers.mkdir()
    shutil.copyfile(download(root, ytdlp_url, pins["REVIEWED_SHA256"]), helpers / "yt-dlp")
    with zipfile.ZipFile(download(root, deno_url, pins["DENO_WINDOWS_SHA256"])) as archive:
        if archive.namelist() != ["deno.exe"]:
            sys.exit("The Deno archive must hold only deno.exe")
        archive.extract("deno.exe", helpers)
    with zipfile.ZipFile(download(root, PYTHON_URL, PYTHON_SHA256)) as archive:
        archive.extractall(helpers / "python")
    shutil.copyfile(download(root, CACERT_URL, CACERT_SHA256), helpers / "cacert.pem")
    return (
        "\n"
        "The helpers folder holds these programs and certificates, unmodified:\n"
        "\n"
        f"yt-dlp {pins['REVIEWED_VERSION']}: LICENSE-YT-DLP\n"
        f"  {ytdlp_url}\n"
        f"  SHA-256: {pins['REVIEWED_SHA256']}\n"
        f"Deno {pins['DENO_VERSION']}: LICENSE-DENO, LICENSE-V8 and NOTICE-DENO\n"
        f"  {deno_url}\n"
        f"  SHA-256: {pins['DENO_WINDOWS_SHA256']}\n"
        f"Python {PYTHON_VERSION}: LICENSE-PYTHON\n"
        f"  {PYTHON_URL}\n"
        f"  SHA-256: {PYTHON_SHA256}\n"
        "Mozilla's root certificates: MPL-2.0, https://mozilla.org/MPL/2.0/\n"
        f"  {CACERT_URL}\n"
        f"  SHA-256: {CACERT_SHA256}\n"
    )


def verify_lgpl(dll_bytes: bytes) -> None:
    licenses = dict(re.findall(rb"(lib[a-z]+) license: ([^\0]+)\0", dll_bytes))
    configuration = re.search(rb"Configuration: ([^\0]+)\0", dll_bytes)
    for library, license_text in sorted(licenses.items()):
        print(f"{library.decode()}: {license_text.decode()}")
    print(f"mpv: {configuration[1].decode() if configuration else 'no configuration'}")
    if (
        not {b"libavcodec", b"libavformat", b"libavutil"} <= licenses.keys()
        or not all(text.startswith(b"LGPL version ") for text in licenses.values())
        or not configuration
        or b"-Dgpl=false" not in configuration[1].split()
    ):
        sys.exit(
            "libmpv-2.dll must be LGPL: FFmpeg without GPL parts and mpv with -Dgpl=false"
        )


def libraries_notice(version: str, archive_sha256: str, dll_sha256: str) -> str:
    url = LIBMPV_URL_TEMPLATE.format(version=version)
    source = LIBMPV_SOURCE_TEMPLATE.format(version=version)
    return (
        "libmpv-2.dll is mpv's official LGPL Windows x86-64 build, loaded at run time\n"
        "next to yt-music-gpui.exe. Its license text is included in LICENSE-LIBMPV.LGPL.\n"
        "\n"
        f"mpv {version}: LGPL-2.1-or-later (bundled with LGPL FFmpeg)\n"
        f"  Binary archive: {url}\n"
        f"  Archive SHA-256: {archive_sha256}\n"
        f"  libmpv-2.dll SHA-256: {dll_sha256}\n"
        f"  Source: {source}\n"
    )


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description="Package the portable Windows x86-64 release zip.")
    parser.add_argument("dist", nargs="?", default="dist", help="Output directory (default: dist)")
    parser.add_argument(
        "--exe",
        type=Path,
        default=root / "target/release/yt-music-gpui.exe",
        help="Path to the release yt-music-gpui.exe binary",
    )
    parser.add_argument(
        "--libmpv-zip",
        type=Path,
        default=None,
        help="Optional local copy of the pinned LGPL libmpv zip archive",
    )
    args = parser.parse_args()

    dist = Path(args.dist).resolve()
    exe = args.exe.resolve()
    if not exe.is_file():
        sys.exit(f"Release binary not found: {exe}")

    version = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    mpv_version, mpv_sha256 = pinned_libmpv(root)
    libmpv_zip = resolve_libmpv_zip(root, mpv_version, mpv_sha256, args.libmpv_zip)

    with zipfile.ZipFile(libmpv_zip) as archive:
        names = set(archive.namelist())
        for required in ("libmpv-2.dll", "LICENSE.LGPL"):
            if required not in names:
                sys.exit(f"{libmpv_zip} is missing {required}")
        dll_bytes = archive.read("libmpv-2.dll")
        lgpl_bytes = archive.read("LICENSE.LGPL")

    verify_lgpl(dll_bytes)
    dll_sha256 = hashlib.sha256(dll_bytes).hexdigest()

    stage = dist / "windows-stage"
    shutil.rmtree(stage, ignore_errors=True)
    stage.mkdir(parents=True)

    shutil.copy2(exe, stage / "yt-music-gpui.exe")
    (stage / "libmpv-2.dll").write_bytes(dll_bytes)
    (stage / "LICENSE-LIBMPV.LGPL").write_bytes(lgpl_bytes)
    helpers_notice = stage_helpers(root, stage / "helpers")
    (stage / "LIBRARIES.txt").write_text(
        libraries_notice(mpv_version, mpv_sha256, dll_sha256) + helpers_notice,
        encoding="utf-8",
    )
    for notice in [*sorted(root.glob("LICENSE*")), root / "NOTICE", root / "assets/fonts/OFL.txt"]:
        shutil.copy2(notice, stage / notice.name)
    for notice in ["LICENSE-DENO", "LICENSE-V8", "NOTICE-DENO", "LICENSE-YT-DLP"]:
        shutil.copy2(root / "packaging" / notice, stage / notice)
    shutil.copy2(stage / "helpers/python/LICENSE.txt", stage / "LICENSE-PYTHON")

    hashes = {
        path.relative_to(stage).as_posix(): sha256_file(path)
        for path in stage.rglob("*")
        if path.is_file()
    }
    (stage / "release-files.json").write_text(
        json.dumps({"files": hashes}, indent=1, sort_keys=True) + "\n", encoding="utf-8"
    )

    zip_name = f"yt-music-gpui-{version}-x86_64-windows.zip"
    zip_path = dist / zip_name
    zip_path.unlink(missing_ok=True)
    with zipfile.ZipFile(zip_path, "w") as out:
        files = {
            path.relative_to(stage).as_posix(): path for path in stage.rglob("*") if path.is_file()
        }
        for name, path in sorted(files.items()):
            # A fixed date and origin, so the same inputs give the same archive.
            entry = zipfile.ZipInfo(name)
            entry.create_system = 0
            out.writestr(entry, path.read_bytes(), zipfile.ZIP_DEFLATED, compresslevel=9)

    digest = sha256_file(zip_path)
    (dist / f"{zip_name}.sha256").write_text(f"{digest}  {zip_name}\n", encoding="utf-8")
    shutil.rmtree(stage)
    print(f"{zip_path}: {zip_path.stat().st_size} bytes, sha256 {digest}")


if __name__ == "__main__":
    main()
