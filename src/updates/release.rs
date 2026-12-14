//! Downloads one asset of a GitHub release and checks it before any install uses it.
//!
//! Resolves the release tag to its commit (peeling annotated tags), verifies
//! the published SHA-256 digest and a signed GitHub build provenance
//! attestation via an isolated unauthenticated `gh attestation verify` run.
//! There is no checksum-only fallback.

use super::{InstallFailure, Version};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::{CString, OsStr},
    fs,
    io::{self, Read},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::ffi::OsStrExt,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

pub(super) const GH_REQUIRED: &str =
    "Install GitHub CLI (gh) for verified in-app updates, or update from the release page.";

const REPO_SLUG: &str = "AksharP5/yt-music-gpui";
const REPO_URI: &str = "https://github.com/AksharP5/yt-music-gpui";
const SIGNER_WORKFLOW: &str = "AksharP5/yt-music-gpui/.github/workflows/release.yml";
const OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";
const PREDICATE_TYPE: &str = "https://slsa.dev/provenance/v1";
const RUNNER_ENV_GITHUB_HOSTED: &str = "github-hosted";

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
pub(super) const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(30);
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

pub(super) fn stat_fd(fd: i32) -> io::Result<libc::stat> {
    let mut info: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut info) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn is_safe_dir_stat(info: &libc::stat, euid: u32, path: &Path) -> bool {
    let uid_ok = info.st_uid == 0 || info.st_uid == euid;
    let group_writable = (info.st_mode & 0o020) != 0 && !admin_may_write(info.st_gid, path);
    let writable_by_others = group_writable || (info.st_mode & 0o002) != 0;
    let sticky_root = info.st_uid == 0 && (info.st_mode & libc::S_ISVTX) != 0;
    uid_ok && (!writable_by_others || sticky_root)
}

/// Where Homebrew installs on Apple silicon and Intel Macs.
#[cfg(target_os = "macos")]
pub(super) const HOMEBREW_PREFIXES: [&str; 2] = ["/opt/homebrew", "/usr/local"];

/// Homebrew makes its folders writable by the `admin` group, whose members can already act as
/// root, so inside Homebrew's prefixes a folder only that group can also change still counts.
/// Paths reach here component by component without following links.
#[cfg(target_os = "macos")]
fn admin_may_write(gid: libc::gid_t, path: &Path) -> bool {
    const MACOS_ADMIN_GID: libc::gid_t = 80;
    gid == MACOS_ADMIN_GID
        && HOMEBREW_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

#[cfg(not(target_os = "macos"))]
fn admin_may_write(_gid: libc::gid_t, _path: &Path) -> bool {
    false
}

/// Anchors every read and atomic write to a checked directory descriptor.
/// `O_NOFOLLOW` rejects redirected parents, and holding the descriptor prevents
/// concurrent renames from redirecting subsequent file operations.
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
                if !is_safe_dir_stat(&info, euid, &current) {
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

/// Gives the macOS disk image time to arrive at 100 KB/s, and other files the usual limit.
fn download_timeout(max_bytes: usize) -> Duration {
    if cfg!(target_os = "macos") {
        DOWNLOAD_REQUEST_TIMEOUT.max(Duration::from_secs(max_bytes as u64 / 100_000))
    } else {
        DOWNLOAD_REQUEST_TIMEOUT
    }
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
    let mut url = reqwest::Url::parse(initial_url).context("Invalid download URL")?;
    for _ in 0..=MAX_REDIRECTS {
        if enforce_allowlist {
            validate_allowed_url(&url)?;
        }
        let mut request = client.get(url.clone()).timeout(download_timeout(max_bytes));
        if let Some(accept) = accept {
            request = request.header(reqwest::header::ACCEPT, accept);
        }
        let response = request.send().with_context(|| {
            format!(
                "Download request failed for {}",
                url.host_str().unwrap_or("host")
            )
        })?;
        let status = response.status();
        if status.is_redirection() {
            let Some(location) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
            else {
                bail!("Redirect response missing Location header");
            };
            url = url.join(location).context("Invalid redirect URL")?;
            continue;
        }
        if !status.is_success() {
            bail!(
                "GitHub returned HTTP {} while downloading update metadata",
                status.as_u16()
            );
        }
        if let Some(len) = response.content_length()
            && len > max_bytes as u64
        {
            bail!("Update asset exceeds maximum allowed size");
        }
        return read_limited(response, max_bytes);
    }
    bail!("Too many redirects while downloading update");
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
struct AttestationsApiResponse {
    attestations: Vec<AttestationRecord>,
}

#[derive(Deserialize)]
struct AttestationRecord {
    bundle: serde_json::Value,
}

fn extract_attestation_jsonl(api_json: &[u8]) -> Result<Vec<u8>> {
    let parsed: AttestationsApiResponse =
        serde_json::from_slice(api_json).context("Invalid GitHub attestations response")?;
    if parsed.attestations.is_empty() {
        bail!("No signed build provenance attestations were published for this release archive");
    }
    let mut out = Vec::new();
    for record in &parsed.attestations {
        serde_json::to_writer(&mut out, &record.bundle)?;
        out.push(b'\n');
    }
    Ok(out)
}

pub(super) fn is_safe_executable(path: &Path) -> bool {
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

fn is_mise_shim(path: &Path) -> Option<PathBuf> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_symlink() {
        return None;
    }
    let resolved = fs::canonicalize(path).ok()?;
    let is_mise = resolved
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name == "mise");
    (is_mise && is_safe_executable(&resolved)).then_some(resolved)
}

fn resolve_mise_tool(
    mise_path: &Path,
    tool_name: &str,
    path_env: Option<&OsStr>,
) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)?;
    if !home.is_absolute() {
        return None;
    }
    let mut command = Command::new(mise_path);
    command
        .env_clear()
        .current_dir(&home)
        .env("HOME", &home)
        .env("MISE_YES", "0")
        .env("NO_COLOR", "1");
    if let Some(path_env) = path_env {
        command.env("PATH", path_env);
    }
    for var in [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "MISE_CONFIG_DIR",
        "MISE_DATA_DIR",
        "MISE_STATE_DIR",
        "MISE_CACHE_DIR",
    ] {
        if let Some(value) = std::env::var_os(var)
            && !value.is_empty()
        {
            command.env(var, value);
        }
    }
    command.arg("which").arg(tool_name);
    let output = run_command_with_timeout(command, BINARY_CHECK_TIMEOUT).ok()?;
    if !output.status.success() {
        return None;
    }
    let line = std::str::from_utf8(&output.stdout)
        .ok()?
        .lines()
        .next()?
        .trim();
    if line.is_empty() {
        return None;
    }
    let resolved = PathBuf::from(line);
    if !resolved.is_absolute()
        || !is_safe_executable(&resolved)
        || is_mise_shim(&resolved).is_some()
    {
        return None;
    }
    Some(resolved)
}

/// Finds a trusted `gh` executable on `PATH`.
///
/// Prefers a direct binary over a `mise` shim. When only a `mise` shim is on
/// `PATH` (for example in a desktop launcher session), resolves the underlying
/// `gh` binary first so provenance verification can still run `gh` with an
/// isolated temporary `HOME` and `XDG_CONFIG_HOME` without triggering `mise`
/// config trust errors.
pub(super) fn find_safe_gh(path_env: Option<&OsStr>) -> Option<PathBuf> {
    let mut mise_shim = None;
    for dir in std::env::split_paths(path_env?).filter(|dir| dir.is_absolute()) {
        let candidate = dir.join("gh");
        if !is_safe_executable(&candidate) {
            continue;
        }
        if let Some(mise_path) = is_mise_shim(&candidate) {
            mise_shim.get_or_insert(mise_path);
            continue;
        }
        return Some(candidate);
    }
    let mise_path = mise_shim?;
    resolve_mise_tool(&mise_path, "gh", path_env)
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

#[derive(Deserialize)]
struct GhVerifyEntry {
    #[serde(rename = "verificationResult")]
    verification_result: GhVerificationResult,
}

#[derive(Deserialize)]
struct GhVerificationResult {
    signature: GhSignature,
    statement: GhStatement,
}

#[derive(Deserialize)]
struct GhSignature {
    certificate: GhCertificate,
}

#[derive(Deserialize)]
struct GhCertificate {
    issuer: String,
    #[serde(rename = "runnerEnvironment")]
    runner_environment: String,
    #[serde(rename = "sourceRepositoryURI")]
    source_repository_uri: String,
    #[serde(rename = "sourceRepositoryRef")]
    source_repository_ref: String,
    #[serde(rename = "sourceRepositoryDigest")]
    source_repository_digest: String,
    #[serde(rename = "buildSignerURI")]
    build_signer_uri: String,
}

#[derive(Deserialize)]
struct GhStatement {
    #[serde(rename = "predicateType")]
    predicate_type: String,
    subject: Vec<GhSubject>,
}

#[derive(Deserialize)]
struct GhSubject {
    name: String,
    digest: GhDigest,
}

#[derive(Deserialize)]
struct GhDigest {
    sha256: Option<String>,
}

fn verify_attestation_output_json(
    json_bytes: &[u8],
    version: Version,
    commit_sha: &str,
    archive_name: &str,
    archive_sha256: &str,
) -> Result<()> {
    let entries: Vec<GhVerifyEntry> = serde_json::from_slice(json_bytes)
        .context("Could not parse gh attestation verify JSON output")?;
    let expected_ref = format!("refs/tags/v{version}");
    let expected_signer_uri = format!("{REPO_URI}/.github/workflows/release.yml@{expected_ref}");
    let matched = entries.iter().any(|entry| {
        let cert = &entry.verification_result.signature.certificate;
        let stmt = &entry.verification_result.statement;
        cert.issuer == OIDC_ISSUER
            && cert.runner_environment == RUNNER_ENV_GITHUB_HOSTED
            && cert.source_repository_uri == REPO_URI
            && cert.source_repository_ref == expected_ref
            && cert.source_repository_digest == commit_sha
            && cert.build_signer_uri == expected_signer_uri
            && stmt.predicate_type == PREDICATE_TYPE
            && stmt.subject.iter().any(|subject| {
                subject.name == archive_name
                    && subject.digest.sha256.as_deref() == Some(archive_sha256)
            })
    });
    if !matched {
        bail!(
            "Build provenance attestation did not match the release tag, commit, workflow, and archive digest"
        );
    }
    Ok(())
}

pub(super) struct ProvenanceTarget<'a> {
    pub(super) stage_dir: &'a Path,
    pub(super) archive_path: &'a Path,
    pub(super) bundle_path: &'a Path,
    pub(super) version: Version,
    pub(super) commit_sha: &'a str,
    pub(super) archive_name: &'a str,
    pub(super) archive_sha256: &'a str,
}

pub(super) fn verify_provenance_with_gh(
    gh_path: &Path,
    target: &ProvenanceTarget<'_>,
) -> Result<()> {
    let gh_home = target.stage_dir.join("gh-home");
    let gh_cfg = target.stage_dir.join("gh-cfg");
    fs::create_dir_all(&gh_home)?;
    fs::create_dir_all(&gh_cfg)?;
    fs::set_permissions(&gh_home, fs::Permissions::from_mode(0o700))?;
    fs::set_permissions(&gh_cfg, fs::Permissions::from_mode(0o700))?;

    let mut command = Command::new(gh_path);
    command.env_clear().current_dir(target.stage_dir);
    if let Some(path_env) = std::env::var_os("PATH") {
        command.env("PATH", path_env);
    }
    command
        .env("HOME", &gh_home)
        .env("XDG_CONFIG_HOME", &gh_cfg)
        .env("GH_CONFIG_DIR", &gh_cfg)
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .arg("attestation")
        .arg("verify")
        .arg(target.archive_path)
        .arg("--bundle")
        .arg(target.bundle_path)
        .arg("--hostname")
        .arg("github.com")
        .arg("--repo")
        .arg(REPO_SLUG)
        .arg("--signer-workflow")
        .arg(SIGNER_WORKFLOW)
        .arg("--source-ref")
        .arg(format!("refs/tags/v{}", target.version))
        .arg("--source-digest")
        .arg(target.commit_sha)
        .arg("--deny-self-hosted-runners")
        .arg("--cert-oidc-issuer")
        .arg(OIDC_ISSUER)
        .arg("--predicate-type")
        .arg(PREDICATE_TYPE)
        .arg("--digest-alg")
        .arg("sha256")
        .arg("--format")
        .arg("json");

    let output = run_command_with_timeout(command, SUBPROCESS_TIMEOUT)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .next()
            .unwrap_or("attestation verification failed");
        bail!("Build provenance verification failed: {detail}");
    }
    verify_attestation_output_json(
        &output.stdout,
        target.version,
        target.commit_sha,
        target.archive_name,
        target.archive_sha256,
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
        let bundle_jsonl = extract_attestation_jsonl(&attestations_json)?;

        let asset_path = stage.join(asset_name);
        let bundle_path = stage.join("bundle.jsonl");
        fs::write(&asset_path, &asset_bytes)?;
        fs::write(&bundle_path, &bundle_jsonl)?;

        (self.verify_provenance)(&ProvenanceTarget {
            stage_dir: stage,
            archive_path: &asset_path,
            bundle_path: &bundle_path,
            version,
            commit_sha: &commit_sha,
            archive_name: asset_name,
            archive_sha256: &actual_sha256,
        })?;
        Ok(asset_bytes)
    }
}

pub(super) fn install_failure(error: anyhow::Error) -> InstallFailure {
    error
        .downcast::<InstallFailure>()
        .unwrap_or_else(|error| InstallFailure::Other(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let bin = Path::new("/Users/me/bin");
        assert!(is_safe_dir_stat(&dir(me, 20, 0o755), me, bin));
        assert!(is_safe_dir_stat(&dir(0, 0, 0o755), me, bin));
        assert!(!is_safe_dir_stat(&dir(502, 20, 0o755), me, bin));
        assert!(!is_safe_dir_stat(&dir(me, 20, 0o775), me, bin));
        assert!(is_safe_dir_stat(&dir(0, 0, 0o1777), me, bin));
        let homebrew = Path::new("/opt/homebrew/bin");
        assert!(!is_safe_dir_stat(&dir(me, 80, 0o777), me, homebrew));
        assert!(!is_safe_dir_stat(&dir(502, 80, 0o775), me, homebrew));
        assert!(!is_safe_dir_stat(&dir(me, 20, 0o775), me, homebrew));
        assert!(!is_safe_dir_stat(&dir(me, 80, 0o775), me, bin));
        assert!(!is_safe_dir_stat(
            &dir(me, 80, 0o775),
            me,
            Path::new("/opt/homebrewx/bin")
        ));
        for prefix in [
            "/opt/homebrew",
            "/opt/homebrew/bin",
            "/usr/local",
            "/usr/local/bin",
        ] {
            assert_eq!(
                is_safe_dir_stat(&dir(me, 80, 0o775), me, Path::new(prefix)),
                cfg!(target_os = "macos"),
                "admin-writable folders count only inside Homebrew's prefixes on macOS"
            );
        }
    }

    #[test]
    fn verifies_provenance_json_fields_strictly() {
        let ver = Version::parse_semver("0.2.54").unwrap();
        let commit = "a".repeat(40);
        let sha = "c".repeat(64);
        let name = "yt-music-gpui-0.2.54-x86_64-linux.tar.gz";
        let valid = format!(
            r#"[{{"verificationResult":{{"signature":{{"certificate":{{"issuer":"{OIDC_ISSUER}","runnerEnvironment":"github-hosted","sourceRepositoryURI":"{REPO_URI}","sourceRepositoryRef":"refs/tags/v0.2.54","sourceRepositoryDigest":"{commit}","buildSignerURI":"{REPO_URI}/.github/workflows/release.yml@refs/tags/v0.2.54"}}}},"statement":{{"predicateType":"{PREDICATE_TYPE}","subject":[{{"name":"{name}","digest":{{"sha256":"{sha}"}}}}]}}}}}}]"#
        );
        assert!(verify_attestation_output_json(valid.as_bytes(), ver, &commit, name, &sha).is_ok());

        let self_hosted = valid.replace("github-hosted", "self-hosted");
        assert!(
            verify_attestation_output_json(self_hosted.as_bytes(), ver, &commit, name, &sha)
                .is_err()
        );

        let wrong_commit = valid.replace(&commit, &"d".repeat(40));
        assert!(
            verify_attestation_output_json(wrong_commit.as_bytes(), ver, &commit, name, &sha)
                .is_err()
        );

        let wrong_digest = valid.replace(&sha, &"e".repeat(64));
        assert!(
            verify_attestation_output_json(wrong_digest.as_bytes(), ver, &commit, name, &sha)
                .is_err()
        );
    }

    #[test]
    fn find_safe_gh_resolves_mise_shim_and_prefers_direct_binary() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        // macOS temporary folders sit behind the /var link, which the safe-folder walk refuses.
        let root_path = root.path().canonicalize().unwrap();

        let mise_dir = root_path.join("mise-bin");
        let shims_dir = root_path.join("shims");
        let real_dir = root_path.join("real-gh");
        let direct_dir = root_path.join("direct-gh");
        for dir in [&mise_dir, &shims_dir, &real_dir, &direct_dir] {
            fs::create_dir_all(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let real_gh = real_dir.join("gh");
        fs::write(&real_gh, "#!/bin/sh\necho real\n").unwrap();
        fs::set_permissions(&real_gh, fs::Permissions::from_mode(0o755)).unwrap();

        let direct_gh = direct_dir.join("gh");
        fs::write(&direct_gh, "#!/bin/sh\necho direct\n").unwrap();
        fs::set_permissions(&direct_gh, fs::Permissions::from_mode(0o755)).unwrap();

        let mise_bin = mise_dir.join("mise");
        let mise_script = format!(
            "#!/bin/sh\nif [ \"$1\" = which ] && [ \"$2\" = gh ]; then printf '%s\\n' '{}'; else exit 1; fi\n",
            real_gh.display()
        );
        fs::write(&mise_bin, mise_script).unwrap();
        fs::set_permissions(&mise_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let shim_gh = shims_dir.join("gh");
        symlink(&mise_bin, &shim_gh).unwrap();

        // 1. Direct non-shim binary later on PATH wins over an earlier mise shim.
        let both = std::env::join_paths([&shims_dir, &direct_dir]).unwrap();
        assert_eq!(find_safe_gh(Some(both.as_os_str())), Some(direct_gh));

        // 2. When only a mise shim is on PATH, resolve to the underlying gh binary.
        let only_shim = std::env::join_paths([&shims_dir]).unwrap();
        assert_eq!(find_safe_gh(Some(only_shim.as_os_str())), Some(real_gh));

        // 3. Refuse a mise-resolved gh inside a group-writable directory.
        fs::set_permissions(&real_dir, fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(find_safe_gh(Some(only_shim.as_os_str())), None);
        fs::set_permissions(&real_dir, fs::Permissions::from_mode(0o755)).unwrap();
    }
}
