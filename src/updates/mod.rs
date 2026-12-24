//! Release update discovery and install-method detection.
//!
//! Checks `github.com/AksharP5/yt-music-gpui/releases/latest` without following
//! redirects, keeping account cookies off the request and avoiding GitHub's
//! unauthenticated REST API rate limit.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub mod linux;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod macos;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use macos::finish_staged_update;
#[cfg(any(
    windows,
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod release;
#[cfg(any(
    windows,
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod sigstore;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{finish_staged_update, resume_staged_update};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

const LATEST_URL: &str = "https://github.com/AksharP5/yt-music-gpui/releases/latest";
const TAG_PREFIX_HTTPS: &str = "https://github.com/AksharP5/yt-music-gpui/releases/tag/";
const TAG_PREFIX_PATH: &str = "/AksharP5/yt-music-gpui/releases/tag/";

/// Wait until the window and Home have settled before the first background check.
pub const INITIAL_DELAY: Duration = Duration::from_secs(5);
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const INITIAL_BACKOFF: Duration = Duration::from_secs(15 * 60);
const MAX_BACKOFF: Duration = Duration::from_secs(6 * 60 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    pub fn current() -> Self {
        Self::parse_semver(env!("CARGO_PKG_VERSION")).unwrap_or(Self {
            major: 0,
            minor: 0,
            patch: 0,
        })
    }

    /// Parses a strict `X.Y.Z` release number without prerelease suffixes or leading zeros.
    pub fn parse_semver(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let major = parse_component(parts.next()?)?;
        let minor = parse_component(parts.next()?)?;
        let patch = parse_component(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
        })
    }

    /// Parses a stable GitHub release tag of the form `vX.Y.Z`.
    pub fn parse_release_tag(tag: &str) -> Option<Self> {
        Self::parse_semver(tag.strip_prefix('v')?)
    }

    pub fn release_url(self) -> String {
        format!("{TAG_PREFIX_HTTPS}v{self}")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

fn parse_component(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if part.len() > 1 && part.starts_with('0') {
        return None;
    }
    part.parse().ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallKind {
    LinuxHome,
    Package,
    MacApp,
    #[cfg(windows)]
    WindowsFolder,
    Development,
    Other,
}

impl InstallKind {
    pub fn detect() -> Self {
        let Ok(exe) = crate::os::app_exe() else {
            return Self::Other;
        };
        #[cfg(windows)]
        if !is_dev_build_path(&exe) && windows::release_folder(&exe).is_some() {
            return Self::WindowsFolder;
        }
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let has_manifest = home.as_deref().is_some_and(has_safe_home_manifest);
        classify_exe(
            &exe,
            home.as_deref(),
            has_manifest,
            cfg!(target_os = "linux"),
            cfg!(target_os = "macos"),
        )
    }

    pub fn auto_check_supported(self) -> bool {
        self != Self::Development
    }

    pub fn supports_self_update(self) -> bool {
        match self {
            Self::LinuxHome => cfg!(all(target_os = "linux", target_arch = "x86_64")),
            Self::MacApp => cfg!(all(target_os = "macos", target_arch = "aarch64")),
            #[cfg(windows)]
            Self::WindowsFolder => true,
            Self::Package | Self::Development | Self::Other => false,
        }
    }
}

#[cfg(target_os = "linux")]
fn has_safe_home_manifest(home: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let manifest = home.join(".local/share/yt-music-gpui/install-manifest.json");
    let Ok(meta) = std::fs::symlink_metadata(&manifest) else {
        return false;
    };
    meta.file_type().is_file()
        && meta.uid() == unsafe { libc::geteuid() }
        && (meta.mode() & 0o022 == 0)
}

#[cfg(not(target_os = "linux"))]
fn has_safe_home_manifest(_home: &Path) -> bool {
    false
}

fn is_dev_build_path(exe: &Path) -> bool {
    let parts: Vec<_> = exe
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect();
    parts
        .windows(2)
        .any(|pair| pair[0] == "target" && matches!(pair[1], "debug" | "release" | "deps"))
        || parts.windows(3).any(|triple| {
            triple[0] == "target" && matches!(triple[2], "debug" | "release" | "deps")
        })
}

fn classify_exe(
    exe: &Path,
    home: Option<&Path>,
    has_manifest: bool,
    is_linux: bool,
    is_macos: bool,
) -> InstallKind {
    // On Linux, replacing a running executable leaves ` (deleted)` on `/proc/self/exe`.
    let normalized = is_linux
        .then(|| exe.to_str()?.strip_suffix(" (deleted)"))
        .flatten()
        .map(Path::new)
        .unwrap_or(exe);
    if is_dev_build_path(normalized) {
        return InstallKind::Development;
    }
    if is_linux {
        if has_manifest
            && home.is_some_and(|home| normalized == home.join(".local/bin/yt-music-gpui"))
        {
            return InstallKind::LinuxHome;
        }
        if normalized.starts_with("/usr/bin")
            || normalized.starts_with("/usr/local/bin")
            || normalized.starts_with("/opt")
        {
            return InstallKind::Package;
        }
        return InstallKind::Other;
    }
    if is_macos {
        let is_bundle = exe.file_name().and_then(|name| name.to_str()) == Some("yt-music-gpui")
            && exe
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str())
                == Some("MacOS")
            && exe
                .parent()
                .and_then(Path::parent)
                .and_then(|contents| contents.file_name())
                .and_then(|name| name.to_str())
                == Some("Contents")
            && exe
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .and_then(|bundle| bundle.extension())
                .and_then(|ext| ext.to_str())
                == Some("app");
        return if is_bundle {
            InstallKind::MacApp
        } else {
            InstallKind::Other
        };
    }
    InstallKind::Other
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: Version,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate {
        checked: Version,
    },
    Available(ReleaseInfo),
    Installing(ReleaseInfo),
    ReadyToRestart(ReleaseInfo),
    /// Self-update left the installation untouched; keep the release page link available.
    ManualRequired {
        release: ReleaseInfo,
        reason: String,
    },
    Failed(String),
}

/// Why a self-update left the installation untouched, as shown to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallFailure(pub String);

impl From<anyhow::Error> for InstallFailure {
    fn from(error: anyhow::Error) -> Self {
        Self(error.to_string())
    }
}

impl fmt::Display for InstallFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InstallFailure {}

/// Installs an authenticated update for Linux home-folder installs, the macOS app and the
/// Windows release folder.
/// Returns `Err` when the installation was left untouched and manual update is needed.
pub fn install_update(version: Version) -> Result<(), InstallFailure> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        linux::install_release(version)
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        macos::install_release(version)
    }
    #[cfg(windows)]
    {
        windows::install_release(version)
    }
    #[cfg(not(any(
        windows,
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    {
        let _ = version;
        Err(InstallFailure(
            "Automatic installation is only supported for x86_64 Linux home-folder installs, the Apple silicon Mac app and the x86_64 Windows release folder."
                .into(),
        ))
    }
}

/// The yt-dlp to run until the app quits, which an update installed meanwhile doesn't change.
pub fn running_ytdlp(installed: PathBuf) -> PathBuf {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    if InstallKind::detect() == InstallKind::LinuxHome
        && installed.ends_with(".local/share/yt-music-gpui/yt-dlp")
    {
        static RUNNING: OnceLock<PathBuf> = OnceLock::new();
        return RUNNING
            .get_or_init(|| linux::hold_ytdlp(&installed))
            .clone();
    }
    installed
}

/// Says why the app can't install updates itself here, so it offers the release page instead.
/// On Linux, the install itself reports these failures.
pub fn install_blocker() -> Option<String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        macos::install_blocker()
    }
    #[cfg(windows)]
    {
        windows::install_blocker()
    }
    #[cfg(not(any(windows, all(target_os = "macos", target_arch = "aarch64"))))]
    {
        None
    }
}

/// Returns a release whose staged copy never replaced the app. On macOS, also cleans up what
/// earlier updates left beside it; Windows does that as it starts.
pub fn unfinished_update() -> Option<Version> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        macos::remove_leftover_updates()
    }
    #[cfg(windows)]
    {
        windows::unfinished_update()
    }
    #[cfg(not(any(windows, all(target_os = "macos", target_arch = "aarch64"))))]
    {
        None
    }
}

/// The executable to start again after an update.
#[cfg(not(target_os = "macos"))]
pub fn restart_binary() -> Option<PathBuf> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let bin = home.join(".local/bin/yt-music-gpui");
        bin.is_absolute().then_some(bin)
    }
    #[cfg(windows)]
    {
        crate::os::app_exe().ok()
    }
    #[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
    {
        None
    }
}

#[cfg(not(target_os = "macos"))]
static RELAUNCH_PATH: OnceLock<std::sync::Mutex<Option<PathBuf>>> = OnceLock::new();

#[cfg(not(target_os = "macos"))]
pub fn request_relaunch(path: PathBuf) {
    let lock = RELAUNCH_PATH.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(path);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn take_relaunch() -> Option<PathBuf> {
    RELAUNCH_PATH
        .get()?
        .lock()
        .ok()
        .and_then(|mut guard| guard.take())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckError {
    pub message: String,
    pub retry_after: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate,
    Available(ReleaseInfo),
    Failed(CheckError),
}

/// Automatic checks stay off during unit tests and performance harness runs.
pub fn auto_checks_enabled() -> bool {
    !cfg!(test) && std::env::var_os("YTM_PERF_HOME").is_none()
}

pub fn parse_latest_location(location: &str) -> Result<ReleaseInfo> {
    let tag = location
        .strip_prefix(TAG_PREFIX_HTTPS)
        .or_else(|| location.strip_prefix(TAG_PREFIX_PATH))
        .ok_or_else(|| anyhow::anyhow!("Unexpected release redirect target"))?;
    let Some(version) = Version::parse_release_tag(tag) else {
        bail!("Release tag is not a stable version");
    };
    Ok(ReleaseInfo {
        version,
        url: version.release_url(),
    })
}

pub fn evaluate_release(current: Version, latest: ReleaseInfo) -> CheckOutcome {
    if latest.version > current {
        CheckOutcome::Available(latest)
    } else {
        CheckOutcome::UpToDate
    }
}

pub fn next_delay(consecutive_failures: u32, retry_after: Option<Duration>) -> Duration {
    if consecutive_failures == 0 {
        return CHECK_INTERVAL;
    }
    let shift = consecutive_failures.saturating_sub(1).min(5);
    let base = INITIAL_BACKOFF
        .saturating_mul(1_u32 << shift)
        .min(MAX_BACKOFF);
    match retry_after {
        Some(delay) => delay.clamp(base, MAX_BACKOFF),
        None => base,
    }
}

fn parse_retry_after(value: &str) -> Option<Duration> {
    let seconds: u64 = value.trim().parse().ok()?;
    Some(Duration::from_secs(seconds.min(MAX_BACKOFF.as_secs())))
}

pub(super) fn client() -> Result<&'static reqwest::blocking::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(CONNECT_TIMEOUT)
                .timeout(Duration::from_secs(120))
                .user_agent(format!("yt-music-gpui/{}", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(|error| format!("Could not start the update client: {error}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub fn check_latest() -> CheckOutcome {
    let client = match client() {
        Ok(client) => client,
        Err(message) => {
            return CheckOutcome::Failed(CheckError {
                message,
                retry_after: None,
            });
        }
    };
    check_latest_from_impl(
        client,
        LATEST_URL,
        Version::current(),
        Some(REQUEST_TIMEOUT),
    )
}

#[cfg(test)]
pub(crate) fn check_latest_from(
    client: &reqwest::blocking::Client,
    url: &str,
    current: Version,
) -> CheckOutcome {
    check_latest_from_impl(client, url, current, None)
}

fn check_latest_from_impl(
    client: &reqwest::blocking::Client,
    url: &str,
    current: Version,
    timeout: Option<Duration>,
) -> CheckOutcome {
    let mut request = client.get(url).header(reqwest::header::ACCEPT, "text/html");
    if let Some(timeout) = timeout {
        request = request.timeout(timeout);
    }
    let response = match request.send() {
        Ok(response) => response,
        Err(error) => {
            let message = if error.is_timeout() {
                "Update check timed out.".into()
            } else {
                "Could not reach GitHub to check for updates.".into()
            };
            return CheckOutcome::Failed(CheckError {
                message,
                retry_after: None,
            });
        }
    };
    let status = response.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
    {
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_retry_after);
        return CheckOutcome::Failed(CheckError {
            message: format!(
                "GitHub temporarily refused the update check ({}).",
                status.as_u16()
            ),
            retry_after,
        });
    }
    if !status.is_redirection() {
        return CheckOutcome::Failed(CheckError {
            message: format!("Unexpected response from GitHub ({}).", status.as_u16()),
            retry_after: None,
        });
    }
    let Some(location) = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
    else {
        return CheckOutcome::Failed(CheckError {
            message: "GitHub did not return a release version.".into(),
            retry_after: None,
        });
    };
    match parse_latest_location(location) {
        Ok(release) => evaluate_release(current, release),
        Err(error) => CheckOutcome::Failed(CheckError {
            message: format!("Could not read the latest release: {error}."),
            retry_after: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn v(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
        }
    }

    fn serve_once(response: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(response.as_bytes());
            }
        });
        format!("http://{addr}/releases/latest")
    }

    fn test_client() -> reqwest::blocking::Client {
        reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(2))
            .no_proxy()
            .build()
            .unwrap()
    }

    #[test]
    fn parses_strict_stable_versions_and_tags() {
        assert_eq!(Version::parse_semver("0.2.53"), Some(v(0, 2, 53)));
        assert_eq!(Version::parse_release_tag("v0.2.54"), Some(v(0, 2, 54)));
        assert_eq!(Version::parse_release_tag("v1.0.0"), Some(v(1, 0, 0)));
        assert!(v(0, 2, 54) > v(0, 2, 53));
        assert!(v(0, 10, 0) > v(0, 2, 99));

        for bad in [
            "0.2.54",
            "v0.2",
            "v0.2.54.1",
            "v0.2.54-rc.1",
            "v0.2.54+build",
            "v01.2.3",
            "v0.02.3",
            "v+0.2.3",
            "v",
            "",
        ] {
            assert_eq!(Version::parse_release_tag(bad), None, "tag={bad}");
        }
    }

    #[test]
    fn validates_exact_repo_redirect_location() {
        let info =
            parse_latest_location("https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.54")
                .unwrap();
        assert_eq!(info.version, v(0, 2, 54));
        assert_eq!(
            info.url,
            "https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.54"
        );

        let relative =
            parse_latest_location("/AksharP5/yt-music-gpui/releases/tag/v0.3.0").unwrap();
        assert_eq!(relative.version, v(0, 3, 0));
        assert_eq!(
            relative.url,
            "https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.3.0"
        );

        for bad in [
            "http://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.54",
            "https://evil.example/AksharP5/yt-music-gpui/releases/tag/v0.2.54",
            "https://github.com/other/yt-music-gpui/releases/tag/v0.2.54",
            "https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.54?foo=bar",
            "https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.54#frag",
            "https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.54/",
            "https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.54-beta.1",
            "https://github.com/AksharP5/yt-music-gpui/releases",
        ] {
            assert!(parse_latest_location(bad).is_err(), "location={bad}");
        }
    }

    #[test]
    fn rejects_downgrades_and_equal_versions() {
        let current = v(0, 2, 53);
        let newer = ReleaseInfo {
            version: v(0, 2, 54),
            url: v(0, 2, 54).release_url(),
        };
        let same = ReleaseInfo {
            version: v(0, 2, 53),
            url: v(0, 2, 53).release_url(),
        };
        let older = ReleaseInfo {
            version: v(0, 2, 52),
            url: v(0, 2, 52).release_url(),
        };
        assert_eq!(
            evaluate_release(current, newer.clone()),
            CheckOutcome::Available(newer)
        );
        assert_eq!(evaluate_release(current, same), CheckOutcome::UpToDate);
        assert_eq!(evaluate_release(current, older), CheckOutcome::UpToDate);
    }

    #[test]
    fn backoff_scales_and_respects_retry_after() {
        assert_eq!(next_delay(0, None), CHECK_INTERVAL);
        assert_eq!(next_delay(1, None), Duration::from_secs(15 * 60));
        assert_eq!(next_delay(2, None), Duration::from_secs(30 * 60));
        assert_eq!(next_delay(3, None), Duration::from_secs(60 * 60));
        assert_eq!(next_delay(10, None), MAX_BACKOFF);
        assert_eq!(
            next_delay(1, Some(Duration::from_secs(3600))),
            Duration::from_secs(3600)
        );
        assert_eq!(
            next_delay(1, Some(Duration::from_secs(60))),
            Duration::from_secs(15 * 60)
        );
    }

    #[test]
    fn classifies_install_paths() {
        let home = Path::new("/home/akshar");
        assert_eq!(
            classify_exe(
                Path::new("/home/akshar/.local/bin/yt-music-gpui"),
                Some(home),
                true,
                true,
                false
            ),
            InstallKind::LinuxHome
        );
        assert_eq!(
            classify_exe(
                Path::new("/home/akshar/.local/bin/yt-music-gpui"),
                Some(home),
                false,
                true,
                false
            ),
            InstallKind::Other
        );
        assert_eq!(
            classify_exe(
                Path::new("/home/akshar/.local/bin/yt-music-gpui (deleted)"),
                Some(home),
                true,
                true,
                false
            ),
            InstallKind::LinuxHome
        );
        assert_eq!(
            classify_exe(
                Path::new("/usr/bin/yt-music-gpui"),
                Some(home),
                true,
                true,
                false
            ),
            InstallKind::Package
        );
        assert_eq!(
            classify_exe(
                Path::new("/home/akshar/Work/yt-music-gpui/target/release/yt-music-gpui"),
                Some(home),
                true,
                true,
                false
            ),
            InstallKind::Development
        );
        assert_eq!(
            classify_exe(
                Path::new("/Applications/YouTube Music.app/Contents/MacOS/yt-music-gpui"),
                Some(home),
                false,
                false,
                true
            ),
            InstallKind::MacApp
        );
        assert!(!InstallKind::Development.auto_check_supported());
        assert!(InstallKind::LinuxHome.auto_check_supported());
        assert!(InstallKind::Package.auto_check_supported());
        assert!(InstallKind::MacApp.auto_check_supported());
    }

    #[test]
    fn check_latest_handles_redirect_up_to_date_rate_limit_and_invalid_responses() {
        let client = test_client();

        let url = serve_once(
            "HTTP/1.1 302 Found\r\nLocation: https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.54\r\nContent-Length: 0\r\n\r\n",
        );
        assert_eq!(
            check_latest_from(&client, &url, v(0, 2, 53)),
            CheckOutcome::Available(ReleaseInfo {
                version: v(0, 2, 54),
                url: "https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.54".into(),
            })
        );

        let url = serve_once(
            "HTTP/1.1 302 Found\r\nLocation: https://github.com/AksharP5/yt-music-gpui/releases/tag/v0.2.52\r\nContent-Length: 0\r\n\r\n",
        );
        assert_eq!(
            check_latest_from(&client, &url, v(0, 2, 53)),
            CheckOutcome::UpToDate
        );

        let url = serve_once(
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1800\r\nContent-Length: 0\r\n\r\n",
        );
        match check_latest_from(&client, &url, v(0, 2, 53)) {
            CheckOutcome::Failed(error) => {
                assert_eq!(error.retry_after, Some(Duration::from_secs(1800)));
                assert!(error.message.contains("429"));
            }
            other => panic!("expected Failed, got {other:?}"),
        }

        let url = serve_once(
            "HTTP/1.1 302 Found\r\nLocation: https://evil.example/AksharP5/yt-music-gpui/releases/tag/v9.9.9\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(matches!(
            check_latest_from(&client, &url, v(0, 2, 53)),
            CheckOutcome::Failed(_)
        ));

        let url = serve_once("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        assert!(matches!(
            check_latest_from(&client, &url, v(0, 2, 53)),
            CheckOutcome::Failed(_)
        ));
    }

    #[test]
    #[ignore = "checks public github.com/AksharP5/yt-music-gpui/releases/latest without an account"]
    fn live_github_latest_release_check() {
        let client = client().unwrap();
        let outcome = check_latest_from(client, LATEST_URL, v(0, 0, 1));
        match outcome {
            CheckOutcome::Available(release) => {
                assert!(
                    release.version >= v(0, 2, 53),
                    "unexpected tag {}",
                    release.version
                );
                assert_eq!(release.url, release.version.release_url());
            }
            other => panic!("expected Available release from GitHub, got {other:?}"),
        }
    }
}
