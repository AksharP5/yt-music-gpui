//! Verified self-updater for the portable Windows folder.
//!
//! Downloads the release archive, verifies its SHA-256 digest and build
//! provenance like the other updaters, and unpacks it into a
//! folder beside the running files. The files are swapped in as the app quits,
//! or at the next start if it never got to.
//!
//! Windows refuses to overwrite a running program or loaded library, but it can
//! replace one that still has another name. So each installed file first gets a
//! second name (a hard link) in the update's `old` folder, then the new file
//! replaces it in one rename. No step leaves the folder without its executable,
//! and the executable goes last: whichever version starts next knows whether to
//! finish the swap or to clean up after it.

use super::Version;
use super::release::{
    self, ReleaseSource, SUBPROCESS_TIMEOUT, is_sha256_hex, run_command_with_timeout,
    verify_provenance_native,
};
use crate::os::app_exe;
use anyhow::{Context, Result, anyhow, bail, ensure};
use flate2::read::DeflateDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    thread,
    time::Duration,
};

const MAX_ZIP_DOWNLOAD_BYTES: usize = 250_000_000;
const MAX_UNPACKED_BYTES: u64 = 600_000_000;
const MAX_FILES: usize = 1_000;
const MAX_LIST_BYTES: u64 = 1_000_000;

const EXE: &str = "yt-music-gpui.exe";
const LIBMPV: &str = "libmpv-2.dll";
/// Every other file in the archive with its SHA-256, written by packaging/windows-zip.py.
const FILE_LIST: &str = "release-files.json";

/// An update folder is named this and its version. It holds the new files in `new`, the
/// replaced ones in `old`, and `files.json`, a copy of the new release's file list, until
/// the update is in.
const UPDATE_PREFIX: &str = ".yt-music-update-";
const PARTIAL_PREFIX: &str = ".yt-music-update-partial-";
const NEW: &str = "new";
const OLD: &str = "old";
const PENDING: &str = "files.json";

static STAGED: Mutex<Option<PathBuf>> = Mutex::new(None);
static UNFINISHED: Mutex<Option<Version>> = Mutex::new(None);

/// SHA-256 by file name, relative to the app's folder with `/` between parts.
#[derive(Deserialize)]
struct FileList {
    files: BTreeMap<String, String>,
}

impl FileList {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let list: Self = serde_json::from_slice(bytes).context("Invalid release file list")?;
        for (name, sha256) in &list.files {
            ensure!(
                is_safe_name(name) && is_sha256_hex(sha256),
                "Unsafe entry in the release file list: {name}"
            );
        }
        ensure!(
            list.files.contains_key(EXE)
                && list.files.contains_key(LIBMPV)
                && !list.files.contains_key(FILE_LIST),
            "Incomplete release file list"
        );
        Ok(list)
    }

    fn read_hashed(path: &Path) -> Result<(Self, String)> {
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_LIST_BYTES)
            .read_to_end(&mut bytes)?;
        let sha256 = release::sha256_hex(&bytes);
        Ok((Self::parse(&bytes)?, sha256))
    }

    fn read(path: &Path) -> Result<Self> {
        Self::read_hashed(path).map(|(list, _)| list)
    }
}

/// Plain ASCII names below the app's folder that Windows can't read as anything else: no
/// `..`, drive, stream (`a:b`), short name (`A~1`), trailing dot or device name.
fn is_safe_name(name: &str) -> bool {
    name.len() <= 150
        && name.split('/').all(|part| {
            let stem = part.split('.').next().unwrap_or_default();
            let device = ["con", "prn", "aux", "nul"]
                .iter()
                .any(|device| stem.eq_ignore_ascii_case(device))
                || (stem.len() == 4
                    && ["com", "lpt"].iter().any(|port| {
                        stem.get(..3)
                            .is_some_and(|start| start.eq_ignore_ascii_case(port))
                    }));
            !part.is_empty()
                && !part.ends_with('.')
                && !device
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
}

pub fn install_release(version: Version) -> Result<()> {
    let folder = check_can_install()?;
    let source = ReleaseSource {
        client: release::download_client()?,
        api_base: release::GITHUB_API_BASE,
        download_base: release::GITHUB_RELEASE_DOWNLOAD_BASE,
        enforce_allowlist: true,
        verify_provenance: &verify_provenance_native,
    };
    let staged = stage_release(&folder, version, &source)?;
    *STAGED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(staged);
    Ok(())
}

/// Says why this folder can't install updates in-app, so the app offers the release page instead.
pub fn install_blocker() -> Option<String> {
    check_can_install().err().map(|failure| failure.to_string())
}

/// The folder `exe` runs from, if it is laid out like the release archive.
pub fn release_folder(exe: &Path) -> Option<PathBuf> {
    let folder = app_folder(exe)?;
    (FileList::read(&folder.join(FILE_LIST)).is_ok() && folder.join(LIBMPV).is_file())
        .then_some(folder)
}

fn app_folder(exe: &Path) -> Option<PathBuf> {
    let named = exe.file_name()?.eq_ignore_ascii_case(EXE);
    (named && exe.is_absolute())
        .then(|| exe.parent())
        .flatten()
        .map(Path::to_path_buf)
}

fn check_can_install() -> Result<PathBuf> {
    let exe = app_exe()?;
    let folder = release_folder(&exe).context(
        "YouTube Music isn't running from its release folder. Update from the release page.",
    )?;
    check_can_replace(&folder, &exe).map_err(anyhow::Error::msg)?;
    Ok(folder)
}

/// Tries the swap's own steps on a second name of the running executable.
fn check_can_replace(folder: &Path, exe: &Path) -> std::result::Result<(), String> {
    let probe = tempfile::Builder::new()
        .prefix(PARTIAL_PREFIX)
        .tempdir_in(folder)
        .map_err(|_| {
            format!(
                "Your account can't change files in {}. Move the folder somewhere you can, or update from the release page.",
                folder.display()
            )
        })?;
    let running = probe.path().join(EXE);
    let new = probe.path().join("new.exe");
    fs::hard_link(exe, &running)
        .and_then(|()| fs::write(&new, []))
        .and_then(|()| fs::rename(&new, &running))
        .map_err(|_| {
            format!(
                "The disk holding {} can't replace a running app. Update from the release page.",
                folder.display()
            )
        })
}

/// Returns the update folder holding the verified new release.
fn stage_release(folder: &Path, version: Version, source: &ReleaseSource<'_>) -> Result<PathBuf> {
    let work = tempfile::Builder::new()
        .prefix(PARTIAL_PREFIX)
        .tempdir_in(folder)
        .context("Could not make room for the new version beside the app")?;
    let name = format!("yt-music-gpui-{version}-x86_64-windows.zip");
    let archive = source.download_verified(work.path(), version, &name, MAX_ZIP_DOWNLOAD_BYTES)?;
    fs::remove_file(work.path().join(&name))?;
    unpack(&archive, work.path())?;
    check_version(&work.path().join(NEW).join(EXE), version)?;
    let staged = folder.join(format!("{UPDATE_PREFIX}{version}"));
    if staged.try_exists()? {
        if let Ok(earlier) = Swap::open(&staged, folder) {
            earlier.roll_back()?;
        }
        fs::remove_dir_all(&staged).context("Could not remove an earlier copy of this update")?;
    }
    // Only a complete update gets the name the swap looks for.
    retry(|| fs::rename(work.path(), &staged)).context("Could not finish unpacking the update")?;
    Ok(staged)
}

fn check_version(exe: &Path, expected: Version) -> Result<()> {
    let mut command = Command::new(exe);
    command.arg("--version");
    let output = run_command_with_timeout(command, SUBPROCESS_TIMEOUT)?;
    ensure!(
        output.status.success(),
        "The downloaded app failed its self-check on this PC"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    ensure!(
        stdout.lines().next() == Some(format!("yt-music-gpui {expected}").as_str()),
        "The downloaded app reported an unexpected version"
    );
    Ok(())
}

struct ZipEntry<'a> {
    name: &'a str,
    data: &'a [u8],
    deflated: bool,
    size: u64,
}

impl ZipEntry<'_> {
    /// Never yields more than one byte past the size the archive declares.
    fn reader(&self) -> Box<dyn Read + '_> {
        if self.deflated {
            Box::new(DeflateDecoder::new(self.data).take(self.size + 1))
        } else {
            Box::new(self.data.take(self.size + 1))
        }
    }
}

fn field<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N]> {
    bytes
        .get(at..)
        .and_then(|rest| rest.first_chunk())
        .copied()
        .ok_or_else(|| anyhow!("The release archive is truncated"))
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    field(bytes, at).map(u16::from_le_bytes)
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    field(bytes, at).map(u32::from_le_bytes)
}

/// Reads exactly the kind of archive packaging/windows-zip.py writes: plain files stored one
/// after another and nothing else, so no entry can be hidden, overlap another or be a link.
fn read_zip(archive: &[u8]) -> Result<Vec<ZipEntry<'_>>> {
    let unexpected = || anyhow!("The release archive has an unexpected structure");
    let end = archive.len().checked_sub(22).ok_or_else(unexpected)?;
    let count = u16_at(archive, end + 10)?;
    let directory = u32_at(archive, end + 16)? as usize;
    ensure!(
        field(archive, end)? == *b"PK\x05\x06"
            && u32_at(archive, end + 4)? == 0
            && u16_at(archive, end + 8)? == count
            && (1..=MAX_FILES).contains(&usize::from(count))
            && directory + u32_at(archive, end + 12)? as usize == end
            && u16_at(archive, end + 20)? == 0,
        unexpected()
    );
    let (mut header, mut local) = (directory, 0);
    let mut entries = Vec::with_capacity(count.into());
    for _ in 0..count {
        let method = u16_at(archive, header + 10)?;
        let packed = u32_at(archive, header + 20)?;
        let size = u32_at(archive, header + 24)?;
        let name_len = u16_at(archive, header + 28)?;
        let attributes = u32_at(archive, header + 38)?;
        let name_at = header + 46;
        let name = archive
            .get(name_at..name_at + usize::from(name_len))
            .ok_or_else(unexpected)?;
        let data_at = local + 30 + name.len();
        let data_end = data_at + packed as usize;
        const DIRECTORY_OR_REPARSE_POINT: u32 = 0x10 | 0x400;
        ensure!(
            field(archive, header)? == *b"PK\x01\x02"
                // No encryption, trailing sizes or other flags.
                && u16_at(archive, header + 8)? == 0
                && matches!(method, 0 | 8)
                // No extra fields or comments, and one disk.
                && field(archive, header + 30)? == [0; 6]
                && attributes & DIRECTORY_OR_REPARSE_POINT == 0
                // A Unix file type, if any, is a regular file.
                && matches!(attributes >> 28, 0 | 8)
                && u32_at(archive, header + 42)? as usize == local
                && field(archive, local)? == *b"PK\x03\x04"
                && u16_at(archive, local + 6)? == 0
                && u16_at(archive, local + 8)? == method
                && u32_at(archive, local + 18)? == packed
                && u32_at(archive, local + 22)? == size
                && u16_at(archive, local + 26)? == name_len
                && u16_at(archive, local + 28)? == 0
                && archive.get(local + 30..data_at) == Some(name)
                && data_end <= directory,
            unexpected()
        );
        entries.push(ZipEntry {
            name: std::str::from_utf8(name).map_err(|_| unexpected())?,
            data: archive.get(data_at..data_end).ok_or_else(unexpected)?,
            deflated: method == 8,
            size: size.into(),
        });
        header = name_at + name.len();
        local = data_end;
    }
    ensure!(header == end && local == directory, unexpected());
    Ok(entries)
}

/// Unpacks the archive into `new` below `work` and leaves its file list in `files.json`.
fn unpack(archive: &[u8], work: &Path) -> Result<()> {
    let entries = read_zip(archive)?;
    let mut names = HashSet::new();
    for entry in &entries {
        ensure!(
            is_safe_name(entry.name) && names.insert(entry.name.to_ascii_lowercase()),
            "Unsafe or repeated name in the release archive: {}",
            entry.name
        );
    }
    ensure!(
        entries.iter().map(|entry| entry.size).sum::<u64>() <= MAX_UNPACKED_BYTES,
        "The release archive is too large"
    );
    let list = entries
        .iter()
        .find(|entry| entry.name == FILE_LIST && entry.size <= MAX_LIST_BYTES)
        .context("The release archive has no file list")?;
    let mut list_bytes = Vec::new();
    list.reader().read_to_end(&mut list_bytes)?;
    let release = FileList::parse(&list_bytes)?;
    ensure!(
        entries.len() == release.files.len() + 1,
        "The release archive doesn't match its file list"
    );

    let new = work.join(NEW);
    fs::create_dir(&new)?;
    for entry in &entries {
        let path = new.join(entry.name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = File::create_new(&path)?;
        let (size, sha256) = copy_hashed(&mut entry.reader(), &mut file)?;
        let listed = entry.name == FILE_LIST || release.files.get(entry.name) == Some(&sha256);
        ensure!(
            size == entry.size && listed,
            "The release archive doesn't match its file list: {}",
            entry.name
        );
        // The swap only renames, so the contents must already survive a power loss.
        file.sync_all()?;
    }
    let mut pending = File::create_new(work.join(PENDING))?;
    pending.write_all(&list_bytes)?;
    pending.sync_all()?;
    Ok(())
}

fn copy_hashed(reader: &mut dyn Read, writer: &mut dyn Write) -> io::Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    let mut size = 0;
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let chunk = buffer.get(..count).unwrap_or_default();
        hasher.update(chunk);
        writer.write_all(chunk)?;
        size += count as u64;
    }
    Ok((size, release::hex(&hasher.finalize())))
}

fn has_hash(path: &Path, sha256: &str) -> Result<bool> {
    let mut file =
        File::open(path).with_context(|| format!("Could not read {}", path.display()))?;
    Ok(copy_hashed(&mut file, &mut io::sink())?.1 == sha256)
}

/// Virus scanners briefly lock files that were just written.
fn retry(mut operation: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    let mut attempts = 0;
    loop {
        match operation() {
            Err(error)
                if attempts < 10
                    && matches!(
                        error.raw_os_error(),
                        Some(ACCESS_DENIED | SHARING_VIOLATION)
                    ) =>
            {
                attempts += 1;
                thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

/// A staged release and the folder it goes into. Each file moves through three states that
/// its names alone tell apart, so `apply` and `roll_back` can each pick up where a crash
/// left off:
///
/// 1. waiting: in `new`, with the installed file, if any, untouched
/// 2. backed up: in `new`, with the installed file also in `old`
/// 3. in place: no longer in `new`, with the replaced file, if any, in `old`
struct Swap<'a> {
    folder: &'a Path,
    new: PathBuf,
    old: PathBuf,
    release: FileList,
    list_sha256: String,
}

impl<'a> Swap<'a> {
    fn open(staged: &Path, folder: &'a Path) -> Result<Self> {
        let (release, list_sha256) =
            FileList::read_hashed(&staged.join(PENDING)).context("The staged update is damaged")?;
        Ok(Self {
            folder,
            new: staged.join(NEW),
            old: staged.join(OLD),
            release,
            list_sha256,
        })
    }

    /// Puts the release in place, or everything back as it was.
    fn run(&self) -> Result<()> {
        let Err(error) = self.apply() else {
            return Ok(());
        };
        match self.roll_back() {
            Ok(()) => Err(error),
            Err(rollback) => Err(error.context(format!(
                "Could not restore the previous version: {rollback:#}"
            ))),
        }
    }

    fn apply(&self) -> Result<()> {
        for (name, sha256) in self
            .release
            .files
            .iter()
            .map(|(name, sha256)| (name.as_str(), sha256.as_str()))
            .chain([(FILE_LIST, self.list_sha256.as_str())])
        {
            self.check_installed_path(name)?;
            let waiting = self.new.join(name);
            let path = if waiting.try_exists()? {
                waiting
            } else {
                self.folder.join(name)
            };
            ensure!(
                has_hash(&path, sha256)?,
                "The staged update is damaged: {name}"
            );
        }
        for (name, sha256) in self.dropped_files() {
            self.check_installed_path(&name)?;
            let target = self.folder.join(&name);
            // One the user changed is theirs now.
            if target.try_exists()? && has_hash(&target, &sha256)? {
                create_parent(&self.old.join(&name))?;
                retry(|| fs::rename(&target, self.old.join(&name)))
                    .with_context(|| format!("Could not remove {}", target.display()))?;
            }
        }
        // The file list says what the folder ships, and the executable which version it is.
        let names = self.release.files.keys().map(String::as_str);
        for name in names.filter(|name| *name != EXE).chain([FILE_LIST, EXE]) {
            self.put_in_place(name)
                .with_context(|| format!("Could not replace {name}"))?;
        }
        Ok(())
    }

    fn put_in_place(&self, name: &str) -> Result<()> {
        let (waiting, target, backup) = (
            self.new.join(name),
            self.folder.join(name),
            self.old.join(name),
        );
        if !waiting.try_exists()? {
            return Ok(());
        }
        create_parent(&target)?;
        if target.try_exists()? && !backup.try_exists()? {
            create_parent(&backup)?;
            retry(|| fs::hard_link(&target, &backup))?;
        }
        retry(|| fs::rename(&waiting, &target))?;
        Ok(())
    }

    /// Undoes `apply` as far as it got. Files only the new release has stay: the previous
    /// version ignores them.
    fn roll_back(&self) -> Result<()> {
        let mut result = Ok(());
        let dropped = self.dropped_files();
        let names = dropped.keys().chain(self.release.files.keys());
        // The previous list goes back last, because it names the dropped files.
        for name in names.map(String::as_str).chain([FILE_LIST]) {
            if let Err(error) = self.put_back(name) {
                result = Err(error.context(format!("Could not restore {name}")));
            }
        }
        result
    }

    fn put_back(&self, name: &str) -> Result<()> {
        let (waiting, target, backup) = (
            self.new.join(name),
            self.folder.join(name),
            self.old.join(name),
        );
        if !backup.try_exists()? {
            return Ok(());
        }
        if target.try_exists()? {
            let replaced = !waiting.try_exists()?
                && (name == FILE_LIST || self.release.files.contains_key(name));
            if !replaced {
                return Ok(retry(|| fs::remove_file(&backup))?);
            }
            retry(|| fs::rename(&target, &waiting))?;
        }
        Ok(retry(|| fs::rename(&backup, &target))?)
    }

    /// Files the previous release shipped and the new one doesn't.
    fn dropped_files(&self) -> BTreeMap<String, String> {
        let mut previous = FileList::read(&self.old.join(FILE_LIST))
            .or_else(|_| FileList::read(&self.folder.join(FILE_LIST)))
            .map(|list| list.files)
            .unwrap_or_default();
        previous.retain(|name, _| !self.release.files.contains_key(name));
        previous
    }

    /// A link here would send the update into another folder.
    fn check_installed_path(&self, name: &str) -> Result<()> {
        let target = self.folder.join(name);
        for path in target.ancestors().take_while(|path| *path != self.folder) {
            match fs::symlink_metadata(path) {
                Ok(metadata) if path == target && metadata.is_file() => {}
                Ok(metadata) if path != target && metadata.is_dir() => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Ok(_) => bail!("{} is not what the app installed there", path.display()),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

fn create_parent(path: &Path) -> io::Result<()> {
    path.parent().map_or(Ok(()), fs::create_dir_all)
}

fn swap_in(staged: &Path, folder: &Path) -> Result<()> {
    Swap::open(staged, folder)?.run()?;
    // Without its file list, the folder is only leftovers.
    let _ = fs::remove_file(staged.join(PENDING));
    Ok(())
}

/// Swaps a staged update into place. Runs once the window has closed.
pub fn finish_staged_update() {
    let staged = STAGED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(staged) = staged
        && let Some(folder) = staged.parent()
        && let Err(error) = swap_in(&staged, folder)
    {
        // The next start tries once more, when nothing from this run holds the files.
        eprintln!("Could not finish the update: {error:#}");
    }
}

/// Finishes an update that never went in, such as after a shutdown or power loss, and deletes
/// what earlier ones left behind. Returns the executable to restart into if it changed.
/// Call it before using any other file the app ships.
pub fn resume_staged_update() -> Option<PathBuf> {
    let exe = app_exe().ok()?;
    let folder = app_folder(&exe)?;
    let Resumed {
        swapped,
        unfinished,
        leftovers,
    } = resume(&folder, Version::current());
    *UNFINISHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = unfinished;
    if !swapped && !leftovers.is_empty() {
        thread::spawn(move || remove_leftovers(&leftovers));
    }
    swapped.then_some(exe)
}

/// The version whose files `resume_staged_update` could not swap in.
pub fn unfinished_update() -> Option<Version> {
    *UNFINISHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Resumed {
    swapped: bool,
    unfinished: Option<Version>,
    leftovers: Vec<PathBuf>,
}

fn resume(folder: &Path, current: Version) -> Resumed {
    let mut updates = update_folders(folder);
    updates.sort_by_key(|(_, version)| std::cmp::Reverse(*version));
    let mut resumed = Resumed {
        swapped: false,
        unfinished: None,
        leftovers: Vec::new(),
    };
    for (path, version) in updates {
        // The executable goes in last, so an update to the running version is complete.
        if let Some(version) = version.filter(|version| *version > current)
            && let Ok(swap) = Swap::open(&path, folder)
        {
            // Only the newest is worth finishing.
            if resumed.unfinished.is_none() {
                match swap_in(&path, folder) {
                    Ok(()) => {
                        resumed.swapped = true;
                        return resumed;
                    }
                    Err(error) => {
                        eprintln!("Could not finish the update: {error:#}");
                        resumed.unfinished = Some(version);
                    }
                }
            }
            // Until this works, the folder holds the only copy of the previous files.
            if swap.roll_back().is_err() {
                continue;
            }
        }
        resumed.leftovers.push(path);
    }
    resumed
}

/// Real folders with the exact names this updater gives them, and the version of complete ones.
fn update_folders(folder: &Path) -> Vec<(PathBuf, Option<Version>)> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let partial = name.strip_prefix(PARTIAL_PREFIX).is_some_and(|random| {
                random.len() == 6 && random.bytes().all(|byte| byte.is_ascii_alphanumeric())
            });
            let version = name
                .strip_prefix(UPDATE_PREFIX)
                .and_then(Version::parse_semver);
            (partial || version.is_some()).then(|| (entry.path(), version))
        })
        .collect()
}

fn remove_leftovers(leftovers: &[PathBuf]) {
    for path in leftovers {
        // The replaced executable stays locked until the process that ran it has exited.
        if let Err(error) = retry(|| fs::remove_dir_all(path)) {
            eprintln!("Could not remove {}: {error}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt, process::Stdio};

    const OLD_VERSION: Version = Version {
        major: 0,
        minor: 2,
        patch: 66,
    };
    const NEW_VERSION: Version = Version {
        major: 0,
        minor: 2,
        patch: 67,
    };

    type Files<'a> = &'a [(&'a str, &'a [u8])];

    fn file_list(files: Files<'_>) -> Vec<u8> {
        let files: BTreeMap<_, _> = files
            .iter()
            .map(|(name, data)| (name, release::sha256_hex(data)))
            .collect();
        serde_json::to_vec(&serde_json::json!({ "files": files })).unwrap()
    }

    struct Packed<'a> {
        name: &'a str,
        data: Vec<u8>,
        size: usize,
        attributes: u32,
    }

    fn packed<'a>(name: &'a str, data: &[u8]) -> Packed<'a> {
        let mut deflated =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        deflated.write_all(data).unwrap();
        Packed {
            name,
            data: deflated.finish().unwrap(),
            size: data.len(),
            // What Python's zipfile records for a plain file.
            attributes: 0o600 << 16,
        }
    }

    fn zip(entries: &[Packed<'_>]) -> Vec<u8> {
        let (mut archive, mut directory) = (Vec::new(), Vec::new());
        for entry in entries {
            let offset = archive.len() as u32;
            let mut common = vec![20, 0, 0, 0, 8, 0, 0, 0, 33, 0, 0, 0, 0, 0];
            common.extend((entry.data.len() as u32).to_le_bytes());
            common.extend((entry.size as u32).to_le_bytes());
            common.extend((entry.name.len() as u16).to_le_bytes());
            common.extend([0; 2]);
            archive.extend(b"PK\x03\x04");
            archive.extend(&common);
            archive.extend(entry.name.as_bytes());
            archive.extend(&entry.data);
            directory.extend(b"PK\x01\x02\x14\x00");
            directory.extend(&common);
            directory.extend([0; 6]);
            directory.extend(entry.attributes.to_le_bytes());
            directory.extend(offset.to_le_bytes());
            directory.extend(entry.name.as_bytes());
        }
        let count = (entries.len() as u16).to_le_bytes();
        let offset = archive.len() as u32;
        archive.extend(&directory);
        archive.extend(b"PK\x05\x06\0\0\0\0");
        archive.extend(count);
        archive.extend(count);
        archive.extend((directory.len() as u32).to_le_bytes());
        archive.extend(offset.to_le_bytes());
        archive.extend([0; 2]);
        archive
    }

    fn release_zip(files: Files<'_>) -> Vec<u8> {
        let list = file_list(files);
        let entries: Vec<_> = files
            .iter()
            .map(|(name, data)| packed(name, data))
            .chain([packed(FILE_LIST, &list)])
            .collect();
        zip(&entries)
    }

    const SHIPPED_BEFORE: Files<'static> = &[
        (EXE, b"old app"),
        (LIBMPV, b"old libmpv"),
        ("helpers/deno.exe", b"same deno"),
        ("helpers/python/python313.dll", b"old python"),
        ("helpers/python/python313._pth", b"old path"),
    ];
    const SHIPPED_NOW: Files<'static> = &[
        (EXE, b"new app"),
        (LIBMPV, b"new libmpv"),
        ("helpers/deno.exe", b"same deno"),
        ("helpers/python/python314.dll", b"new python"),
        ("LICENSE-PYTHON", b"new license"),
    ];

    /// The previous release with a staged new one, a file of the user's and one they changed.
    fn installed() -> (tempfile::TempDir, PathBuf) {
        let folder = tempfile::Builder::new()
            .prefix("Music de Sofia é-")
            .tempdir()
            .unwrap();
        for (name, data) in SHIPPED_BEFORE {
            let path = folder.path().join(name);
            create_parent(&path).unwrap();
            fs::write(path, data).unwrap();
        }
        fs::write(folder.path().join(FILE_LIST), file_list(SHIPPED_BEFORE)).unwrap();
        fs::write(folder.path().join("helpers/notes.txt"), "mine").unwrap();
        fs::write(
            folder.path().join("helpers/python/python313._pth"),
            "my own path",
        )
        .unwrap();
        let staged = folder.path().join(format!("{UPDATE_PREFIX}{NEW_VERSION}"));
        fs::create_dir(&staged).unwrap();
        unpack(&release_zip(SHIPPED_NOW), &staged).unwrap();
        (folder, staged)
    }

    /// Every file outside update folders, by name.
    fn contents(folder: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, folder: &Path, files: &mut BTreeMap<String, Vec<u8>>) {
            for entry in fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                if name.starts_with(UPDATE_PREFIX) {
                    continue;
                }
                if path.is_dir() {
                    walk(root, &path, files);
                } else {
                    files.insert(name.replace('\\', "/"), fs::read(&path).unwrap());
                }
            }
        }
        let mut files = BTreeMap::new();
        walk(folder, folder, &mut files);
        files
    }

    fn updated() -> BTreeMap<String, Vec<u8>> {
        SHIPPED_NOW
            .iter()
            .map(|(name, data)| (name.to_string(), data.to_vec()))
            .chain([
                (FILE_LIST.into(), file_list(SHIPPED_NOW)),
                ("helpers/notes.txt".into(), b"mine".to_vec()),
                (
                    "helpers/python/python313._pth".into(),
                    b"my own path".to_vec(),
                ),
            ])
            .collect()
    }

    #[test]
    fn a_running_app_is_replaced_and_its_old_files_go_at_the_next_start() {
        let (folder, staged) = installed();
        let folder = folder.path();
        // A program that keeps running through its own update, as the app does.
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        fs::copy(system.join("PING.EXE"), folder.join(EXE)).unwrap();
        let mut running = Command::new(folder.join(EXE))
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();

        let possible = check_can_replace(folder, &folder.join(EXE));
        let swapped = swap_in(&staged, folder);
        let alive = running.try_wait().unwrap().is_none();
        // The new version starts while the old one may still be exiting.
        let resumed = resume(folder, NEW_VERSION);
        remove_leftovers(&resumed.leftovers);
        let kept = staged.exists();
        running.kill().unwrap();
        running.wait().unwrap();

        assert_eq!(possible, Ok(()));
        swapped.unwrap();
        assert!(alive);
        assert_eq!(contents(folder), updated());
        assert!(!resumed.swapped && resumed.unfinished.is_none());
        assert!(kept, "a running program's file can't be deleted yet");
        remove_leftovers(&resume(folder, NEW_VERSION).leftovers);
        assert!(!staged.exists());
        assert_eq!(contents(folder), updated());
    }

    #[test]
    fn a_swap_stopped_at_any_step_is_finished_or_undone_at_the_next_start() {
        let steps = SHIPPED_NOW.len() + 1;
        for undo in [false, true] {
            for step in 0..steps {
                for only_backed_up in [false, true] {
                    let (folder, staged) = installed();
                    let folder = folder.path();
                    let before = contents(folder);
                    let swap = Swap::open(&staged, folder).unwrap();
                    let names: Vec<_> = swap
                        .release
                        .files
                        .keys()
                        .map(String::as_str)
                        .filter(|name| *name != EXE)
                        .chain([FILE_LIST, EXE])
                        .collect();
                    let dropped = "helpers/python/python313.dll";
                    create_parent(&swap.old.join(dropped)).unwrap();
                    fs::rename(folder.join(dropped), swap.old.join(dropped)).unwrap();
                    for name in &names[..step] {
                        swap.put_in_place(name).unwrap();
                    }
                    if only_backed_up && folder.join(names[step]).exists() {
                        create_parent(&swap.old.join(names[step])).unwrap();
                        fs::hard_link(folder.join(names[step]), swap.old.join(names[step]))
                            .unwrap();
                    }
                    assert!(folder.join(EXE).is_file(), "step {step}");

                    if undo {
                        swap.roll_back().unwrap();
                        let mut after = contents(folder);
                        // Files the previous release doesn't know may stay.
                        after.retain(|name, _| before.contains_key(name));
                        assert_eq!(after, before, "step {step}");
                    }
                    // Undone or not, the next start can still finish it.
                    let resumed = resume(folder, OLD_VERSION);
                    assert!(resumed.swapped, "step {step}, undo {undo}");
                    assert_eq!(contents(folder), updated(), "step {step}, undo {undo}");
                }
            }
        }
    }

    #[test]
    fn a_locked_or_damaged_file_leaves_the_previous_version_and_reports_the_update() {
        let (folder, staged) = installed();
        let folder = folder.path();
        let before = contents(folder);
        let locked = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(folder.join(LIBMPV))
            .unwrap();
        let error = swap_in(&staged, folder).unwrap_err();
        assert!(format!("{error:#}").contains(LIBMPV), "{error:#}");
        let mut after = contents(folder);
        after.retain(|name, _| before.contains_key(name));
        assert_eq!(after, before);
        drop(locked);

        // A virus scanner or a full disk took part of the update.
        fs::write(staged.join(NEW).join(LIBMPV), "").unwrap();
        let resumed = resume(folder, OLD_VERSION);
        assert!(!resumed.swapped);
        assert_eq!(resumed.unfinished, Some(NEW_VERSION));
        remove_leftovers(&resumed.leftovers);
        assert!(!staged.exists());
        let mut after = contents(folder);
        after.retain(|name, _| before.contains_key(name));
        assert_eq!(after, before);
    }

    #[test]
    fn an_older_staged_version_is_never_swapped_in() {
        let (folder, staged) = installed();
        let folder = folder.path();
        let before = contents(folder);
        let resumed = resume(
            folder,
            Version {
                patch: 68,
                ..NEW_VERSION
            },
        );
        assert!(!resumed.swapped && resumed.unfinished.is_none());
        assert_eq!(resumed.leftovers, [staged]);
        assert_eq!(contents(folder), before);
    }

    #[test]
    fn a_link_in_the_apps_folder_is_never_followed() {
        let (folder, staged) = installed();
        let folder = folder.path();
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join("helpers");
        fs::rename(folder.join("helpers"), &target).unwrap();
        let link = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&folder.join("helpers"), &target])
            .output()
            .unwrap();
        assert!(link.status.success());
        let before = contents(&target);
        assert!(swap_in(&staged, folder).is_err());
        assert_eq!(contents(&target), before);
        assert_eq!(fs::read(folder.join(EXE)).unwrap(), b"old app");
    }

    #[test]
    fn a_damaged_or_linked_file_list_is_refused() {
        let (folder, staged) = installed();
        let folder = folder.path();
        let before = contents(folder);
        fs::write(staged.join(NEW).join(FILE_LIST), b"damaged").unwrap();
        let resumed = resume(folder, OLD_VERSION);
        assert!(!resumed.swapped);
        assert_eq!(resumed.unfinished, Some(NEW_VERSION));
        remove_leftovers(&resumed.leftovers);
        assert!(!staged.exists());
        assert_eq!(contents(folder), before);

        let (folder, staged) = installed();
        let folder = folder.path();
        let elsewhere = tempfile::tempdir().unwrap();
        fs::remove_file(folder.join(FILE_LIST)).unwrap();
        let link = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&folder.join(FILE_LIST), elsewhere.path()])
            .output()
            .unwrap();
        assert!(link.status.success());
        assert!(swap_in(&staged, folder).is_err());
        assert_eq!(fs::read(folder.join(EXE)).unwrap(), b"old app");
    }

    #[test]
    fn only_the_exact_files_a_release_lists_are_unpacked() {
        let with = |name: &str, change: &dyn Fn(&mut Packed<'_>)| {
            let mut files = SHIPPED_NOW.to_vec();
            files.push((name, b"extra"));
            let list = file_list(&files);
            let mut extra = packed(name, b"extra");
            change(&mut extra);
            let mut entries: Vec<_> = SHIPPED_NOW
                .iter()
                .map(|(name, data)| packed(name, data))
                .collect();
            entries.extend([packed(FILE_LIST, &list), extra]);
            zip(&entries)
        };
        let unpacks = |archive: &[u8]| {
            let parent = tempfile::tempdir().unwrap();
            let work = parent.path().join("update");
            fs::create_dir(&work).unwrap();
            let unpacked = unpack(archive, &work).is_ok();
            assert_eq!(work.join(PENDING).exists(), unpacked);
            assert!(!parent.path().join("escaped").exists());
            assert!(!work.join("escaped").exists());
            unpacked
        };
        assert!(unpacks(&with("extra.txt", &|_| {})));

        for name in [
            "../escaped",
            "helpers/../../escaped",
            "/escaped",
            "C:/escaped",
            "C:escaped",
            "helpers\\escaped",
            "\\\\host\\share",
            "LICENSE:stream",
            "LICENSE~1",
            "NUL",
            "helpers/com1.txt",
            "trailing.",
            "trailing ",
            "helpers//double",
            "folder/",
            "Libmpv-2.DLL",
            LIBMPV,
        ] {
            assert!(!unpacks(&with(name, &|_| {})), "{name}");
        }
        // A symbolic link, a folder, and sizes that hide what the data unpacks to.
        for change in [
            (|entry| entry.attributes = 0o120_777 << 16) as fn(&mut Packed<'_>),
            |entry| entry.attributes |= 0x10,
            |entry| entry.size = 1,
            |entry| entry.size = 4_000_000_000,
        ] {
            assert!(!unpacks(&with("extra.txt", &change)));
        }
        let good = release_zip(SHIPPED_NOW);
        assert!(unpacks(&good));
        assert!(!unpacks(&good[1..]));
        assert!(!unpacks(&[&good, &b"x"[..]].concat()));

        // One file more, one less or one different than the list.
        let list = file_list(SHIPPED_NOW);
        let mut entries: Vec<_> = SHIPPED_NOW
            .iter()
            .map(|(name, data)| packed(name, data))
            .chain([packed(FILE_LIST, &list)])
            .collect();
        entries.push(packed("unlisted.dll", b""));
        assert!(!unpacks(&zip(&entries)));
        entries.pop();
        entries[0] = packed(EXE, b"other app");
        assert!(!unpacks(&zip(&entries)));
        entries.remove(0);
        assert!(!unpacks(&zip(&entries)));
    }

    #[test]
    #[ignore = "needs an archive from packaging/windows-zip.py in YT_MUSIC_RELEASE_ZIP; no network"]
    fn a_packaged_release_can_update_the_app() {
        let archive = fs::read(std::env::var_os("YT_MUSIC_RELEASE_ZIP").unwrap()).unwrap();
        let folder = tempfile::tempdir().unwrap();
        unpack(&archive, folder.path()).unwrap();
        let exe = folder.path().join(NEW).join(EXE);
        check_version(&exe, Version::current()).unwrap();
        assert!(release_folder(&exe).is_some());
    }

    #[test]
    #[ignore = "downloads the v0.2.66 Windows archive from GitHub and verifies Sigstore provenance natively"]
    fn live_v0_2_66_archive_has_valid_provenance() {
        let work = tempfile::tempdir().unwrap();
        let source = ReleaseSource {
            client: release::download_client().unwrap(),
            api_base: release::GITHUB_API_BASE,
            download_base: release::GITHUB_RELEASE_DOWNLOAD_BASE,
            enforce_allowlist: true,
            verify_provenance: &verify_provenance_native,
        };
        let name = format!("yt-music-gpui-{OLD_VERSION}-x86_64-windows.zip");
        source
            .download_verified(work.path(), OLD_VERSION, &name, MAX_ZIP_DOWNLOAD_BYTES)
            .unwrap();
        // It predates the file list, so nothing may be unpacked from it.
        let archive = fs::read(work.path().join(&name)).unwrap();
        assert!(unpack(&archive, work.path()).is_err());
    }
}
