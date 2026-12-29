#!/bin/sh
# Keep all work inside this function so incomplete piped downloads do not install.
install_main() {
    set -eu
    if [ "$(id -u)" -eq 0 ]; then
        printf '%s\n' 'Run this installer as your regular user, not root.' >&2
        exit 1
    fi
    [ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || {
        printf '%s\n' 'Only x86_64 Linux is supported.' >&2; exit 1;
    }
    action=install
    archive=
    case "${1:-}" in
        --uninstall) action=uninstall; shift ;;
        --check-deps) action=check; shift ;;
        --archive) archive=${2:?Provide a local release tarball}; shift 2 ;;
        --help|-h)
            printf '%s\n' 'Usage: sh install.sh [--archive FILE | --check-deps | --uninstall | --help]' \
                'Without options, installs or updates the latest release in your home folder.' \
                '--check-deps reports missing dependencies without installing anything.' \
                'Local archives require FILE.sha256 alongside them. No library or account data is removed.'
            exit 0 ;;
    esac
    [ "$#" -eq 0 ] || { printf '%s\n' 'Unknown option. Use --help.' >&2; exit 1; }
    : "${HOME:?HOME must be set}"
    private_dir="$HOME/.local/share/yt-music-gpui"
    manager=unknown
    for candidate in pacman apt-get dnf zypper; do
        if command -v "$candidate" >/dev/null 2>&1; then manager=$candidate; break; fi
    done
    packages() {
        case "$manager" in
            pacman) set -- pacman -S --needed "$@" ;;
            apt-get) set -- apt-get install "$@" ;;
            dnf) set -- dnf install "$@" ;;
            zypper) set -- zypper install "$@" ;;
            *) printf 'Install these dependencies with your package manager: %s\n' "$*"; return 1 ;;
        esac
        printf '\nMissing dependencies. Exact command:\n  sudo %s\n' "$*"
        [ "$action" != check ] || return 1
        answer=n
        if [ -r /dev/tty ] && [ -w /dev/tty ]; then
            { printf 'Run it now? [y/N] ' > /dev/tty; read -r answer < /dev/tty; } 2>/dev/null || answer=n
        fi
        # Under curl | sh, stdin is the script; package managers prompt on the terminal.
        case "$answer" in y|Y|yes|YES) sudo "$@" < /dev/tty ;; *) return 1 ;; esac
    }
    if ! python3 -I -c 'import sys; sys.exit(sys.version_info < (3, 11))' 2>/dev/null; then
        case "$manager" in pacman) python_package=python ;; *) python_package=python3 ;; esac
        packages "$python_package" || exit 1
        python3 -I -c 'import sys; sys.exit(sys.version_info < (3, 11))' || {
            printf '%s\n' 'Python 3.11 or newer is required.' >&2; exit 1;
        }
    fi
    if [ "$action" != uninstall ]; then
    python3 -I - <<'PYGLIBC'
import ctypes
libc = ctypes.CDLL('libc.so.6')
libc.gnu_get_libc_version.restype = ctypes.c_char_p
version = libc.gnu_get_libc_version().decode()
if tuple(map(int, version.split('.'))) < (2, 39):
    raise SystemExit(f'glibc 2.39 or newer is required; found {version}. Build from source on older distributions.')
PYGLIBC
    fi
    umask 077
    work="$(mktemp -d)"
    trap 'rm -rf -- "$work"' EXIT
    trap 'exit 1' HUP INT TERM
    cat > "$work/helper.py" <<'PY'
from contextlib import ExitStack, contextmanager
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shlex
import shutil
import stat
import sys
import tarfile
import zipfile

home = Path(os.environ['HOME'])
data = Path(os.environ.get('XDG_DATA_HOME') or home / '.local/share')
private = home / '.local/share/yt-music-gpui'
licenses = ['LICENSE', 'LICENSE-APACHE', 'LICENSE-FEATHER', 'LICENSE-LUCIDE',
            'LICENSE-VIEWPORTER', 'NOTICE', 'OFL.txt']
targets = {
    'yt-music-gpui': home / '.local/bin/yt-music-gpui',
    'yt-music-gpui.desktop': data / 'applications/yt-music-gpui.desktop',
    'yt-music-gpui.svg': data / 'icons/hicolor/scalable/apps/yt-music-gpui.svg',
    **{name: data / 'licenses/yt-music-gpui' / name for name in licenses},
    'yt-dlp': private / 'yt-dlp', 'deno': private / 'deno',
}
manifest = private / 'install-manifest.json'

def digest(content):
    return hashlib.sha256(content).hexdigest()

def verify(path, checksum):
    if not re.fullmatch('[0-9a-f]{64}', checksum) or digest(Path(path).read_bytes()) != checksum:
        sys.exit(f'SHA-256 mismatch: {Path(path).name}')

# Anchor every write/unlink to a checked directory descriptor. O_NOFOLLOW rejects
# redirected parents, and the descriptor prevents later renames redirecting IO.
def directory(path, create=False):
    if not path.is_absolute() or '..' in path.parts:
        raise ValueError('Install directories must be absolute and contain no ..')
    fd = os.open('/', os.O_RDONLY | os.O_DIRECTORY)
    current = Path('/')
    try:
        for part in path.parts[1:]:
            current /= part
            if create:
                try:
                    os.mkdir(part, 0o755, dir_fd=fd)
                except FileExistsError:
                    pass
            try:
                child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            except NotADirectoryError:
                raise ValueError(f'Unsafe install directory: {current} is a link or a file. Replace it with a real directory.') from None
            os.close(fd)
            fd = child
            info = os.fstat(fd)
            if info.st_uid not in (0, os.geteuid()):
                raise ValueError(f'Unsafe install directory: {current} must be owned by you or root.')
            if info.st_mode & 0o022 and not (info.st_uid == 0 and info.st_mode & stat.S_ISVTX):
                if info.st_uid == 0:
                    raise ValueError(f'Other users can write to {current}. Ask the administrator to check its permissions.')
                raise ValueError(f'Other users can write to {current}. Run chmod go-w {shlex.quote(str(current))}')
        return fd
    except BaseException:
        os.close(fd)
        raise

@contextmanager
def open_installed(path, *, executable=False):
    parent = directory(path.parent)
    try:
        fd = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        with os.fdopen(fd, 'rb') as file:
            info = os.fstat(file.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o022:
                raise ValueError(f'Unsafe installed file: {path}')
            if executable and not info.st_mode & stat.S_IXUSR:
                raise ValueError(f'{path} is not executable. Run the installer to restore {path.name}.')
            yield file
    finally:
        os.close(parent)

def installed_hash(path):
    with open_installed(path) as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()

@contextmanager
def stage_file(path, content, mode):
    fd = directory(path.parent, create=True)
    name = '.yt-music-install-' + secrets.token_hex(12)
    try:
        out = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode, dir_fd=fd)
        with os.fdopen(out, 'wb') as file:
            file.write(content)
            os.fchmod(file.fileno(), mode)
            file.flush()
            os.fsync(file.fileno())
        yield fd, name
    finally:
        try:
            os.unlink(name, dir_fd=fd)
        except FileNotFoundError:
            pass
        os.close(fd)

def write_manifest(entries):
    with stage_file(manifest, json.dumps(entries).encode(), 0o600) as (fd, temp):
        os.replace(temp, manifest.name, src_dir_fd=fd, dst_dir_fd=fd)
        os.fsync(fd)

def install_player(extractor, app):
    tools, new_tool = extractor
    binaries, new_app = app
    # Keep the original inode so rollback needs no extra file data on a full disk.
    backup = '.yt-music-install-' + secrets.token_hex(12)
    try:
        os.link('yt-dlp', backup, src_dir_fd=tools, dst_dir_fd=tools, follow_symlinks=False)
    except FileNotFoundError:
        backup = None
    try:
        os.replace(new_tool, 'yt-dlp', src_dir_fd=tools, dst_dir_fd=tools)
    except OSError:
        if backup:
            os.unlink(backup, dir_fd=tools)
        raise
    try:
        os.fsync(tools)
        os.replace(new_app, 'yt-music-gpui', src_dir_fd=binaries, dst_dir_fd=binaries)
    except OSError:
        if backup:
            os.replace(backup, 'yt-dlp', src_dir_fd=tools, dst_dir_fd=tools)
        else:
            os.unlink('yt-dlp', dir_fd=tools)
        os.fsync(tools)
        raise
    # Both new files are visible even if syncing the app directory fails.
    if backup:
        os.unlink(backup, dir_fd=tools)
    os.fsync(binaries)

def load_manifest():
    try:
        with open_installed(manifest) as file:
            saved = json.load(file)
    except FileNotFoundError:
        return {}
    if not isinstance(saved, dict) or not saved.keys() <= targets.keys() or any(
        not isinstance(value, dict) or set(value) - {'previous_sha256'} != {'path', 'sha256'}
        or value['path'] != str(targets[key])
        or not re.fullmatch('[0-9a-f]{64}', value['sha256'])
        or ('previous_sha256' in value and not re.fullmatch('[0-9a-f]{64}', value['previous_sha256']))
        for key, value in saved.items()
    ):
        raise ValueError('Invalid install manifest, or XDG_DATA_HOME changed since installation')
    return saved

try:
    action, *args = sys.argv[1:]
    if action == 'unpack':
        archive, sums, stage = map(Path, args)
        lines = [line.split() for line in sums.read_text().splitlines()]
        checksums = [line[0] for line in lines if len(line) == 2 and line[1] == archive.name]
        if len(checksums) != 1:
            raise ValueError('Expected exactly one checksum for the release tarball')
        verify(archive, checksums[0])
        expected = {'yt-music-gpui', 'yt-music-gpui.desktop', 'yt-music-gpui.svg',
                    'runtime-pins.json', *licenses}
        with tarfile.open(archive, 'r:gz') as tar:
            entries = tar.getmembers()
            if (len(entries) != len(expected) or {e.name for e in entries} != expected
                    or any(not e.isfile() or e.size > 200_000_000 for e in entries)
                    or sum(e.size for e in entries) > 250_000_000):
                raise ValueError('Unsafe release archive: expected regular files only, without paths or links')
            stage.mkdir()
            for entry in entries:
                with tar.extractfile(entry) as source, (stage / entry.name).open('xb') as output:
                    shutil.copyfileobj(source, output)
        pins = json.loads((stage / 'runtime-pins.json').read_text())
        if set(pins) != {'ytdlp_version', 'ytdlp_sha256', 'deno_version', 'deno_sha256', 'deno_size'}:
            raise ValueError('Invalid runtime pins')
        for key in ['ytdlp_version', 'deno_version']:
            if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', pins[key]):
                raise ValueError('Invalid runtime version')
        for key in ['ytdlp_sha256', 'deno_sha256']:
            if not re.fullmatch('[0-9a-f]{64}', pins[key]):
                raise ValueError('Invalid runtime checksum')
        if not isinstance(pins['deno_size'], int) or not 0 < pins['deno_size'] < 100_000_000:
            raise ValueError('Invalid Deno download size')
        print('\n'.join(str(pins[key]) for key in ['ytdlp_version', 'ytdlp_sha256', 'deno_version', 'deno_sha256', 'deno_size']))
    elif action == 'verify':
        path, checksum, sums, name = args
        verify(path, checksum)
        if sums != '-':
            matches = [line.split() for line in Path(sums).read_text().splitlines()
                       if len(line.split()) == 2 and line.split()[1] == name]
            if matches != [[checksum, name]]:
                raise ValueError('Upstream checksum differs from the reviewed pin')
    elif action == 'reuse-ytdlp':
        checksum, output = args
        try:
            with open_installed(targets['yt-dlp']) as file:
                installed = file.read()
        except (OSError, ValueError):
            sys.exit(1)
        if digest(installed) != checksum:
            sys.exit(1)
        Path(output).write_bytes(installed)
    elif action == 'deno':
        archive, output = map(Path, args)
        with zipfile.ZipFile(archive) as z:
            entries = z.infolist()
            if (len(entries) != 1 or entries[0].filename != 'deno'
                    or stat.S_ISLNK(entries[0].external_attr >> 16)
                    or entries[0].file_size > 200_000_000):
                raise ValueError('Unsafe Deno archive')
            with z.open(entries[0]) as source, output.open('xb') as dest:
                shutil.copyfileobj(source, dest)
    elif action == 'runtime':
        zipapp = Path(args[0])
        checking = zipapp == targets['yt-dlp']
        if checking:
            # Import nothing from the installed copy until it passes the same
            # ownership checks as the app; then import a private copy of it.
            copy = Path(__file__).parent / 'installed-yt-dlp'
            try:
                with open_installed(zipapp, executable=True) as file:
                    contents = file.read()
            except FileNotFoundError:
                sys.exit(f'Missing {zipapp}. Run the installer to restore yt-dlp.')
            copy.write_bytes(contents)
            zipapp = copy
        sys.path.insert(0, str(zipapp))
        try:
            from yt_dlp.utils._jsruntime import DenoJsRuntime
        except ImportError as error:
            if checking:
                sys.exit(f'Could not load yt-dlp ({error}). Run the installer to restore it.')
            raise
        # Only Deno sandboxes YouTube's player code as yt-dlp runs it; Bun, Node
        # and QuickJS can reach files, processes or the network.
        # The player prefers a trusted private executable even if it no longer works.
        try:
            with open_installed(private / 'deno', executable=True):
                deno = str(private / 'deno')
        except (OSError, ValueError):
            deno = None
        info = DenoJsRuntime(deno).info
        wanted = args[1] if len(args) > 1 else ''
        if deno and wanted and (not info or info.version != wanted):
            print("The private Deno runtime needs this release's pinned update.")
            sys.exit(1)
        if not info or not info.supported:
            if checking:
                if deno:
                    sys.exit(f'Cannot use {deno}. Run the installer to restore Deno.')
                sys.exit('No supported Deno runtime found. Run the installer to add one.')
            sys.exit(1)
        print(f'Using {info.name} {info.version}')
    elif action == 'libraries':
        for name in ['mpv.so.2', 'EGL.so.1', 'GLESv2.so.2', 'X11.so.6', 'Xext.so.6',
                     'wayland-client.so.0', 'wayland-egl.so.1', 'xcb.so.1',
                     'xkbcommon.so.0', 'xkbcommon-x11.so.0', 'fontconfig.so.1', 'freetype.so.6', 'vulkan.so.1']:
            try:
                ctypes.CDLL('lib' + name)
            except OSError:
                print(name.split('.')[0])
    elif action == 'install':
        stage, ytdlp, deno = map(Path, args)
        saved = load_manifest()
        sources = {'deno': deno} if deno.is_file() else {}
        sources |= {name: stage / name for name in targets if name not in ('yt-music-gpui', 'yt-dlp', 'deno')}
        sources |= {'yt-dlp': ytdlp, 'yt-music-gpui': stage / 'yt-music-gpui'}
        # Refuse to take ownership of existing files installed by another method.
        for name in sources:
            dest = targets[name]
            if os.path.lexists(dest) and name not in saved:
                raise ValueError(f'Existing file is not in the install manifest: {dest}')
            fd = directory(dest.parent, create=True)
            os.close(fd)
        with ExitStack() as files:
            staged = {}
            for name, source in sources.items():
                content = source.read_bytes()
                if name == 'yt-music-gpui.desktop':
                    executable = str(targets['yt-music-gpui']).replace('%', '%%')
                    for character in ['\\', '"', '`', '$']:
                        executable = executable.replace(character, '\\' + character)
                    # Desktop entries unescape the value before parsing the command.
                    executable = executable.replace('\\', '\\\\')
                    # GIO checks the first word before expanding literal percent escapes.
                    command = r'/bin/sh -c "exec \\"\\$1\\"" sh'
                    content = content.replace(b'Exec=yt-music-gpui\n', f'Exec={command} "{executable}"\n'.encode())
                mode = 0o755 if name in ('yt-music-gpui', 'yt-dlp', 'deno') else 0o644
                dest = targets[name]
                previous = saved.get(name)
                entry = {'path': str(dest), 'sha256': digest(content)}
                if previous:
                    checksum = previous['sha256']
                    if 'previous_sha256' in previous:
                        # A retry can start after either side of the replacement.
                        try:
                            installed = installed_hash(dest)
                        except (OSError, ValueError):
                            installed = None
                        checksum = installed if installed in (checksum, previous['previous_sha256']) else None
                    if checksum and checksum != entry['sha256']:
                        entry['previous_sha256'] = checksum
                saved[name] = entry
                staged[name] = files.enter_context(stage_file(dest, content, mode))
                del content

            # A retry or uninstall can see either version until the renames are durable.
            write_manifest(saved)
            extractor = staged.pop('yt-dlp')
            app = staged.pop('yt-music-gpui')
            for name, (fd, temp) in staged.items():
                os.replace(temp, targets[name].name, src_dir_fd=fd, dst_dir_fd=fd)
                os.fsync(fd)
            install_player(extractor, app)
            if any('previous_sha256' in saved[name] for name in sources):
                for name in sources:
                    saved[name].pop('previous_sha256', None)
                write_manifest(saved)
    elif action == 'uninstall':
        saved = load_manifest()
        kept = {}
        for name, entry in saved.items():
            dest = targets[name]
            try:
                fd = directory(dest.parent)
                try:
                    try:
                        installed = installed_hash(dest)
                    except FileNotFoundError:
                        raise
                    except (OSError, ValueError):
                        # Such as a link or a file others can write.
                        installed = None
                    if installed is None or installed not in (entry['sha256'], entry.get('previous_sha256')):
                        print(f'Keeping modified file: {dest}')
                        kept[name] = entry
                        continue
                    os.unlink(dest.name, dir_fd=fd)
                finally:
                    os.close(fd)
            except FileNotFoundError:
                pass
        if saved:
            # The app's own link to the yt-dlp it last started with.
            try:
                fd = directory(private)
                try:
                    os.unlink('.yt-dlp-running', dir_fd=fd)
                finally:
                    os.close(fd)
            except FileNotFoundError:
                pass
        if kept:
            write_manifest(kept)
        elif saved:
            fd = directory(manifest.parent)
            try:
                os.unlink(manifest.name, dir_fd=fd)
            finally:
                os.close(fd)
    else:
        raise ValueError('Unknown installer operation')
except (OSError, ValueError, KeyError, tarfile.TarError, zipfile.BadZipFile) as error:
    sys.exit(str(error))
PY
    # A system yt-dlp must not mask a broken private copy.
    helper() { python3 -I -S -B "$work/helper.py" "$@"; }
    if [ "$action" = uninstall ]; then
        helper uninstall
        printf '%s\n' 'Uninstalled. Library, settings and saved account were kept.'
        exit 0
    fi
    require_curl() { command -v curl >/dev/null 2>&1 || packages curl; }
    download() {
        require_curl && curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 --retry 3 --retry-all-errors -fsSL "$1" -o "$2"
    }
    if [ "$action" = install ]; then
        if [ -n "$archive" ]; then
            # Inputs live apart from the installer's own files, so a local archive
            # named like one of them cannot replace it before verification.
            mkdir -m 700 "$work/input"
            input="$work/input/$(basename -- "$archive")"
            cp -- "$archive" "$input"
            cp -- "$archive.sha256" "$work/archive.sha256"
            archive="$input"
        else
            # Resolve latest once, so a release published mid-install cannot mix assets.
            require_curl || exit 1
            effective="$(curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 --retry 3 --retry-all-errors -fsSL -o /dev/null -w '%{url_effective}' \
                https://github.com/AksharP5/yt-music-gpui/releases/latest)"
            tag="${effective##*/}"
            version="${tag#v}"
            case "$version" in ''|*[!0-9.]*) printf '%s\n' 'Invalid latest release version.' >&2; exit 1 ;; esac
            name="yt-music-gpui-$version-x86_64-linux.tar.gz"
            url="https://github.com/AksharP5/yt-music-gpui/releases/download/$tag"
            archive="$work/$name"
            download "$url/$name" "$archive"
            download "$url/$name.sha256" "$work/archive.sha256"
        fi
        helper unpack "$archive" "$work/archive.sha256" "$work/stage" > "$work/pins"
        { read -r ytdlp_version; read -r ytdlp_hash; read -r deno_version; read -r deno_hash; read -r deno_size; } < "$work/pins"
        if ! helper reuse-ytdlp "$ytdlp_hash" "$work/yt-dlp"; then
            download "https://github.com/yt-dlp/yt-dlp/releases/download/$ytdlp_version/yt-dlp" "$work/yt-dlp"
            download "https://github.com/yt-dlp/yt-dlp/releases/download/$ytdlp_version/SHA2-256SUMS" "$work/ytdlp-sums"
            helper verify "$work/yt-dlp" "$ytdlp_hash" "$work/ytdlp-sums" yt-dlp
        fi
        runtime_zip="$work/yt-dlp"
    else
        runtime_zip="$private_dir/yt-dlp"
    fi
    has_gio() {
        /usr/bin/python3 -I -B -c 'import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio
if not hasattr(Gio, "DesktopAppInfo"):
    gi.require_version("GioUnix", "2.0")
    from gi.repository.GioUnix import DesktopAppInfo' 2>/dev/null
    }
    helper libraries > "$work/missing"
    for tool in xdg-open secret-tool; do
        command -v "$tool" >/dev/null 2>&1 || printf '%s\n' "$tool" >> "$work/missing"
    done
    has_gio || printf '%s\n' gio >> "$work/missing"
    set --
    while IFS= read -r dep; do
        case "$manager:$dep" in
            pacman:mpv) pkg=mpv ;; apt-get:mpv|zypper:mpv) pkg=libmpv2 ;; dnf:mpv) pkg=mpv-libs ;;
            pacman:EGL|pacman:GLESv2|zypper:EGL|zypper:GLESv2) pkg=libglvnd ;;
            dnf:EGL) pkg=libglvnd-egl ;; dnf:GLESv2) pkg=libglvnd-gles ;; apt-get:EGL) pkg=libegl1 ;;
            apt-get:GLESv2) pkg=libgles2 ;;
            pacman:X11) pkg=libx11 ;; apt-get:X11) pkg=libx11-6 ;; dnf:X11) pkg=libX11 ;; zypper:X11) pkg=libX11-6 ;;
            pacman:Xext) pkg=libxext ;; apt-get:Xext) pkg=libxext6 ;; dnf:Xext) pkg=libXext ;; zypper:Xext) pkg=libXext6 ;;
            pacman:wayland-*) pkg=wayland ;;
            dnf:wayland-client) pkg=libwayland-client ;; dnf:wayland-egl) pkg=libwayland-egl ;;
            apt-get:wayland-client|zypper:wayland-client) pkg=libwayland-client0 ;; apt-get:wayland-egl|zypper:wayland-egl) pkg=libwayland-egl1 ;;
            pacman:xcb|dnf:xcb) pkg=libxcb ;; apt-get:xcb|zypper:xcb) pkg=libxcb1 ;;
            pacman:xkbcommon|dnf:xkbcommon) pkg=libxkbcommon ;; apt-get:xkbcommon|zypper:xkbcommon) pkg=libxkbcommon0 ;;
            pacman:xkbcommon-x11|dnf:xkbcommon-x11) pkg=libxkbcommon-x11 ;;
            apt-get:xkbcommon-x11|zypper:xkbcommon-x11) pkg=libxkbcommon-x11-0 ;;
            pacman:fontconfig|dnf:fontconfig|zypper:fontconfig) pkg=fontconfig ;; apt-get:fontconfig) pkg=libfontconfig1 ;;
            pacman:freetype|zypper:freetype) pkg=freetype2 ;; apt-get:freetype) pkg=libfreetype6 ;; dnf:freetype) pkg=freetype ;;
            pacman:vulkan) pkg=vulkan-icd-loader ;; apt-get:vulkan|zypper:vulkan) pkg=libvulkan1 ;; dnf:vulkan) pkg=vulkan-loader ;;
            *:xdg-open) pkg=xdg-utils ;;
            pacman:secret-tool) pkg=libsecret ;; apt-get:secret-tool) pkg=libsecret-tools ;; dnf:secret-tool) pkg=libsecret ;; zypper:secret-tool) pkg=secret-tool ;;
            apt-get:gio) set -- "$@" python3-gi gir1.2-glib-2.0; continue ;;
            dnf:gio) set -- "$@" python3-gobject-base glib2; continue ;;
            zypper:gio) set -- "$@" python3-gobject typelib-1_0-Gio-2_0; continue ;;
            pacman:gio) set -- "$@" python-gobject glib2; continue ;;
            *:gio) printf '%s\n' 'Install PyGObject and the GIO introspection packages for /usr/bin/python3.' >&2; exit 1 ;;
            *) printf 'Missing runtime library: %s\n' "$dep" >&2; exit 1 ;;
        esac
        case " $* " in *" $pkg "*) ;; *) set -- "$@" "$pkg" ;; esac
    done < "$work/missing"
    if [ "$#" -gt 0 ]; then
        packages "$@" || exit 1
        helper libraries > "$work/missing"
        [ ! -s "$work/missing" ] && command -v xdg-open >/dev/null && command -v secret-tool >/dev/null && has_gio || exit 1
    fi
    if ! helper runtime "$runtime_zip" "${deno_version:-}"; then
        [ "$action" != check ] || exit 1
        printf 'Installing private Deno %s (%s bytes download).\n' "$deno_version" "$deno_size"
        download "https://github.com/denoland/deno/releases/download/v$deno_version/deno-x86_64-unknown-linux-gnu.zip" "$work/deno.zip"
        helper verify "$work/deno.zip" "$deno_hash" - deno
        helper deno "$work/deno.zip" "$work/deno"
    fi
    if [ "$action" = check ]; then printf '%s\n' 'Runtime dependencies found.'; exit 0; fi
    helper install "$work/stage" "$work/yt-dlp" "$work/deno"
    if ! ldd "$HOME/.local/bin/yt-music-gpui" > "$work/ldd" 2>&1; then
        cat "$work/ldd" >&2
        exit 1
    fi
    if grep -q 'not found' "$work/ldd"; then cat "$work/ldd" >&2; exit 1; fi
    "$HOME/.local/bin/yt-music-gpui" --version
    printf '%s\n' 'YouTube Music is installed. Launch it from your app launcher.'
    case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) printf 'For terminal use, add %s/.local/bin to PATH.\n' "$HOME" ;; esac
}
(install_main "$@")
