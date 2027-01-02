//! Verified self-updater for the macOS app bundle.
//!
//! Downloads the release disk image, verifies its SHA-256 digest and build
//! provenance like the Linux updater, then copies the new app into a hidden
//! folder beside the running one. The two swap in a single rename as the app
//! quits, so the running copy never runs on the new release's files.

use super::Version;
use super::release::{
    self, ReleaseSource, SUBPROCESS_TIMEOUT, path_to_cstr, run_command_with_timeout,
    verify_provenance_native,
};
use anyhow::{Context, Result, anyhow, bail};
use std::{
    ffi::{OsStr, OsString},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::Mutex,
    time::Duration,
};

const MAX_DMG_DOWNLOAD_BYTES: usize = 250_000_000;
const DISK_TIMEOUT: Duration = Duration::from_secs(120);
const HDIUTIL: &str = "/usr/bin/hdiutil";
const DITTO: &str = "/usr/bin/ditto";
const APP_NAME: &str = "YouTube Music.app";
/// The identifier packaging/macos-dmg.py gives the app.
const BUNDLE_ID: &str = "io.github.aksharp5.yt-music-gpui";
const STAGE_SUFFIX_LEN: usize = 6;
const MAX_PLIST_BYTES: u64 = 64 * 1024;

struct StagedUpdate {
    staged: PathBuf,
    bundle: PathBuf,
}

/// Locked while a copy is being made, so quitting waits for it instead of leaving it half done.
static STAGED: Mutex<Option<StagedUpdate>> = Mutex::new(None);

pub fn install_release(version: Version) -> Result<()> {
    let bundle = check_can_install()?;
    let client = release::download_client()?;
    let source = ReleaseSource {
        client,
        api_base: release::GITHUB_API_BASE,
        download_base: release::GITHUB_RELEASE_DOWNLOAD_BASE,
        enforce_allowlist: true,
        verify_provenance: &verify_provenance_native,
    };
    install_bundle(&bundle, version, &source)
}

/// Says why this Mac can't install updates in-app, so the app offers the release page instead.
pub fn install_blocker() -> Option<String> {
    check_can_install().err().map(|failure| failure.to_string())
}

fn check_can_install() -> Result<PathBuf> {
    let bundle = running_bundle()?;
    let folder = bundle
        .parent()
        .context("The app has no enclosing folder.")?;
    if !is_writable(folder) {
        bail!(unwritable_folder_message(folder));
    }
    if !can_swap_in(folder) {
        bail!(
            "The disk holding {} can't replace apps in place. Update from the release page.",
            folder.display()
        );
    }
    Ok(bundle)
}

/// Swaps a staged update into place. Runs as the app quits or restarts.
pub fn finish_staged_update() {
    let staged = STAGED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(update) = staged
        && let Err(error) = swap(&update.staged, &update.bundle)
    {
        eprintln!("Could not finish the update: {error:#}");
    }
}

/// Deletes the copies earlier updates left beside the app, off the main thread. Returns the
/// newer version whose copy is among them, because that copy never replaced the app.
pub fn remove_leftover_updates() -> Option<Version> {
    let bundle = running_bundle().ok()?;
    let leftovers = leftover_updates(&bundle);
    let unfinished = unfinished_update(&leftovers, Version::current());
    if !leftovers.is_empty() {
        std::thread::spawn(move || remove_leftovers(leftovers));
    }
    unfinished
}

/// A successful swap leaves the old app under the new version's name, so only a copy named
/// for a version newer than the running one still holds an update that never went in.
fn unfinished_update(leftovers: &[Leftover], current: Version) -> Option<Version> {
    leftovers
        .iter()
        .map(|leftover| leftover.version)
        .filter(|version| *version > current)
        .max()
}

fn remove_leftovers(leftovers: Vec<Leftover>) {
    for leftover in leftovers {
        if let Err(error) = fs::remove_dir_all(&leftover.path) {
            eprintln!("Could not remove {}: {error}", leftover.path.display());
        }
    }
}

/// Downloads and verifies the new app, then stages it to replace `bundle` as the app quits.
fn install_bundle(bundle: &Path, version: Version, source: &ReleaseSource<'_>) -> Result<()> {
    let stage = tempfile::Builder::new()
        .prefix("yt-music-update-")
        .tempdir()
        .context("Could not create private staging directory")?;
    fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
    let dmg_name = format!("yt-music-gpui-{version}-aarch64-macos.dmg");
    source.download_verified(stage.path(), version, &dmg_name, MAX_DMG_DOWNLOAD_BYTES)?;
    stage_for_quit(&stage.path().join(&dmg_name), stage.path(), bundle, version)
}

fn stage_for_quit(dmg: &Path, stage: &Path, bundle: &Path, version: Version) -> Result<()> {
    let mut waiting = STAGED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let update = StagedUpdate {
        staged: stage_app(dmg, stage, bundle, version)?,
        bundle: bundle.to_path_buf(),
    };
    if let Some(earlier) = waiting.replace(update) {
        let _ = fs::remove_dir_all(earlier.staged);
    }
    Ok(())
}

fn stage_app(dmg: &Path, stage: &Path, bundle: &Path, version: Version) -> Result<PathBuf> {
    let mount = stage.join("mount");
    fs::create_dir(&mount)?;
    let image = MountedImage::attach(dmg, &mount)?;
    let new_app = mount.join(APP_NAME);
    check_app_version(&new_app, stage, version)?;
    let folder = bundle
        .parent()
        .ok_or_else(|| anyhow!("The app has no enclosing folder"))?;
    let mut prefix = update_prefix(bundle)?;
    prefix.push(format!("{version}-"));
    let staged = tempfile::Builder::new()
        .prefix(&prefix)
        .rand_bytes(STAGE_SUFFIX_LEN)
        .tempdir_in(folder)
        .context("Could not make room for the new version beside the app")?;
    copy_app(&new_app, staged.path())?;
    drop(image);
    Ok(staged.keep())
}

fn running_bundle() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("Could not find the running app")?;
    bundle_of(&exe).ok_or_else(|| anyhow!("YouTube Music is not running from an app bundle"))
}

fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let laid_out = macos.file_name()? == "MacOS" && contents.file_name()? == "Contents";
    (laid_out && bundle.extension()? == "app").then(|| bundle.to_path_buf())
}

fn is_writable(folder: &Path) -> bool {
    path_to_cstr(folder.as_os_str())
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
}

fn unwritable_folder_message(folder: &Path) -> String {
    let read_only_location = folder.starts_with("/Volumes")
        || folder
            .components()
            .any(|part| part.as_os_str() == "AppTranslocation");
    if read_only_location {
        format!(
            "YouTube Music can't replace itself in {}. Move it to your Applications folder, or update from the release page.",
            folder.display()
        )
    } else {
        format!(
            "Your account can't change apps in {}. Update from an administrator account, or from the release page.",
            folder.display()
        )
    }
}

fn can_swap_in(folder: &Path) -> bool {
    let probe = || {
        tempfile::Builder::new()
            .prefix(".yt-music-swap-")
            .tempdir_in(folder)
    };
    matches!((probe(), probe()), (Ok(a), Ok(b)) if swap(a.path(), b.path()).is_ok())
}

fn update_prefix(bundle: &Path) -> Result<OsString> {
    let name = bundle
        .file_name()
        .ok_or_else(|| anyhow!("The app bundle has no name"))?;
    let mut prefix = OsString::from(".");
    prefix.push(name);
    prefix.push(".update-");
    Ok(prefix)
}

#[derive(Debug, PartialEq, Eq)]
struct Leftover {
    path: PathBuf,
    /// The version the copy was staged for; a successful swap leaves the old app in it.
    version: Version,
}

/// Copies this updater staged beside `bundle`. Each must carry the exact name it gives them, be a
/// real folder this account owns, and hold only this app's bundle, so anything else stays.
fn leftover_updates(bundle: &Path) -> Vec<Leftover> {
    let (Some(folder), Ok(prefix)) = (bundle.parent(), update_prefix(bundle)) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let version = staged_version(&entry.file_name(), &prefix)?;
            let path = entry.path();
            is_app_copy(&path).then_some(Leftover { path, version })
        })
        .collect()
}

/// Reads the version from a name of the form `<prefix><version>-<random suffix>`.
fn staged_version(name: &OsStr, prefix: &OsStr) -> Option<Version> {
    let rest = name
        .as_encoded_bytes()
        .strip_prefix(prefix.as_encoded_bytes())?;
    let (version, suffix) = std::str::from_utf8(rest).ok()?.rsplit_once('-')?;
    let random =
        suffix.len() == STAGE_SUFFIX_LEN && suffix.bytes().all(|b| b.is_ascii_alphanumeric());
    random.then(|| Version::parse_semver(version)).flatten()
}

/// Checks each level with `lstat` before reading below it, so no link is ever followed.
fn is_app_copy(path: &Path) -> bool {
    use std::{
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let euid = unsafe { libc::geteuid() };
    let owned = |meta: &fs::Metadata| meta.uid() == euid;
    let owned_dir =
        |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && owned(&meta));
    let contents = path.join("Contents");
    let macos = contents.join("MacOS");
    if !owned_dir(path) || !owned_dir(&contents) || !owned_dir(&macos) {
        return false;
    }
    let binary = macos.join("yt-music-gpui");
    if !fs::symlink_metadata(&binary).is_ok_and(|meta| meta.is_file() && owned(&meta)) {
        return false;
    }
    let only_contents = fs::read_dir(path).is_ok_and(|entries| {
        let names: Vec<_> = entries.flatten().map(|entry| entry.file_name()).collect();
        names.len() == 1 && names[0] == "Contents"
    });
    if !only_contents {
        return false;
    }
    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(contents.join("Info.plist"))
    else {
        return false;
    };
    if !file
        .metadata()
        .is_ok_and(|meta| meta.is_file() && owned(&meta) && meta.len() <= MAX_PLIST_BYTES)
    {
        return false;
    }
    let mut plist = String::new();
    file.take(MAX_PLIST_BYTES)
        .read_to_string(&mut plist)
        .is_ok()
        && names_this_app(&plist)
}

/// Matches the XML Info.plist the release packaging writes.
fn names_this_app(plist: &str) -> bool {
    plist
        .split_once("<key>CFBundleIdentifier</key>")
        .and_then(|(_, rest)| rest.trim_start().strip_prefix("<string>"))
        .and_then(|rest| rest.split_once("</string>"))
        .is_some_and(|(id, _)| id == BUNDLE_ID)
}

struct MountedImage<'a>(&'a Path);

impl<'a> MountedImage<'a> {
    fn attach(dmg: &Path, mount: &'a Path) -> Result<Self> {
        let mut command = Command::new(HDIUTIL);
        command
            .args([
                "attach",
                "-nobrowse",
                "-readonly",
                "-noautoopen",
                "-mountpoint",
            ])
            .arg(mount)
            .arg(dmg);
        succeeded(
            run_command_with_timeout(command, DISK_TIMEOUT)?,
            "Could not open the downloaded disk image",
        )?;
        Ok(Self(mount))
    }
}

impl Drop for MountedImage<'_> {
    fn drop(&mut self) {
        let mut command = Command::new(HDIUTIL);
        command.args(["detach", "-force"]).arg(self.0);
        match run_command_with_timeout(command, DISK_TIMEOUT) {
            Ok(output) if output.status.success() => {}
            _ => eprintln!(
                "Could not eject the update disk image at {}",
                self.0.display()
            ),
        }
    }
}

fn check_app_version(app: &Path, stage: &Path, expected: Version) -> Result<()> {
    let mut command = Command::new(app.join("Contents/MacOS/yt-music-gpui"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", stage)
        .arg("--version");
    let output = run_command_with_timeout(command, SUBPROCESS_TIMEOUT)?;
    if !output.status.success() {
        bail!("The downloaded app failed its self-check on this Mac");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.lines().next() != Some(format!("yt-music-gpui {expected}").as_str()) {
        bail!("The downloaded app reported an unexpected version");
    }
    Ok(())
}

fn copy_app(from: &Path, to: &Path) -> Result<()> {
    let mut command = Command::new(DITTO);
    command.arg(from).arg(to);
    succeeded(
        run_command_with_timeout(command, DISK_TIMEOUT)?,
        "Could not copy the new version beside the app",
    )
}

fn succeeded(output: Output, failure: &str) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(reason) => bail!("{failure}: {reason}"),
        None => bail!("{failure}"),
    }
}

fn swap(staged: &Path, bundle: &Path) -> Result<()> {
    let from = path_to_cstr(staged.as_os_str())?;
    let to = path_to_cstr(bundle.as_os_str())?;
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(std::io::Error::last_os_error())
            .context("Could not swap the new version into place");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::write_executable;

    fn bundle_in(dir: &Path, version: &str) -> PathBuf {
        let bundle = dir.join(APP_NAME);
        app_at(&bundle, version, BUNDLE_ID);
        bundle
    }

    /// Lays out an app bundle the way packaging/macos-dmg.py does.
    fn app_at(bundle: &Path, version: &str, id: &str) {
        let macos = bundle.join("Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        let binary = macos.join("yt-music-gpui");
        write_executable(
            &binary,
            format!("#!/bin/sh\necho 'yt-music-gpui {version}'\n"),
        );
        fs::write(
            bundle.join("Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>CFBundleExecutable</key>\n\t<string>yt-music-gpui</string>\n\t<key>CFBundleIdentifier</key>\n\t<string>{id}</string>\n\t<key>CFBundleShortVersionString</key>\n\t<string>{version}</string>\n</dict>\n</plist>\n"
            ),
        )
        .unwrap();
    }

    fn disk_image_of(version: &str, dir: &Path) -> PathBuf {
        let source = dir.join("image");
        bundle_in(&source, version);
        let dmg = dir.join("update.dmg");
        for attempt in 1.. {
            let output = Command::new(HDIUTIL)
                .args(["create", "-ov", "-format", "UDRO", "-srcfolder"])
                .arg(&source)
                .arg(&dmg)
                .output()
                .unwrap();
            if output.status.success() {
                break;
            }
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(attempt < 5 && error.contains("Resource busy"), "{error}");
            std::thread::sleep(Duration::from_secs(attempt));
        }
        dmg
    }

    fn version_of(bundle: &Path) -> String {
        fs::read_to_string(bundle.join("Contents/MacOS/yt-music-gpui")).unwrap()
    }

    #[test]
    fn a_verified_image_is_staged_beside_the_app_and_swapped_in_as_the_app_quits() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("Applications");
        let bundle = bundle_in(&apps, "0.2.54");
        let stage = tempfile::tempdir().unwrap();
        let dmg = disk_image_of("0.2.55", stage.path());

        let version = Version::parse_semver("0.2.55").unwrap();
        let staged = stage_app(&dmg, stage.path(), &bundle, version).unwrap();

        assert_eq!(staged.parent(), Some(apps.as_path()));
        let mode = fs::metadata(&staged).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "other accounts can open the new app");
        assert!(
            version_of(&bundle).contains("0.2.54"),
            "untouched until quit"
        );
        assert!(version_of(&staged).contains("0.2.55"));

        swap(&staged, &bundle).unwrap();
        assert!(version_of(&bundle).contains("0.2.55"));
        assert!(version_of(&staged).contains("0.2.54"));

        // The next launch, now running 0.2.55, deletes the old app and reports nothing.
        let leftovers = leftover_updates(&bundle);
        assert_eq!(
            leftovers,
            vec![Leftover {
                path: staged.clone(),
                version,
            }]
        );
        assert_eq!(unfinished_update(&leftovers, version), None);
        remove_leftovers(leftovers);
        assert!(!staged.exists());
        assert!(version_of(&bundle).contains("0.2.55"));
    }

    #[test]
    fn quitting_while_the_new_version_is_copied_waits_and_installs_it() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("Applications");
        let bundle = bundle_in(&apps, "0.2.54");
        let stage = tempfile::tempdir().unwrap();
        let dmg = disk_image_of("0.2.55", stage.path());
        let version = Version::parse_semver("0.2.55").unwrap();

        std::thread::scope(|scope| {
            let staging = scope.spawn(|| stage_for_quit(&dmg, stage.path(), &bundle, version));
            while !stage.path().join("mount").exists() {
                std::thread::yield_now();
            }
            finish_staged_update();
            assert!(version_of(&bundle).contains("0.2.55"));
            staging.join().unwrap().unwrap();
        });
        assert_eq!(unfinished_update(&leftover_updates(&bundle), version), None);
    }

    #[test]
    fn a_failed_swap_keeps_the_old_app_and_is_reported_on_the_next_launch() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("Applications");
        let bundle = bundle_in(&apps, "0.2.54");
        let stage = tempfile::tempdir().unwrap();
        let dmg = disk_image_of("0.2.55", stage.path());
        let version = Version::parse_semver("0.2.55").unwrap();
        let staged = stage_app(&dmg, stage.path(), &bundle, version).unwrap();

        fs::set_permissions(&apps, fs::Permissions::from_mode(0o555)).unwrap();
        let swapped = swap(&staged, &bundle);
        fs::set_permissions(&apps, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(swapped.is_err());
        assert!(version_of(&bundle).contains("0.2.54"));

        // The next launch, still 0.2.54, finds the unused 0.2.55 copy.
        let running = Version::parse_semver("0.2.54").unwrap();
        let leftovers = leftover_updates(&bundle);
        assert_eq!(unfinished_update(&leftovers, running), Some(version));
        remove_leftovers(leftovers);
        assert!(!staged.exists());
        assert!(leftover_updates(&bundle).is_empty());
        assert!(version_of(&bundle).contains("0.2.54"));
    }

    #[test]
    fn an_image_with_the_wrong_version_leaves_the_app_and_its_folder_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = bundle_in(dir.path(), "0.2.54");
        let stage = tempfile::tempdir().unwrap();
        let dmg = disk_image_of("0.2.56", stage.path());

        let version = Version::parse_semver("0.2.55").unwrap();
        let error = stage_app(&dmg, stage.path(), &bundle, version).unwrap_err();

        assert_eq!(
            error.to_string(),
            "The downloaded app reported an unexpected version"
        );
        assert!(version_of(&bundle).contains("0.2.54"));
        assert!(leftover_updates(&bundle).is_empty());
    }

    #[test]
    fn cleanup_removes_only_copies_this_updater_staged() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let bundle = bundle_in(folder, "0.2.55");
        let staged = folder.join(".YouTube Music.app.update-0.2.56-a1B2c3");
        app_at(&staged, "0.2.56", BUNDLE_ID);

        // Each kept folder gets a sentinel where it doesn't change what the folder looks like.
        let sentinel = |path: &Path| {
            let contents = path.join("Contents");
            if contents.is_dir() {
                contents
            } else {
                path.to_path_buf()
            }
            .join("sentinel")
        };
        let mut kept = Vec::new();
        for (name, id) in [
            (".YouTube Music.app.update-b2", Some(BUNDLE_ID)),
            (".YouTube Music.app.update-0.2.57-ab", Some(BUNDLE_ID)),
            (
                ".YouTube Music.app.update-0.2.57-Qq1Ww2",
                Some("com.example.other"),
            ),
            (".YouTube Music.app.update-0.2.57-Zz9Yy8", None),
            (".Other.app.update-0.2.57-Oo7Pp8", Some(BUNDLE_ID)),
            (".YouTube Music.app.update-0.2.57-Ee3Rr4", Some(BUNDLE_ID)),
        ] {
            let path = folder.join(name);
            match id {
                Some(id) => app_at(&path, "0.2.57", id),
                None => fs::create_dir(&path).unwrap(),
            }
            fs::write(sentinel(&path), "keep").unwrap();
            kept.push(path);
        }
        let extra = folder.join(".YouTube Music.app.update-0.2.57-Ee3Rr4/notes.txt");
        fs::write(&extra, "keep").unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join("YouTube Music.app");
        app_at(&target, "0.2.57", BUNDLE_ID);
        let link = folder.join(".YouTube Music.app.update-0.2.57-Ll5Kk6");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // Real folders whose Contents, MacOS folder or Info.plist is a link into that app.
        let mut linked = Vec::new();
        for (suffix, inner) in [
            ("Cc1Cc1", "Contents"),
            ("Mm2Mm2", "Contents/MacOS"),
            ("Pp3Pp3", "Contents/Info.plist"),
        ] {
            let path = folder.join(format!(".YouTube Music.app.update-0.2.57-{suffix}"));
            app_at(&path, "0.2.57", BUNDLE_ID);
            let replaced = path.join(inner);
            if replaced.is_dir() {
                fs::remove_dir_all(&replaced).unwrap();
            } else {
                fs::remove_file(&replaced).unwrap();
            }
            std::os::unix::fs::symlink(target.join(inner), &replaced).unwrap();
            linked.push(replaced);
        }
        let file = folder.join(".YouTube Music.app.update-0.2.57-Ff4Gg5");
        fs::write(&file, "keep").unwrap();

        let leftovers = leftover_updates(&bundle);
        assert_eq!(
            leftovers,
            vec![Leftover {
                path: staged.clone(),
                version: Version::parse_semver("0.2.56").unwrap(),
            }]
        );
        let running = Version::parse_semver("0.2.55").unwrap();
        assert_eq!(
            unfinished_update(&leftovers, running),
            Version::parse_semver("0.2.56")
        );
        remove_leftovers(leftovers);

        assert!(!staged.exists());
        for path in &kept {
            assert!(sentinel(path).is_file(), "{} was touched", path.display());
        }
        assert!(extra.is_file());
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(
            target.join("Contents/Info.plist").is_file(),
            "a link is never followed"
        );
        for replaced in &linked {
            assert!(fs::symlink_metadata(replaced).unwrap().is_symlink());
        }
        assert!(target.join("Contents/MacOS/yt-music-gpui").is_file());
        assert!(file.is_file());
        assert!(version_of(&bundle).contains("0.2.55"));
    }

    #[test]
    fn the_bundle_is_found_only_from_its_own_executable() {
        assert_eq!(
            bundle_of(Path::new(
                "/Applications/YouTube Music.app/Contents/MacOS/yt-music-gpui"
            )),
            Some(PathBuf::from("/Applications/YouTube Music.app"))
        );
        assert_eq!(
            bundle_of(Path::new(
                "/Applications/YouTube Music.app/bin/x/yt-music-gpui"
            )),
            None
        );
        assert_eq!(
            bundle_of(Path::new("/usr/local/Contents/MacOS/yt-music-gpui")),
            None
        );
    }

    #[test]
    fn a_folder_on_this_disk_can_swap_apps_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        assert!(can_swap_in(dir.path()));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(!can_swap_in(&dir.path().join("missing")));
    }

    #[test]
    fn a_folder_the_user_cannot_write_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        assert!(is_writable(dir.path()));
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
        assert!(!is_writable(dir.path()));
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn moving_the_app_is_suggested_only_where_moving_helps() {
        assert!(unwritable_folder_message(Path::new("/Volumes/YouTube Music")).contains("Move it"));
        assert!(
            unwritable_folder_message(Path::new("/private/var/folders/x/AppTranslocation/1234/d"))
                .contains("Move it")
        );
        let applications = unwritable_folder_message(Path::new("/Applications"));
        assert!(!applications.contains("Move it"));
        assert!(applications.contains("administrator account"));
    }

    #[test]
    #[ignore = "downloads the v0.2.55 disk image from GitHub and verifies Sigstore provenance natively"]
    fn live_v0_2_55_verified_install_into_a_temporary_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = bundle_in(dir.path(), "0.2.54");
        let source = ReleaseSource {
            client: release::download_client().unwrap(),
            api_base: release::GITHUB_API_BASE,
            download_base: release::GITHUB_RELEASE_DOWNLOAD_BASE,
            enforce_allowlist: true,
            verify_provenance: &verify_provenance_native,
        };
        let version = Version::parse_semver("0.2.55").unwrap();
        install_bundle(&bundle, version, &source).unwrap();
        finish_staged_update();
        assert!(bundle.join("Contents/Resources").is_dir());
    }
}
