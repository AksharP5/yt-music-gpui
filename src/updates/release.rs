//! Downloads one asset of a GitHub release and checks it before any install uses it.
//!
//! Resolves the release tag to its commit (peeling annotated tags), verifies
//! the published SHA-256 digest and a signed Sigstore SLSA v1 build provenance
//! attestation natively in Rust. There is no checksum-only fallback.

use super::{
    InstallFailure, Version,
    sigstore::{self, ExpectedProvenance},
};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::{CString, OsStr},
    fs,
    io::Read,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Component, PathBuf},
};

pub(super) const GITHUB_API_BASE: &str = "https://api.github.com/repos/AksharP5/yt-music-gpui";
pub(super) const GITHUB_RELEASE_DOWNLOAD_BASE: &str =
    "https://github.com/AksharP5/yt-music-gpui/releases/download";

const ALLOWED_DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

const MAX_REDIRECTS: usize = 5;
const MAX_TAG_PEELS: usize = 4;
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// Pauses before each retry of a download that failed on a network error,
/// HTTP 408, 429 or 5xx. Each attempt keeps the request timeout and size cap.
const DOWNLOAD_RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) const BINARY_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

const MAX_METADATA_BYTES: usize = 2_000_000;

fn is_hex_len(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn is_sha256_hex(value: &str) -> bool {
    is_hex_len(value, 64)
}

fn is_git_sha_hex(value: &str) -> bool {
    is_hex_len(value, 40)
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

pub(super) fn path_to_cstr(os: &OsStr) -> Result<CString> {
    CString::new(os.as_bytes()).map_err(|_| anyhow!("Path contains an embedded NUL byte"))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) fn stat_fd(fd: i32) -> io::Result<libc::stat> {
    let mut info: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut info) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn is_safe_dir_stat(info: &libc::stat, euid: u32) -> bool {
    let uid_ok = info.st_uid == 0 || info.st_uid == euid;
    let writable_by_others = (info.st_mode & 0o022) != 0;
    let sticky_root = info.st_uid == 0 && (info.st_mode & libc::S_ISVTX) != 0;
    uid_ok && (!writable_by_others || sticky_root)
}

/// Anchors every read and atomic write to a checked directory descriptor.
/// `O_NOFOLLOW` rejects redirected parents, and holding the descriptor prevents
/// concurrent renames from redirecting subsequent file operations.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) fn open_safe_dir(path: &Path, create: bool) -> Result<OwnedFd> {
    if !path.is_absolute() {
        bail!("Install directories must be absolute: {}", path.display());
    }
    let euid = unsafe { libc::geteuid() };
    let root = CString::new("/").map_err(|_| anyhow!("invalid root path"))?;
    let root_fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        return Err(io::Error::last_os_error()).context("Could not open /");
    }
    let mut fd = unsafe { OwnedFd::from_raw_fd(root_fd) };
    let mut current = PathBuf::from("/");

    for component in path.components() {
        match component {
            Component::RootDir => continue,
            Component::CurDir => continue,
            Component::ParentDir | Component::Prefix(_) => {
                bail!(
                    "Install directories must not contain ..: {}",
                    path.display()
                );
            }
            Component::Normal(part) => {
                current.push(part);
                let cname = path_to_cstr(part)?;
                if create {
                    let rc = unsafe { libc::mkdirat(fd.as_raw_fd(), cname.as_ptr(), 0o755) };
                    if rc != 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::AlreadyExists {
                            return Err(error).with_context(|| {
                                format!("Could not create directory {}", current.display())
                            });
                        }
                    }
                }
                let child_fd = unsafe {
                    libc::openat(
                        fd.as_raw_fd(),
                        cname.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if child_fd < 0 {
                    let error = io::Error::last_os_error();
                    return Err(error).with_context(|| {
                        format!("Unsafe or missing directory: {}", current.display())
                    });
                }
                fd = unsafe { OwnedFd::from_raw_fd(child_fd) };
                let info = stat_fd(fd.as_raw_fd())?;
                if !is_safe_dir_stat(&info, euid) {
                    bail!(
                        "Unsafe install directory permissions or owner: {}",
                        current.display()
                    );
                }
            }
        }
    }
    Ok(fd)
}

pub(super) fn download_client() -> Result<&'static reqwest::blocking::Client> {
    static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
                .timeout(DOWNLOAD_REQUEST_TIMEOUT)
                .user_agent(format!("yt-music-gpui/{}", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(|error| format!("Could not initialize update download client: {error}"))
        })
        .as_ref()
        .map_err(|message| anyhow!("{message}"))
}

/// The timeout covers the whole body, so give a release asset time to arrive at 100 KB/s.
fn download_timeout(max_bytes: usize) -> Duration {
    DOWNLOAD_REQUEST_TIMEOUT.max(Duration::from_secs(max_bytes as u64 / 100_000))
}

fn validate_allowed_url(url: &reqwest::Url) -> Result<()> {
    if url.scheme() != "https" {
        bail!("Refusing non-HTTPS update URL");
    }
    let Some(host) = url.host_str() else {
        bail!("Update URL is missing a host");
    };
    if !ALLOWED_DOWNLOAD_HOSTS.contains(&host) {
        bail!("Refusing update download from unexpected host: {host}");
    }
    Ok(())
}

fn read_limited<R: Read>(mut reader: R, max_bytes: usize) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut limited = reader.by_ref().take((max_bytes as u64).saturating_add(1));
    limited.read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        bail!("Downloaded file exceeded size limit ({max_bytes} bytes)");
    }
    Ok(buf)
}

fn download_bytes(
    client: &reqwest::blocking::Client,
    initial_url: &str,
    accept: Option<&str>,
    max_bytes: usize,
    enforce_allowlist: bool,
) -> Result<Vec<u8>> {
    download_with_retries(
        client,
        initial_url,
        accept,
        max_bytes,
        enforce_allowlist,
        &DOWNLOAD_RETRY_DELAYS,
    )
}

/// How a download attempt failed: `Retry` when repeating it may succeed.
enum AttemptError {
    Retry(anyhow::Error),
    Fail(anyhow::Error),
}

impl From<anyhow::Error> for AttemptError {
    fn from(error: anyhow::Error) -> Self {
        Self::Fail(error)
    }
}

fn download_with_retries(
    client: &reqwest::blocking::Client,
    initial_url: &str,
    accept: Option<&str>,
    max_bytes: usize,
    enforce_allowlist: bool,
    retry_delays: &[Duration],
) -> Result<Vec<u8>> {
    let mut delays = retry_delays.iter();
    loop {
        match download_once(client, initial_url, accept, max_bytes, enforce_allowlist) {
            Ok(bytes) => return Ok(bytes),
            Err(AttemptError::Retry(error)) => {
                let Some(&delay) = delays.next() else {
                    return Err(error);
                };
                std::thread::sleep(delay);
            }
            Err(AttemptError::Fail(error)) => return Err(error),
        }
    }
}

fn download_once(
    client: &reqwest::blocking::Client,
    initial_url: &str,
    accept: Option<&str>,
    max_bytes: usize,
    enforce_allowlist: bool,
) -> Result<Vec<u8>, AttemptError> {
    let mut url = reqwest::Url::parse(initial_url).context("Invalid download URL")?;
    for _ in 0..=MAX_REDIRECTS {
        if enforce_allowlist {
            validate_allowed_url(&url)?;
        }
        let mut request = client.get(url.clone()).timeout(download_timeout(max_bytes));
        if let Some(accept) = accept {
            request = request.header(reqwest::header::ACCEPT, accept);
        }
        let response = request.send().map_err(|error| {
            let retry = !error.is_builder();
            let error = anyhow!(error).context(format!(
                "Download request failed for {}",
                url.host_str().unwrap_or("host")
            ));
            if retry {
                AttemptError::Retry(error)
            } else {
                AttemptError::Fail(error)
            }
        })?;
        let status = response.status();
        if status.is_redirection() {
            let Some(location) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
            else {
                return Err(anyhow!("Redirect response missing Location header").into());
            };
            url = url.join(location).context("Invalid redirect URL")?;
            continue;
        }
        if !status.is_success() {
            let error = anyhow!(
                "GitHub returned HTTP {} while downloading the update",
                status.as_u16()
            );
            let transient = status.is_server_error()
                || status == reqwest::StatusCode::REQUEST_TIMEOUT
                || status == reqwest::StatusCode::TOO_MANY_REQUESTS;
            return Err(if transient {
                AttemptError::Retry(error)
            } else {
                AttemptError::Fail(error)
            });
        }
        if let Some(len) = response.content_length()
            && len > max_bytes as u64
        {
            return Err(anyhow!("Update asset exceeds maximum allowed size").into());
        }
        // A connection that drops mid-body is worth retrying; the size limit is not.
        return read_limited(response, max_bytes).map_err(|error| {
            if error.is::<std::io::Error>() {
                AttemptError::Retry(error.context("Download was interrupted"))
            } else {
                AttemptError::Fail(error)
            }
        });
    }
    Err(anyhow!("Too many redirects while downloading update").into())
}

#[derive(Deserialize)]
struct GitRefResponse {
    object: GitObjectRef,
}

#[derive(Deserialize)]
struct GitObjectRef {
    sha: String,
    #[serde(rename = "type")]
    object_type: String,
}

fn resolve_tag_commit_from(
    client: &reqwest::blocking::Client,
    api_base: &str,
    version: Version,
    enforce_allowlist: bool,
) -> Result<String> {
    let ref_url = format!("{api_base}/git/ref/tags/v{version}");
    let body = download_bytes(
        client,
        &ref_url,
        Some("application/vnd.github+json"),
        MAX_METADATA_BYTES,
        enforce_allowlist,
    )?;
    let mut object = serde_json::from_slice::<GitRefResponse>(&body)
        .context("Invalid GitHub git ref response")?
        .object;
    for _ in 0..MAX_TAG_PEELS {
        if !is_git_sha_hex(&object.sha) {
            bail!("Invalid git object SHA from GitHub");
        }
        if object.object_type == "commit" {
            return Ok(object.sha);
        }
        if object.object_type != "tag" {
            bail!(
                "Release tag points to unsupported git object type: {}",
                object.object_type
            );
        }
        let tag_url = format!("{api_base}/git/tags/{}", object.sha);
        let tag_body = download_bytes(
            client,
            &tag_url,
            Some("application/vnd.github+json"),
            MAX_METADATA_BYTES,
            enforce_allowlist,
        )?;
        object = serde_json::from_slice::<GitRefResponse>(&tag_body)
            .context("Invalid GitHub annotated tag response")?
            .object;
    }
    bail!("Annotated release tag exceeded maximum peeling depth");
}

fn parse_sha256_file(contents: &[u8], expected_name: &str) -> Result<String> {
    let text = std::str::from_utf8(contents).context("Release .sha256 file is not UTF-8")?;
    let mut matches = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(sum), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if name == expected_name {
            matches.push(sum);
        }
    }
    if matches.len() != 1 {
        bail!("Expected exactly one checksum entry for {expected_name}");
    }
    let checksum = matches[0];
    if !is_sha256_hex(checksum) {
        bail!("Invalid SHA-256 checksum format in .sha256 file");
    }
    Ok(checksum.to_owned())
}

#[derive(Deserialize)]
struct AttestationsApiPresence {
    attestations: Vec<serde_json::Value>,
}

fn ensure_attestations_present(api_json: &[u8]) -> Result<()> {
    let parsed: AttestationsApiPresence =
        serde_json::from_slice(api_json).context("Invalid GitHub attestations response")?;
    if parsed.attestations.is_empty() {
        bail!("No signed build provenance attestations were published for this release archive");
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn is_safe_executable(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(name) = path.file_name() else {
        return false;
    };
    let Ok(dir_fd) = open_safe_dir(parent, false) else {
        return false;
    };
    let Ok(cname) = path_to_cstr(name) else {
        return false;
    };
    let mut info: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir_fd.as_raw_fd(), cname.as_ptr(), &mut info, 0) } != 0 {
        return false;
    }
    let euid = unsafe { libc::geteuid() };
    let is_reg = (info.st_mode & libc::S_IFMT) == libc::S_IFREG;
    let owner_ok = info.st_uid == 0 || info.st_uid == euid;
    let not_writable = (info.st_mode & 0o022) == 0;
    let executable = (info.st_mode & 0o111) != 0;
    is_reg && owner_ok && not_writable && executable
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) fn find_safe_tool_on_path(tool_name: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path_env?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(tool_name))
        .find(|candidate| is_safe_executable(candidate))
}

pub(super) fn run_command_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> Result<std::process::Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .context("Could not start verification process")?;
    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Missing child stdout"))?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Missing child stderr"))?;
    let stdout_thread =
        std::thread::spawn(move || read_limited(&mut stdout_pipe, MAX_METADATA_BYTES));
    let stderr_thread =
        std::thread::spawn(move || read_limited(&mut stderr_pipe, MAX_METADATA_BYTES));

    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            bail!("Verification command timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let stdout = stdout_thread
        .join()
        .map_err(|_| anyhow!("stdout reader panicked"))??;
    let stderr = stderr_thread
        .join()
        .map_err(|_| anyhow!("stderr reader panicked"))??;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

pub(super) struct ProvenanceTarget<'a> {
    pub(super) bundle_bytes: &'a [u8],
    pub(super) version: Version,
    pub(super) commit_sha: &'a str,
    pub(super) archive_name: &'a str,
    pub(super) archive_sha256: &'a str,
}

pub(super) fn verify_provenance_native(target: &ProvenanceTarget<'_>) -> Result<()> {
    sigstore::verify_provenance_bundle(
        target.bundle_bytes,
        &ExpectedProvenance {
            version: target.version,
            commit_sha: target.commit_sha,
            archive_name: target.archive_name,
            archive_sha256: target.archive_sha256,
        },
    )
}

pub(super) type VerifyProvenanceFn<'a> = &'a dyn Fn(&ProvenanceTarget<'_>) -> Result<()>;

pub(super) struct ReleaseSource<'a> {
    pub(super) client: &'a reqwest::blocking::Client,
    pub(super) api_base: &'a str,
    pub(super) download_base: &'a str,
    pub(super) enforce_allowlist: bool,
    pub(super) verify_provenance: VerifyProvenanceFn<'a>,
}

impl ReleaseSource<'_> {
    /// Saves the asset as `stage/asset_name` and returns its bytes once its checksum and provenance match.
    pub(super) fn download_verified(
        &self,
        stage: &Path,
        version: Version,
        asset_name: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let commit_sha =
            resolve_tag_commit_from(self.client, self.api_base, version, self.enforce_allowlist)?;
        let asset_url = format!("{}/v{version}/{asset_name}", self.download_base);
        let sha_url = format!("{asset_url}.sha256");

        let asset_bytes = download_bytes(
            self.client,
            &asset_url,
            None,
            max_bytes,
            self.enforce_allowlist,
        )?;
        let sha_bytes = download_bytes(
            self.client,
            &sha_url,
            None,
            MAX_METADATA_BYTES,
            self.enforce_allowlist,
        )?;
        let expected_sha256 = parse_sha256_file(&sha_bytes, asset_name)?;
        let actual_sha256 = sha256_hex(&asset_bytes);
        if actual_sha256 != expected_sha256 {
            bail!("Downloaded release file failed SHA-256 verification");
        }

        let attestations_url = format!("{}/attestations/sha256:{actual_sha256}", self.api_base);
        let attestations_json = download_bytes(
            self.client,
            &attestations_url,
            Some("application/vnd.github+json"),
            MAX_METADATA_BYTES,
            self.enforce_allowlist,
        )?;
        ensure_attestations_present(&attestations_json)?;

        (self.verify_provenance)(&ProvenanceTarget {
            bundle_bytes: &attestations_json,
            version,
            commit_sha: &commit_sha,
            archive_name: asset_name,
            archive_sha256: &actual_sha256,
        })?;

        let asset_path = stage.join(asset_name);
        fs::write(&asset_path, &asset_bytes)?;
        Ok(asset_bytes)
    }
}

pub(super) fn install_failure(error: anyhow::Error) -> InstallFailure {
    error
        .downcast::<InstallFailure>()
        .unwrap_or_else(|error| InstallFailure::Other(error.to_string()))
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn release_archives_have_time_to_download_on_a_slow_connection() {
        // reqwest's timeout covers the body: a 15 MB archive needs 150 s at 100 KB/s.
        assert_eq!(download_timeout(15_000_000), Duration::from_secs(150));
        assert_eq!(
            download_timeout(MAX_METADATA_BYTES),
            DOWNLOAD_REQUEST_TIMEOUT
        );
    }

    /// Serves one scripted raw HTTP response per connection, in order, and
    /// counts the requests it answered.
    fn scripted_server(
        responses: Vec<Vec<u8>>,
    ) -> io::Result<(String, std::sync::Arc<std::sync::atomic::AtomicUsize>)> {
        use std::{
            io::Write as _,
            net::TcpListener,
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
        };
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/asset", listener.local_addr()?);
        let served = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&served);
        std::thread::spawn(move || {
            for (mut stream, response) in listener.incoming().flatten().zip(responses) {
                let mut request = Vec::new();
                let mut buf = [0_u8; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    let Ok(n @ 1..) = stream.read(&mut buf) else {
                        break;
                    };
                    request.extend_from_slice(&buf[..n]);
                }
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = stream.write_all(&response);
            }
        });
        Ok((url, served))
    }

    fn response(status: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn fetch(url: &str, max_bytes: usize, enforce_allowlist: bool) -> Result<Vec<u8>> {
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()?;
        download_with_retries(
            &client,
            url,
            None,
            max_bytes,
            enforce_allowlist,
            &[Duration::ZERO; DOWNLOAD_RETRY_DELAYS.len()],
        )
    }

    fn served(counter: &std::sync::atomic::AtomicUsize) -> usize {
        counter.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    fn downloads_retry_through_server_errors_rate_limits_and_dropped_connections() {
        let (url, count) = scripted_server(vec![
            response("503 Service Unavailable", b""),
            response("429 Too Many Requests", b""),
            response("200 OK", b"release"),
        ])
        .unwrap();
        assert_eq!(fetch(&url, 1_000, false).unwrap(), b"release");
        assert_eq!(served(&count), 3);

        // The connection closes after 3 of the promised 7 bytes.
        let (url, count) = scripted_server(vec![
            b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nrel".to_vec(),
            response("200 OK", b"release"),
        ])
        .unwrap();
        assert_eq!(fetch(&url, 1_000, false).unwrap(), b"release");
        assert_eq!(served(&count), 2);
    }

    #[test]
    fn downloads_give_up_after_two_retries() {
        let (url, count) = scripted_server(vec![
            response("502 Bad Gateway", b""),
            response("500 Internal Server Error", b""),
            response("504 Gateway Timeout", b""),
            response("200 OK", b"too late"),
        ])
        .unwrap();
        let error = fetch(&url, 1_000, false).unwrap_err();
        assert!(error.to_string().contains("HTTP 504"), "{error:#}");
        assert_eq!(served(&count), 3);
    }

    #[test]
    fn downloads_do_not_retry_client_errors_size_limits_or_blocked_hosts() {
        let (url, count) = scripted_server(vec![
            response("404 Not Found", b""),
            response("200 OK", b"release"),
        ])
        .unwrap();
        let error = fetch(&url, 1_000, false).unwrap_err();
        assert!(error.to_string().contains("HTTP 404"), "{error:#}");
        assert_eq!(served(&count), 1);

        let (url, count) = scripted_server(vec![
            response("200 OK", b"oversized"),
            response("200 OK", b"oversized"),
        ])
        .unwrap();
        assert!(fetch(&url, 4, false).is_err());
        assert_eq!(served(&count), 1);

        // The allowlist refuses loopback HTTP before any request is sent.
        let (url, count) = scripted_server(vec![response("200 OK", b"release")]).unwrap();
        let error = fetch(&url, 1_000, true).unwrap_err();
        assert!(error.to_string().contains("non-HTTPS"), "{error:#}");
        assert_eq!(served(&count), 0);
    }

    fn dir(uid: u32, gid: libc::gid_t, mode: libc::mode_t) -> libc::stat {
        let mut info: libc::stat = unsafe { std::mem::zeroed() };
        info.st_uid = uid;
        info.st_gid = gid;
        info.st_mode = libc::S_IFDIR | mode;
        info
    }

    #[test]
    fn only_the_owner_and_root_may_change_trusted_folders() {
        let me = 501;
        assert!(is_safe_dir_stat(&dir(me, 20, 0o755), me));
        assert!(is_safe_dir_stat(&dir(0, 0, 0o755), me));
        assert!(!is_safe_dir_stat(&dir(502, 20, 0o755), me));
        assert!(!is_safe_dir_stat(&dir(me, 20, 0o775), me));
        assert!(!is_safe_dir_stat(&dir(me, 20, 0o777), me));
        assert!(is_safe_dir_stat(&dir(0, 0, 0o1777), me));
    }
}
