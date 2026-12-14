//! Verified self-updater for the macOS app bundle.
//!
//! Downloads the release disk image, verifies its SHA-256 digest and build
//! provenance like the Linux updater, then copies the new app into a hidden
//! folder beside the running one. The two swap in a single rename as the app
//! quits, so the running copy never runs on the new release's files.

use super::release::{
    self, GH_REQUIRED, ReleaseSource, SUBPROCESS_TIMEOUT, find_safe_tool_on_path, path_to_cstr,
    run_command_with_timeout, verify_provenance_with_gh,
};
use super::{InstallFailure, Version};
use anyhow::{Context, Result, anyhow, bail};
use std::{
    ffi::OsString,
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
/// Apps opened from Finder get only the system `PATH`, so look where Homebrew installs too.
const HOMEBREW_BINS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

struct StagedUpdate {
    staged: PathBuf,
    bundle: PathBuf,
}

static STAGED: Mutex<Option<StagedUpdate>> = Mutex::new(None);

pub fn install_release(version: Version) -> std::result::Result<(), InstallFailure> {
    let (bundle, gh_path) = check_can_install()?;
    let client = release::download_client().map_err(release::install_failure)?;
    let verify_provenance =
        |target: &release::ProvenanceTarget<'_>| verify_provenance_with_gh(&gh_path, target);
    let source = ReleaseSource {
        client,
        api_base: release::GITHUB_API_BASE,
        download_base: release::GITHUB_RELEASE_DOWNLOAD_BASE,
        enforce_allowlist: true,
        verify_provenance: &verify_provenance,
    };
    let staged = install_bundle(&bundle, version, &source).map_err(release::install_failure)?;
    let earlier = STAGED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .replace(StagedUpdate { staged, bundle });
    if let Some(earlier) = earlier {
        let _ = fs::remove_dir_all(earlier.staged);
    }
    Ok(())
}

/// Says why this Mac can't install updates in-app, so the app offers the release page instead.
pub fn install_blocker() -> Option<String> {
    check_can_install().err().map(|failure| failure.to_string())
}

fn check_can_install() -> std::result::Result<(PathBuf, PathBuf), InstallFailure> {
    let bundle = running_bundle().map_err(release::install_failure)?;
    let folder = bundle
        .parent()
        .ok_or_else(|| InstallFailure::Other("The app has no enclosing folder.".into()))?;
    if !is_writable(folder) {
        return Err(InstallFailure::Other(unwritable_folder_message(folder)));
    }
    if !can_swap_in(folder) {
        return Err(InstallFailure::Other(format!(
            "The disk holding {} can't replace apps in place. Update from the release page.",
            folder.display()
        )));
    }
    let gh_path = find_gh().ok_or_else(|| InstallFailure::Other(GH_REQUIRED.into()))?;
    Ok((bundle, gh_path))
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
        .filter_map(|leftover| leftover.version)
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

/// Returns the verified new app, copied into a hidden folder beside `bundle`.
fn install_bundle(bundle: &Path, version: Version, source: &ReleaseSource<'_>) -> Result<PathBuf> {
    let stage = tempfile::Builder::new()
        .prefix("yt-music-update-")
        .tempdir()
        .context("Could not create private staging directory")?;
    fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
    let dmg_name = format!("yt-music-gpui-{version}-aarch64-macos.dmg");
    source.download_verified(stage.path(), version, &dmg_name, MAX_DMG_DOWNLOAD_BYTES)?;
    stage_app(&stage.path().join(&dmg_name), stage.path(), bundle, version)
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

fn find_gh() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::env::split_paths(&path).chain(HOMEBREW_BINS.map(PathBuf::from));
    let search = std::env::join_paths(dirs).ok()?;
    find_safe_tool_on_path("gh", Some(&search))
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
    version: Option<Version>,
}

/// Hidden update folders beside `bundle` that this account made, never links or others' folders.
fn leftover_updates(bundle: &Path) -> Vec<Leftover> {
    use std::os::unix::fs::MetadataExt;
    let (Some(folder), Ok(prefix)) = (bundle.parent(), update_prefix(bundle)) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let euid = unsafe { libc::geteuid() };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let rest = name
                .as_encoded_bytes()
                .strip_prefix(prefix.as_encoded_bytes())?;
            let meta = fs::symlink_metadata(entry.path()).ok()?;
            if !meta.is_dir() || meta.uid() != euid {
                return None;
            }
            let version = std::str::from_utf8(rest)
                .ok()
                .and_then(|rest| rest.split_once('-'))
                .and_then(|(version, _)| Version::parse_semver(version));
            Some(Leftover {
                path: entry.path(),
                version,
            })
        })
        .collect()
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

    fn bundle_in(dir: &Path, version: &str) -> PathBuf {
        let bundle = dir.join(APP_NAME);
        let macos = bundle.join("Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        let binary = macos.join("yt-music-gpui");
        fs::write(
            &binary,
            format!("#!/bin/sh\necho 'yt-music-gpui {version}'\n"),
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        bundle
    }

    fn disk_image_of(version: &str, dir: &Path) -> PathBuf {
        let source = dir.join("image");
        bundle_in(&source, version);
        let dmg = dir.join("update.dmg");
        let output = Command::new(HDIUTIL)
            .args(["create", "-quiet", "-format", "UDRO", "-srcfolder"])
            .arg(&source)
            .arg(&dmg)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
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
                version: Some(version),
            }]
        );
        assert_eq!(unfinished_update(&leftovers, version), None);
        remove_leftovers(leftovers);
        assert!(!staged.exists());
        assert!(version_of(&bundle).contains("0.2.55"));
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
    fn only_hidden_update_folders_of_this_app_count_as_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = bundle_in(dir.path(), "0.2.55");
        for name in [
            ".YouTube Music.app.update-0.2.56-a1",
            ".YouTube Music.app.update-b2",
            "Other.app",
            ".Other.app.update-0.2.56-c3",
        ] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        fs::write(dir.path().join(".YouTube Music.app.update-file"), "").unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path(),
            dir.path().join(".YouTube Music.app.update-0.2.57-d4"),
        )
        .unwrap();

        let mut leftovers = leftover_updates(&bundle);
        leftovers.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            leftovers,
            vec![
                Leftover {
                    path: dir.path().join(".YouTube Music.app.update-0.2.56-a1"),
                    version: Version::parse_semver("0.2.56"),
                },
                Leftover {
                    path: dir.path().join(".YouTube Music.app.update-b2"),
                    version: None,
                },
            ]
        );
        let running = Version::parse_semver("0.2.55").unwrap();
        assert_eq!(
            unfinished_update(&leftovers, running),
            Version::parse_semver("0.2.56")
        );
        remove_leftovers(leftovers);
        assert!(
            elsewhere.path().is_dir(),
            "a linked folder is never followed"
        );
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
    #[ignore = "downloads the v0.2.55 disk image from GitHub and needs gh"]
    fn live_v0_2_55_verified_install_into_a_temporary_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = bundle_in(dir.path(), "0.2.54");
        let gh_path = find_gh().expect("gh on PATH or in Homebrew");
        let verify =
            |target: &release::ProvenanceTarget<'_>| verify_provenance_with_gh(&gh_path, target);
        let source = ReleaseSource {
            client: release::download_client().unwrap(),
            api_base: release::GITHUB_API_BASE,
            download_base: release::GITHUB_RELEASE_DOWNLOAD_BASE,
            enforce_allowlist: true,
            verify_provenance: &verify,
        };
        let version = Version::parse_semver("0.2.55").unwrap();
        let staged = install_bundle(&bundle, version, &source).unwrap();
        swap(&staged, &bundle).unwrap();
        assert!(bundle.join("Contents/Resources").is_dir());
    }
}
