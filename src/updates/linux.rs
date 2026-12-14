//! Authenticated self-updater for Linux x86_64 home-folder installations.
//!
//! Downloads the official release archive directly in Rust, resolves the release
//! tag to its commit (peeling annotated tags), verifies both the published
//! SHA-256 digest and a signed GitHub build provenance attestation via an
//! isolated unauthenticated `gh attestation verify` run, validates runtime pins
//! and system libraries before touching installed files, preserves user-modified
//! files, and updates the manifest and targets atomically with rollback support.
//! Never downloads or executes `install.sh`, and never falls back to
//! checksum-only installation.

use super::{InstallFailure, Version};
use anyhow::{Context, Result, anyhow, bail};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::{CString, OsStr, OsString},
    fs,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::ffi::OsStrExt,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

const REPO_SLUG: &str = "AksharP5/yt-music-gpui";
const REPO_URI: &str = "https://github.com/AksharP5/yt-music-gpui";
const SIGNER_WORKFLOW: &str = "AksharP5/yt-music-gpui/.github/workflows/release.yml";
const OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";
const PREDICATE_TYPE: &str = "https://slsa.dev/provenance/v1";
const RUNNER_ENV_GITHUB_HOSTED: &str = "github-hosted";

const GITHUB_API_BASE: &str = "https://api.github.com/repos/AksharP5/yt-music-gpui";
const GITHUB_RELEASE_DOWNLOAD_BASE: &str =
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
const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(30);
const BINARY_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

const MAX_ARCHIVE_DOWNLOAD_BYTES: usize = 150_000_000;
const MAX_METADATA_BYTES: usize = 2_000_000;
const MAX_ENTRY_BYTES: usize = 200_000_000;
const MAX_UNPACKED_TOTAL_BYTES: usize = 250_000_000;

const LICENSES: &[&str] = &[
    "LICENSE",
    "LICENSE-APACHE",
    "LICENSE-FEATHER",
    "LICENSE-LUCIDE",
    "LICENSE-VIEWPORTER",
    "NOTICE",
    "OFL.txt",
];

const MANAGED_ARCHIVE_FILES: &[&str] = &[
    "yt-music-gpui.desktop",
    "yt-music-gpui.svg",
    "LICENSE",
    "LICENSE-APACHE",
    "LICENSE-FEATHER",
    "LICENSE-LUCIDE",
    "LICENSE-VIEWPORTER",
    "NOTICE",
    "OFL.txt",
    // Replace the binary last so desktop/license assets match or roll back cleanly.
    "yt-music-gpui",
];

const REQUIRED_SHARED_LIBS: &[&str] = &[
    "libmpv.so.2",
    "libEGL.so.1",
    "libGLESv2.so.2",
    "libX11.so.6",
    "libXext.so.6",
    "libwayland-client.so.0",
    "libwayland-egl.so.1",
    "libxcb.so.1",
    "libxkbcommon.so.0",
    "libxkbcommon-x11.so.0",
    "libfontconfig.so.1",
    "libfreetype.so.6",
    "libvulkan.so.1",
];

#[derive(Clone, Debug)]
struct InstallPaths {
    manifest: PathBuf,
    targets: BTreeMap<String, PathBuf>,
}

impl InstallPaths {
    fn from_env() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME is not set"))?;
        let xdg_data_home = std::env::var_os("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        Self::from_roots(home, xdg_data_home)
    }

    fn from_roots(home: PathBuf, xdg_data_home: Option<PathBuf>) -> Result<Self> {
        if !home.is_absolute() {
            bail!("HOME must be an absolute path");
        }
        let data = match xdg_data_home {
            Some(path) if path.is_absolute() => path,
            Some(_) => bail!("XDG_DATA_HOME must be an absolute path"),
            None => home.join(".local/share"),
        };
        let private = home.join(".local/share/yt-music-gpui");
        let manifest = private.join("install-manifest.json");
        let mut targets = BTreeMap::new();
        targets.insert(
            "yt-music-gpui".into(),
            home.join(".local/bin/yt-music-gpui"),
        );
        targets.insert(
            "yt-music-gpui.desktop".into(),
            data.join("applications/yt-music-gpui.desktop"),
        );
        targets.insert(
            "yt-music-gpui.svg".into(),
            data.join("icons/hicolor/scalable/apps/yt-music-gpui.svg"),
        );
        for name in LICENSES {
            targets.insert(
                (*name).into(),
                data.join("licenses/yt-music-gpui").join(name),
            );
        }
        targets.insert("yt-dlp".into(), private.join("yt-dlp"));
        targets.insert("deno".into(), private.join("deno"));
        Ok(Self { manifest, targets })
    }

    fn target(&self, name: &str) -> Result<&Path> {
        self.targets
            .get(name)
            .map(PathBuf::as_path)
            .ok_or_else(|| anyhow!("Unknown install target: {name}"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestEntry {
    path: String,
    sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_sha256: Option<String>,
}

type Manifest = BTreeMap<String, ManifestEntry>;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimePins {
    ytdlp_version: String,
    ytdlp_sha256: String,
    deno_version: String,
    deno_sha256: String,
    deno_size: u64,
}

impl RuntimePins {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let pins: Self = serde_json::from_slice(bytes)
            .context("Invalid runtime-pins.json in release archive")?;
        if !is_dotted_triple(&pins.ytdlp_version) || !is_dotted_triple(&pins.deno_version) {
            bail!("Invalid runtime version in runtime-pins.json");
        }
        if !is_sha256_hex(&pins.ytdlp_sha256) || !is_sha256_hex(&pins.deno_sha256) {
            bail!("Invalid runtime checksum in runtime-pins.json");
        }
        if pins.deno_size == 0 || pins.deno_size >= 100_000_000 {
            bail!("Invalid Deno size in runtime-pins.json");
        }
        Ok(pins)
    }
}

fn is_dotted_triple(value: &str) -> bool {
    let mut parts = value.split('.');
    let Some(a) = parts.next() else {
        return false;
    };
    let Some(b) = parts.next() else {
        return false;
    };
    let Some(c) = parts.next() else {
        return false;
    };
    parts.next().is_none()
        && [a, b, c]
            .into_iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn is_hex_len(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_sha256_hex(value: &str) -> bool {
    is_hex_len(value, 64)
}

fn is_git_sha_hex(value: &str) -> bool {
    is_hex_len(value, 40)
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn path_to_cstr(os: &OsStr) -> Result<CString> {
    CString::new(os.as_bytes()).map_err(|_| anyhow!("Path contains an embedded NUL byte"))
}

fn stat_fd(fd: i32) -> io::Result<libc::stat> {
    let mut info: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut info) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn is_safe_dir_stat(info: &libc::stat, euid: u32) -> bool {
    let uid_ok = info.st_uid == 0 || info.st_uid == euid;
    let writable_by_others = (info.st_mode & 0o022) != 0;
    let sticky_root = info.st_uid == 0 && (info.st_mode & libc::S_ISVTX) != 0;
    uid_ok && (!writable_by_others || sticky_root)
}

/// Anchors every read and atomic write to a checked directory descriptor.
/// `O_NOFOLLOW` rejects redirected parents, and holding the descriptor prevents
/// concurrent renames from redirecting subsequent file operations.
fn open_safe_dir(path: &Path, create: bool) -> Result<OwnedFd> {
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

fn read_safe_file(path: &Path) -> Result<Vec<u8>> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("File has no parent directory: {}", path.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("File has no file name: {}", path.display()))?;
    let dir_fd = open_safe_dir(parent, false)?;
    let cname = path_to_cstr(name)?;
    let file_fd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if file_fd < 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("Could not open {}", path.display()));
    }
    let owned = unsafe { OwnedFd::from_raw_fd(file_fd) };
    let info = stat_fd(owned.as_raw_fd())?;
    let euid = unsafe { libc::geteuid() };
    let is_reg = (info.st_mode & libc::S_IFMT) == libc::S_IFREG;
    if !is_reg || info.st_uid != euid || (info.st_mode & 0o022) != 0 {
        bail!("Unsafe installed file: {}", path.display());
    }
    let mut file = fs::File::from(owned);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("Could not read {}", path.display()))?;
    Ok(bytes)
}

fn file_exists_in_safe_dir(path: &Path) -> Result<bool> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("File has no parent directory: {}", path.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("File has no file name: {}", path.display()))?;
    let dir_fd = match open_safe_dir(parent, false) {
        Ok(fd) => fd,
        Err(error) => {
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|io_err| io_err.kind() == io::ErrorKind::NotFound)
            {
                return Ok(false);
            }
            return Err(error);
        }
    };
    let cname = path_to_cstr(name)?;
    let mut info: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::fstatat(
            dir_fd.as_raw_fd(),
            cname.as_ptr(),
            &mut info,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(false)
    } else {
        Err(error).with_context(|| format!("Could not inspect {}", path.display()))
    }
}

fn random_temp_name() -> Result<String> {
    let mut bytes = [0_u8; 12];
    getrandom::fill(&mut bytes)
        .map_err(|error| anyhow!("Could not generate temp name: {error}"))?;
    let mut out = String::from(".yt-music-install-");
    for byte in bytes {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    Ok(out)
}

fn atomic_write_safe(path: &Path, content: &[u8], mode: u32) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("File has no parent directory: {}", path.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("File has no file name: {}", path.display()))?;
    let dir_fd = open_safe_dir(parent, true)?;
    let tmp_name = random_temp_name()?;
    let c_tmp = CString::new(tmp_name.as_str()).map_err(|_| anyhow!("invalid temp name"))?;
    let c_dst = path_to_cstr(name)?;

    let out_fd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            c_tmp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode,
        )
    };
    if out_fd < 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("Could not create temp file in {}", parent.display()));
    }
    let owned = unsafe { OwnedFd::from_raw_fd(out_fd) };
    let write_result = (|| -> Result<()> {
        let mut file = fs::File::from(owned);
        file.write_all(content)?;
        if unsafe { libc::fchmod(file.as_raw_fd(), mode) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        file.flush()?;
        if unsafe { libc::fsync(file.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        drop(file);
        if unsafe {
            libc::renameat(
                dir_fd.as_raw_fd(),
                c_tmp.as_ptr(),
                dir_fd.as_raw_fd(),
                c_dst.as_ptr(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error().into());
        }
        if unsafe { libc::fsync(dir_fd.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(())
    })();

    if write_result.is_err() {
        unsafe {
            libc::unlinkat(dir_fd.as_raw_fd(), c_tmp.as_ptr(), 0);
        }
    }
    write_result.with_context(|| format!("Could not write {}", path.display()))
}

fn load_and_validate_manifest(paths: &InstallPaths) -> Result<(Manifest, Vec<u8>)> {
    let raw = read_safe_file(&paths.manifest)
        .context("Missing or unsafe install-manifest.json for this installation")?;
    let manifest: Manifest =
        serde_json::from_slice(&raw).context("Invalid install-manifest.json format")?;
    for (key, entry) in &manifest {
        let Some(expected_path) = paths.targets.get(key) else {
            bail!("Unexpected entry in install-manifest.json: {key}");
        };
        if Path::new(&entry.path) != expected_path.as_path() {
            bail!(
                "Install manifest path mismatch for {key}, or XDG_DATA_HOME changed since installation"
            );
        }
        if !is_sha256_hex(&entry.sha256) {
            bail!("Invalid sha256 in install-manifest.json for {key}");
        }
        if let Some(prev) = &entry.previous_sha256
            && !is_sha256_hex(prev)
        {
            bail!("Invalid previous_sha256 in install-manifest.json for {key}");
        }
    }
    if !manifest.contains_key("yt-music-gpui") {
        bail!("Install manifest does not track yt-music-gpui");
    }
    Ok((manifest, raw))
}

fn render_desktop_entry(template: &[u8], executable_path: &Path) -> Result<Vec<u8>> {
    let template_str =
        std::str::from_utf8(template).context("Desktop entry in release archive is not UTF-8")?;
    let exe_str = executable_path
        .to_str()
        .ok_or_else(|| anyhow!("Install path is not valid UTF-8"))?;
    let mut escaped = exe_str.replace('%', "%%");
    for ch in ['\\', '"', '`', '$'] {
        escaped = escaped.replace(ch, &format!("\\{ch}"));
    }
    // Desktop entries unescape the value before parsing the command.
    escaped = escaped.replace('\\', "\\\\");
    // GIO checks the first word before expanding literal percent escapes.
    let command = r#"/bin/sh -c "exec \\"\\$1\\"" sh"#;
    let replacement = format!("Exec={command} \"{escaped}\"\n");
    if !template_str.contains("Exec=yt-music-gpui\n") {
        bail!("Unexpected desktop entry template in release archive");
    }
    Ok(template_str
        .replace("Exec=yt-music-gpui\n", &replacement)
        .into_bytes())
}

fn download_client() -> Result<&'static reqwest::blocking::Client> {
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
        let mut request = client.get(url.clone());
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
fn find_safe_gh(path_env: Option<&OsStr>) -> Option<PathBuf> {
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

fn find_safe_tool_on_path(tool_name: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path_env?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(tool_name))
        .find(|candidate| is_safe_executable(candidate))
}

fn run_command_with_timeout(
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

struct ProvenanceTarget<'a> {
    stage_dir: &'a Path,
    archive_path: &'a Path,
    bundle_path: &'a Path,
    version: Version,
    commit_sha: &'a str,
    archive_name: &'a str,
    archive_sha256: &'a str,
}

fn verify_provenance_with_gh(gh_path: &Path, target: &ProvenanceTarget<'_>) -> Result<()> {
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

fn parse_tar_octal(field: &[u8]) -> Result<u64> {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    let text = std::str::from_utf8(field.get(..end).unwrap_or(&[]))
        .context("Tar header field is not UTF-8")?
        .trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).context("Invalid octal field in tar header")
}

fn verify_tar_checksum(header: &[u8; 512]) -> Result<()> {
    let expected = parse_tar_octal(&header[148..156])?;
    let mut sum: u64 = 0;
    for (index, byte) in header.iter().enumerate() {
        if (148..156).contains(&index) {
            sum = sum.saturating_add(u64::from(b' '));
        } else {
            sum = sum.saturating_add(u64::from(*byte));
        }
    }
    if sum != expected {
        bail!("Corrupt tar header checksum in release archive");
    }
    Ok(())
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut offset = 0;
    while offset < buf.len() {
        let Some(slice) = buf.get_mut(offset..) else {
            break;
        };
        let n = reader.read(slice)?;
        if n == 0 {
            if offset == 0 {
                return Ok(false);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Truncated release tar archive",
            ));
        }
        offset = offset.saturating_add(n);
    }
    Ok(true)
}

fn unpack_release_tar_gz(archive_bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    let expected_names: HashSet<&str> = [
        "yt-music-gpui",
        "yt-music-gpui.desktop",
        "yt-music-gpui.svg",
        "runtime-pins.json",
    ]
    .into_iter()
    .chain(LICENSES.iter().copied())
    .collect();

    let mut decoder = GzDecoder::new(archive_bytes);
    let mut files = BTreeMap::new();
    let mut total_bytes: usize = 0;
    let mut header = [0_u8; 512];

    while read_exact_or_eof(&mut decoder, &mut header)? {
        if header.iter().all(|byte| *byte == 0) {
            break;
        }
        verify_tar_checksum(&header)?;
        let typeflag = header[156];
        if typeflag != b'0' && typeflag != 0 {
            bail!("Unsafe release archive: non-regular entry type {typeflag}");
        }
        let prefix_end = header[345..500]
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(155);
        if prefix_end > 0 {
            bail!("Unsafe release archive: unexpected path prefix");
        }
        let name_end = header[..100]
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(100);
        let name = std::str::from_utf8(header.get(..name_end).unwrap_or(&[]))
            .context("Tar entry name is not UTF-8")?;
        if name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name == "."
            || name == ".."
            || !expected_names.contains(name)
        {
            bail!("Unsafe release archive: unexpected entry {name}");
        }
        if files.contains_key(name) {
            bail!("Unsafe release archive: duplicate entry {name}");
        }
        let size_u64 = parse_tar_octal(&header[124..136])?;
        let size = usize::try_from(size_u64)
            .map_err(|_| anyhow!("Release archive entry size overflow"))?;
        if size > MAX_ENTRY_BYTES {
            bail!("Release archive entry exceeds size limit: {name}");
        }
        total_bytes = total_bytes.saturating_add(size);
        if total_bytes > MAX_UNPACKED_TOTAL_BYTES {
            bail!("Release archive total extracted size exceeds limit");
        }
        let mut content = vec![0_u8; size];
        decoder.read_exact(&mut content)?;
        let rem = size % 512;
        if rem != 0 {
            let pad = 512_usize.saturating_sub(rem);
            let mut discard = [0_u8; 512];
            if let Some(pad_slice) = discard.get_mut(..pad) {
                decoder.read_exact(pad_slice)?;
            }
        }
        files.insert(name.to_owned(), content);
    }

    if files.len() != expected_names.len() {
        bail!("Release archive is missing required files");
    }
    Ok(files)
}

fn check_required_shared_libraries() -> Result<()> {
    for lib in REQUIRED_SHARED_LIBS {
        let cname = CString::new(*lib).map_err(|_| anyhow!("Invalid library name"))?;
        let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            bail!(
                "Missing required system library {lib}. Run the installer from the release page."
            );
        }
        unsafe {
            libc::dlclose(handle);
        }
    }
    Ok(())
}

fn check_deno_version(deno_path: &Path, expected_version: &str) -> Result<()> {
    let mut command = Command::new(deno_path);
    command.env_clear().arg("--version");
    let output = run_command_with_timeout(command, BINARY_CHECK_TIMEOUT)?;
    if !output.status.success() {
        bail!("Could not verify installed Deno runtime version");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let prefix = format!("deno {expected_version}");
    let first_line = stdout.lines().next().unwrap_or("");
    let matches = first_line == prefix
        || first_line
            .strip_prefix(&prefix)
            .is_some_and(|rest| rest.starts_with(' '));
    if !matches {
        return Err(InstallFailure::RuntimeUpgradeRequired(format!(
            "This release updates the bundled Deno runtime to {expected_version}. Run the installer from the release page."
        ))
        .into());
    }
    Ok(())
}

fn verify_runtime_pins(
    paths: &InstallPaths,
    manifest: &Manifest,
    pins: &RuntimePins,
    path_env: Option<&OsStr>,
) -> Result<()> {
    let ytdlp_path = paths.target("yt-dlp")?;
    let installed_ytdlp = read_safe_file(ytdlp_path).map_err(|_| {
        anyhow!(
            "Installed yt-dlp helper is missing or unsafe. Run the installer from the release page."
        )
    })?;
    if sha256_hex(&installed_ytdlp) != pins.ytdlp_sha256 {
        return Err(InstallFailure::RuntimeUpgradeRequired(format!(
            "This release updates yt-dlp to {}. Run the installer from the release page.",
            pins.ytdlp_version
        ))
        .into());
    }

    let private_deno = paths.target("deno")?;
    let has_private_deno = manifest.contains_key("deno") || file_exists_in_safe_dir(private_deno)?;
    if has_private_deno {
        let Some(entry) = manifest.get("deno") else {
            bail!(
                "Private Deno binary is not tracked in install-manifest.json. Run the installer from the release page."
            );
        };
        let bytes = read_safe_file(private_deno).map_err(|_| {
            anyhow!(
                "Private Deno binary is missing or unsafe. Run the installer from the release page."
            )
        })?;
        let digest = sha256_hex(&bytes);
        if digest != entry.sha256 && entry.previous_sha256.as_deref() != Some(digest.as_str()) {
            bail!(
                "Private Deno binary was modified outside the installer. Run the installer from the release page."
            );
        }
        check_deno_version(private_deno, &pins.deno_version)?;
    } else if find_safe_tool_on_path("deno", path_env).is_none() {
        bail!("No supported Deno runtime found. Run the installer from the release page.");
    }
    Ok(())
}

fn verify_staged_binary(
    stage_dir: &Path,
    binary_bytes: &[u8],
    expected_version: Version,
) -> Result<()> {
    let staged_bin = stage_dir.join("yt-music-gpui-check");
    fs::write(&staged_bin, binary_bytes)?;
    fs::set_permissions(&staged_bin, fs::Permissions::from_mode(0o700))?;

    let mut command = Command::new(&staged_bin);
    command.env_clear();
    if let Some(path_env) = std::env::var_os("PATH") {
        command.env("PATH", path_env);
    }
    command.env("HOME", stage_dir).arg("--version");
    let output = run_command_with_timeout(command, BINARY_CHECK_TIMEOUT)?;
    if !output.status.success() {
        bail!("Downloaded binary failed self-check on this system");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let expected_first_line = format!("yt-music-gpui {expected_version}");
    if stdout.lines().next() != Some(expected_first_line.as_str()) {
        bail!("Downloaded binary reported an unexpected version");
    }
    Ok(())
}

struct FilePlan {
    name: &'static str,
    dest: PathBuf,
    content: Vec<u8>,
    mode: u32,
    new_sha256: String,
    previous_hash_for_phase: Option<String>,
    rollback_original: Option<(Vec<u8>, u32)>,
}

type WriteFileFn<'a> = &'a mut dyn FnMut(&Path, &[u8], u32) -> Result<()>;
type VerifyProvenanceFn<'a> = &'a dyn Fn(&ProvenanceTarget<'_>) -> Result<()>;
type VerifyBinaryFn<'a> = &'a dyn Fn(&Path, &[u8], Version) -> Result<()>;

fn apply_staged_files(
    paths: &InstallPaths,
    unpacked: &BTreeMap<String, Vec<u8>>,
    manifest: &mut Manifest,
    original_manifest_raw: &[u8],
    write_fn: WriteFileFn<'_>,
) -> Result<()> {
    let bin_path = paths.target("yt-music-gpui")?;
    let bin_entry = manifest
        .get("yt-music-gpui")
        .ok_or_else(|| anyhow!("Install manifest does not track yt-music-gpui"))?;
    let installed_bin = read_safe_file(bin_path)
        .context("Could not safely read the currently installed yt-music-gpui binary")?;
    let installed_bin_hash = sha256_hex(&installed_bin);
    if installed_bin_hash != bin_entry.sha256
        && bin_entry.previous_sha256.as_deref() != Some(installed_bin_hash.as_str())
    {
        bail!("The installed yt-music-gpui binary was modified outside the installer.");
    }

    let mut plans = Vec::new();
    for &name in MANAGED_ARCHIVE_FILES {
        let dest = paths.target(name)?.to_path_buf();
        let raw_content = unpacked
            .get(name)
            .ok_or_else(|| anyhow!("Missing {name} in staged archive"))?;
        let content = if name == "yt-music-gpui.desktop" {
            render_desktop_entry(raw_content, bin_path)?
        } else {
            raw_content.clone()
        };
        let mode = if name == "yt-music-gpui" {
            0o755
        } else {
            0o644
        };
        let new_sha256 = sha256_hex(&content);

        let exists = file_exists_in_safe_dir(&dest)?;
        let previous_entry = manifest.get(name);
        if exists && previous_entry.is_none() {
            bail!(
                "Existing file is not tracked in install-manifest.json: {}",
                dest.display()
            );
        }

        let (rollback_original, previous_hash_for_phase) = match (exists, previous_entry) {
            (true, Some(entry)) => {
                let current_bytes = read_safe_file(&dest)?;
                let current_hash = sha256_hex(&current_bytes);
                let matches_manifest = current_hash == entry.sha256
                    || entry.previous_sha256.as_deref() == Some(current_hash.as_str());
                if !matches_manifest {
                    if name == "yt-music-gpui" {
                        bail!(
                            "The installed yt-music-gpui binary was modified outside the installer."
                        );
                    }
                    // Preserve user-modified non-binary files and leave their manifest entry intact.
                    continue;
                }
                let prev_for_phase = if current_hash != new_sha256 {
                    Some(current_hash)
                } else {
                    None
                };
                (Some((current_bytes, mode)), prev_for_phase)
            }
            (false, Some(entry)) => {
                let prev_for_phase = (entry.sha256 != new_sha256).then(|| entry.sha256.clone());
                (None, prev_for_phase)
            }
            (false, None) => (None, None),
            (true, None) => bail!("Untracked existing file refused: {name}"),
        };

        plans.push(FilePlan {
            name,
            dest,
            content,
            mode,
            new_sha256,
            previous_hash_for_phase,
            rollback_original,
        });
    }

    // Ensure every target parent directory passes safe ownership checks before mutating anything.
    for plan in &plans {
        if let Some(parent) = plan.dest.parent() {
            let _ = open_safe_dir(parent, true)?;
        }
    }

    let mut applied: Vec<&FilePlan> = Vec::new();
    for plan in &plans {
        let mut entry = ManifestEntry {
            path: plan.dest.to_string_lossy().into_owned(),
            sha256: plan.new_sha256.clone(),
            previous_sha256: plan.previous_hash_for_phase.clone(),
        };
        manifest.insert(plan.name.to_owned(), entry.clone());
        let phase1_json = serde_json::to_vec(manifest)?;
        if let Err(error) = write_fn(&paths.manifest, &phase1_json, 0o600) {
            rollback(paths, &applied, original_manifest_raw);
            return Err(error);
        }
        if let Err(error) = write_fn(&plan.dest, &plan.content, plan.mode) {
            rollback(paths, &applied, original_manifest_raw);
            return Err(error);
        }
        applied.push(plan);
        if entry.previous_sha256.take().is_some() {
            manifest.insert(plan.name.to_owned(), entry);
            let phase2_json = serde_json::to_vec(manifest)?;
            if let Err(error) = write_fn(&paths.manifest, &phase2_json, 0o600) {
                rollback(paths, &applied, original_manifest_raw);
                return Err(error);
            }
        }
    }
    Ok(())
}

fn rollback(paths: &InstallPaths, applied: &[&FilePlan], original_manifest_raw: &[u8]) {
    for plan in applied.iter().rev() {
        if let Some((original_bytes, mode)) = &plan.rollback_original {
            let _ = atomic_write_safe(&plan.dest, original_bytes, *mode);
        } else if let (Some(parent), Some(name)) = (plan.dest.parent(), plan.dest.file_name())
            && let Ok(dir_fd) = open_safe_dir(parent, false)
            && let Ok(cname) = path_to_cstr(name)
        {
            unsafe {
                libc::unlinkat(dir_fd.as_raw_fd(), cname.as_ptr(), 0);
            }
        }
    }
    let _ = atomic_write_safe(&paths.manifest, original_manifest_raw, 0o600);
}

struct InstallHooks<'a> {
    client: &'a reqwest::blocking::Client,
    api_base: &'a str,
    release_download_base: &'a str,
    enforce_allowlist: bool,
    path_env: Option<OsString>,
    verify_provenance: VerifyProvenanceFn<'a>,
    verify_libraries: &'a dyn Fn() -> Result<()>,
    verify_binary: VerifyBinaryFn<'a>,
    write_file: WriteFileFn<'a>,
}

fn install_release_with(
    paths: &InstallPaths,
    version: Version,
    hooks: &mut InstallHooks<'_>,
) -> Result<()> {
    // Validate the manifest and installed binary before downloading anything.
    let (mut manifest, original_manifest_raw) = load_and_validate_manifest(paths)?;
    let bin_path = paths.target("yt-music-gpui")?;
    let installed_bin = read_safe_file(bin_path)
        .context("Could not safely read the currently installed yt-music-gpui binary")?;
    let bin_entry = manifest
        .get("yt-music-gpui")
        .ok_or_else(|| anyhow!("Install manifest does not track yt-music-gpui"))?;
    let installed_bin_hash = sha256_hex(&installed_bin);
    if installed_bin_hash != bin_entry.sha256
        && bin_entry.previous_sha256.as_deref() != Some(installed_bin_hash.as_str())
    {
        bail!("The installed yt-music-gpui binary was modified outside the installer.");
    }

    let stage = tempfile::Builder::new()
        .prefix("yt-music-update-")
        .tempdir()
        .context("Could not create private staging directory")?;
    fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;

    let commit_sha = resolve_tag_commit_from(
        hooks.client,
        hooks.api_base,
        version,
        hooks.enforce_allowlist,
    )?;

    let archive_name = format!("yt-music-gpui-{version}-x86_64-linux.tar.gz");
    let archive_url = format!("{}/v{version}/{archive_name}", hooks.release_download_base);
    let sha_url = format!("{archive_url}.sha256");

    let archive_bytes = download_bytes(
        hooks.client,
        &archive_url,
        None,
        MAX_ARCHIVE_DOWNLOAD_BYTES,
        hooks.enforce_allowlist,
    )?;
    let sha_bytes = download_bytes(
        hooks.client,
        &sha_url,
        None,
        MAX_METADATA_BYTES,
        hooks.enforce_allowlist,
    )?;
    let expected_sha256 = parse_sha256_file(&sha_bytes, &archive_name)?;
    let actual_sha256 = sha256_hex(&archive_bytes);
    if actual_sha256 != expected_sha256 {
        bail!("Downloaded release archive failed SHA-256 verification");
    }

    let attestations_url = format!("{}/attestations/sha256:{actual_sha256}", hooks.api_base);
    let attestations_json = download_bytes(
        hooks.client,
        &attestations_url,
        Some("application/vnd.github+json"),
        MAX_METADATA_BYTES,
        hooks.enforce_allowlist,
    )?;
    let bundle_jsonl = extract_attestation_jsonl(&attestations_json)?;

    let archive_path = stage.path().join(&archive_name);
    let bundle_path = stage.path().join("bundle.jsonl");
    fs::write(&archive_path, &archive_bytes)?;
    fs::write(&bundle_path, &bundle_jsonl)?;

    let provenance_target = ProvenanceTarget {
        stage_dir: stage.path(),
        archive_path: &archive_path,
        bundle_path: &bundle_path,
        version,
        commit_sha: &commit_sha,
        archive_name: &archive_name,
        archive_sha256: &actual_sha256,
    };
    (hooks.verify_provenance)(&provenance_target)?;

    let unpacked = unpack_release_tar_gz(&archive_bytes)?;
    let pins_bytes = unpacked
        .get("runtime-pins.json")
        .ok_or_else(|| anyhow!("Release archive is missing runtime-pins.json"))?;
    let pins = RuntimePins::parse(pins_bytes)?;

    verify_runtime_pins(paths, &manifest, &pins, hooks.path_env.as_deref())?;
    (hooks.verify_libraries)()?;

    let staged_binary = unpacked
        .get("yt-music-gpui")
        .ok_or_else(|| anyhow!("Release archive is missing yt-music-gpui"))?;
    (hooks.verify_binary)(stage.path(), staged_binary, version)?;

    apply_staged_files(
        paths,
        &unpacked,
        &mut manifest,
        &original_manifest_raw,
        hooks.write_file,
    )
}

fn install_failure(error: anyhow::Error) -> InstallFailure {
    error
        .downcast::<InstallFailure>()
        .unwrap_or_else(|error| InstallFailure::Other(error.to_string()))
}

pub fn install_release(version: Version) -> std::result::Result<(), InstallFailure> {
    let paths = InstallPaths::from_env().map_err(install_failure)?;
    let path_env = std::env::var_os("PATH");
    let Some(gh_path) = find_safe_gh(path_env.as_deref()) else {
        return Err(InstallFailure::Other(
            "Install GitHub CLI (gh) for verified in-app updates, or update from the release page."
                .into(),
        ));
    };
    let client = download_client().map_err(install_failure)?;

    let verify_prov = |target: &ProvenanceTarget<'_>| verify_provenance_with_gh(&gh_path, target);
    let mut write_file = atomic_write_safe;
    let mut hooks = InstallHooks {
        client,
        api_base: GITHUB_API_BASE,
        release_download_base: GITHUB_RELEASE_DOWNLOAD_BASE,
        enforce_allowlist: true,
        path_env,
        verify_provenance: &verify_prov,
        verify_libraries: &check_required_shared_libraries,
        verify_binary: &verify_staged_binary,
        write_file: &mut write_file,
    };

    install_release_with(&paths, version, &mut hooks).map_err(install_failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::collections::HashMap;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn v(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
        }
    }

    fn build_tar_gz(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for &(name, typeflag, content) in entries {
            let mut header = [0_u8; 512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[100..108].copy_from_slice(b"0000644\0");
            header[108..116].copy_from_slice(b"0000000\0");
            header[116..124].copy_from_slice(b"0000000\0");
            let size_oct = format!("{:011o}\0", content.len());
            header[124..136].copy_from_slice(size_oct.as_bytes());
            header[136..148].copy_from_slice(b"00000000000\0");
            header[148..156].copy_from_slice(b"        ");
            header[156] = typeflag;
            header[257..263].copy_from_slice(b"ustar ");
            header[263..265].copy_from_slice(b" \0");
            let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
            let cksum = format!("{sum:06o}\0 ");
            header[148..156].copy_from_slice(cksum.as_bytes());
            tar.extend_from_slice(&header);
            tar.extend_from_slice(content);
            let rem = content.len() % 512;
            if rem != 0 {
                tar.resize(tar.len() + (512 - rem), 0);
            }
        }
        tar.resize(tar.len() + 1024, 0);
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap()
    }

    fn make_valid_archive(new_binary: &[u8], desktop_template: &[u8], pins_json: &[u8]) -> Vec<u8> {
        let mut entries: Vec<(&str, u8, &[u8])> = vec![
            ("yt-music-gpui", b'0', new_binary),
            ("yt-music-gpui.desktop", b'0', desktop_template),
            ("yt-music-gpui.svg", b'0', b"<svg>v2</svg>"),
            ("runtime-pins.json", b'0', pins_json),
        ];
        for name in LICENSES {
            entries.push((name, b'0', b"license-v2"));
        }
        build_tar_gz(&entries)
    }

    fn setup_fake_home(
        ytdlp_bytes: &[u8],
        deno_version: &str,
    ) -> (tempfile::TempDir, InstallPaths, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let home = root.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let paths = InstallPaths::from_roots(home, None).unwrap();

        let old_bin = b"#!/bin/sh\necho 'yt-music-gpui 0.2.53'\n";
        let old_desktop = render_desktop_entry(
            b"[Desktop Entry]\nExec=yt-music-gpui\n",
            paths.target("yt-music-gpui").unwrap(),
        )
        .unwrap();
        let old_svg = b"<svg>v1</svg>";
        let deno_script = format!("#!/bin/sh\necho 'deno {deno_version} (release)'\n");

        let mut manifest = Manifest::new();
        let seed: Vec<(&str, &[u8], u32)> = vec![
            ("yt-music-gpui", old_bin, 0o755),
            ("yt-music-gpui.desktop", &old_desktop, 0o644),
            ("yt-music-gpui.svg", old_svg, 0o644),
            ("yt-dlp", ytdlp_bytes, 0o755),
            ("deno", deno_script.as_bytes(), 0o755),
        ];
        for (name, bytes, mode) in seed {
            let dest = paths.target(name).unwrap();
            atomic_write_safe(dest, bytes, mode).unwrap();
            manifest.insert(
                name.into(),
                ManifestEntry {
                    path: dest.to_string_lossy().into_owned(),
                    sha256: sha256_hex(bytes),
                    previous_sha256: None,
                },
            );
        }
        for name in LICENSES {
            let dest = paths.target(name).unwrap();
            atomic_write_safe(dest, b"license-v1", 0o644).unwrap();
            manifest.insert(
                (*name).into(),
                ManifestEntry {
                    path: dest.to_string_lossy().into_owned(),
                    sha256: sha256_hex(b"license-v1"),
                    previous_sha256: None,
                },
            );
        }
        atomic_write_safe(
            &paths.manifest,
            &serde_json::to_vec(&manifest).unwrap(),
            0o600,
        )
        .unwrap();
        let bin = paths.target("yt-music-gpui").unwrap().to_path_buf();
        (root, paths, bin)
    }

    fn start_fixture_server(routes: HashMap<String, Vec<u8>>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = Arc::new(routes);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let routes = Arc::clone(&routes);
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut buf = [0_u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    if let Some(body) = routes.get(path) {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                });
            }
        });
        format!("http://{addr}")
    }

    fn test_client() -> reqwest::blocking::Client {
        reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
    }

    fn make_pins_json(ytdlp_bytes: &[u8], deno_version: &str) -> Vec<u8> {
        format!(
            r#"{{"ytdlp_version":"2026.03.17","ytdlp_sha256":"{}","deno_version":"{deno_version}","deno_sha256":"{}","deno_size":42000000}}"#,
            sha256_hex(ytdlp_bytes),
            "b".repeat(64)
        )
        .into_bytes()
    }

    fn fixture_routes(
        version: Version,
        archive: &[u8],
        sha_override: Option<String>,
        commit_sha: &str,
        tag_sha: &str,
    ) -> HashMap<String, Vec<u8>> {
        let archive_name = format!("yt-music-gpui-{version}-x86_64-linux.tar.gz");
        let sha_hex = sha_override.unwrap_or_else(|| sha256_hex(archive));
        let mut routes = HashMap::new();
        routes.insert(
            format!("/api/git/ref/tags/v{version}"),
            format!(r#"{{"object":{{"sha":"{tag_sha}","type":"tag"}}}}"#).into_bytes(),
        );
        routes.insert(
            format!("/api/git/tags/{tag_sha}"),
            format!(r#"{{"object":{{"sha":"{commit_sha}","type":"commit"}}}}"#).into_bytes(),
        );
        routes.insert(format!("/dl/v{version}/{archive_name}"), archive.to_vec());
        routes.insert(
            format!("/dl/v{version}/{archive_name}.sha256"),
            format!("{sha_hex}  {archive_name}\n").into_bytes(),
        );
        routes.insert(
            format!("/api/attestations/sha256:{sha_hex}"),
            br#"{"attestations":[{"bundle":{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}}]}"#
                .to_vec(),
        );
        routes
    }

    #[test]
    fn desktop_entry_escaping_matches_installer() {
        let rendered = render_desktop_entry(
            b"[Desktop Entry]\nName=YouTube Music\nExec=yt-music-gpui\n",
            Path::new("/home/a$b%c\"d/yt-music-gpui"),
        )
        .unwrap();
        let text = String::from_utf8(rendered).unwrap();
        assert!(text.contains(
            r#"Exec=/bin/sh -c "exec \\"\\$1\\"" sh "/home/a\\$b%%c\\"d/yt-music-gpui""#
        ));
    }

    #[test]
    fn unpack_rejects_symlinks_paths_and_missing_files() {
        let bad_link = build_tar_gz(&[("yt-music-gpui", b'2', b"")]);
        assert!(unpack_release_tar_gz(&bad_link).is_err());

        let bad_path = build_tar_gz(&[("../yt-music-gpui", b'0', b"x")]);
        assert!(unpack_release_tar_gz(&bad_path).is_err());

        let incomplete = build_tar_gz(&[("yt-music-gpui", b'0', b"x")]);
        assert!(unpack_release_tar_gz(&incomplete).is_err());
    }

    #[test]
    fn verifies_provenance_json_fields_strictly() {
        let ver = v(0, 2, 54);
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
    fn end_to_end_upgrade_preserves_modified_desktop_and_clears_previous_sha() {
        let ytdlp = b"fake-ytdlp-zipapp";
        let (_root, paths, bin) = setup_fake_home(ytdlp, "2.9.8");
        // User customized their .desktop file; updater must keep it untouched.
        let desktop_path = paths.target("yt-music-gpui.desktop").unwrap();
        let custom_desktop = b"[Desktop Entry]\nName=My Custom Music\nExec=custom\n";
        atomic_write_safe(desktop_path, custom_desktop, 0o644).unwrap();

        let new_bin = b"#!/bin/sh\necho 'yt-music-gpui 0.2.54'\n";
        let pins = make_pins_json(ytdlp, "2.9.8");
        let archive = make_valid_archive(new_bin, b"[Desktop Entry]\nExec=yt-music-gpui\n", &pins);
        let commit_sha = "1".repeat(40);
        let tag_sha = "2".repeat(40);
        let base = start_fixture_server(fixture_routes(
            v(0, 2, 54),
            &archive,
            None,
            &commit_sha,
            &tag_sha,
        ));
        let client = test_client();
        let seen_commit = Arc::new(Mutex::new(String::new()));
        let seen_commit_clone = Arc::clone(&seen_commit);
        let verify_prov = move |target: &ProvenanceTarget<'_>| {
            *seen_commit_clone.lock().unwrap() = target.commit_sha.to_owned();
            Ok(())
        };
        let mut write_file = atomic_write_safe;
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{base}/api"),
            release_download_base: &format!("{base}/dl"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &verify_prov,
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut write_file,
        };

        install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap();

        assert_eq!(*seen_commit.lock().unwrap(), commit_sha);
        assert_eq!(fs::read(&bin).unwrap(), new_bin);
        assert_eq!(fs::read(desktop_path).unwrap(), custom_desktop);
        assert_eq!(
            fs::read(paths.target("yt-music-gpui.svg").unwrap()).unwrap(),
            b"<svg>v2</svg>"
        );
        let (manifest, _) = load_and_validate_manifest(&paths).unwrap();
        assert_eq!(manifest["yt-music-gpui"].sha256, sha256_hex(new_bin));
        assert_eq!(manifest["yt-music-gpui"].previous_sha256, None);
    }

    #[test]
    fn rejects_sha_mismatch_attestation_failure_and_changed_runtime_pins_without_touching_install()
    {
        let ytdlp = b"fake-ytdlp-zipapp";
        let (_root, paths, bin) = setup_fake_home(ytdlp, "2.9.8");
        let original_bin = fs::read(&bin).unwrap();
        let new_bin = b"#!/bin/sh\necho 'yt-music-gpui 0.2.54'\n";
        let pins = make_pins_json(ytdlp, "2.9.8");
        let archive = make_valid_archive(new_bin, b"[Desktop Entry]\nExec=yt-music-gpui\n", &pins);
        let commit_sha = "3".repeat(40);
        let tag_sha = "4".repeat(40);
        let client = test_client();

        // 1. SHA-256 mismatch
        let bad_sha_base = start_fixture_server(fixture_routes(
            v(0, 2, 54),
            &archive,
            Some("f".repeat(64)),
            &commit_sha,
            &tag_sha,
        ));
        let mut write_file = atomic_write_safe;
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{bad_sha_base}/api"),
            release_download_base: &format!("{bad_sha_base}/dl"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| Ok(()),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut write_file,
        };
        let err = install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap_err();
        assert!(matches!(install_failure(err), InstallFailure::Other(_)));
        assert_eq!(fs::read(&bin).unwrap(), original_bin);

        // 2. Attestation failure (never falls back to checksum-only)
        let good_base = start_fixture_server(fixture_routes(
            v(0, 2, 54),
            &archive,
            None,
            &commit_sha,
            &tag_sha,
        ));
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{good_base}/api"),
            release_download_base: &format!("{good_base}/dl"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| bail!("gh attestation verify failed"),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut write_file,
        };
        let err = install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap_err();
        assert!(matches!(install_failure(err), InstallFailure::Other(_)));
        assert_eq!(fs::read(&bin).unwrap(), original_bin);

        // 3. Changed yt-dlp pin forces manual installer
        let changed_pins = make_pins_json(b"newer-ytdlp-bytes", "2.9.8");
        let changed_archive = make_valid_archive(
            new_bin,
            b"[Desktop Entry]\nExec=yt-music-gpui\n",
            &changed_pins,
        );
        let pin_base = start_fixture_server(fixture_routes(
            v(0, 2, 54),
            &changed_archive,
            None,
            &commit_sha,
            &tag_sha,
        ));
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{pin_base}/api"),
            release_download_base: &format!("{pin_base}/dl"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| Ok(()),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut write_file,
        };
        let err = install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap_err();
        assert!(matches!(
            install_failure(err),
            InstallFailure::RuntimeUpgradeRequired(reason) if reason.contains("yt-dlp")
        ));
        assert_eq!(fs::read(&bin).unwrap(), original_bin);

        // 4. Changed private Deno pin also forces the manual installer
        let deno_pins = make_pins_json(ytdlp, "2.9.9");
        let deno_archive = make_valid_archive(
            new_bin,
            b"[Desktop Entry]\nExec=yt-music-gpui\n",
            &deno_pins,
        );
        let deno_base = start_fixture_server(fixture_routes(
            v(0, 2, 54),
            &deno_archive,
            None,
            &commit_sha,
            &tag_sha,
        ));
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{deno_base}/api"),
            release_download_base: &format!("{deno_base}/dl"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| Ok(()),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut write_file,
        };
        let err = install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap_err();
        assert!(matches!(
            install_failure(err),
            InstallFailure::RuntimeUpgradeRequired(reason) if reason.contains("Deno runtime to 2.9.9")
        ));
        assert_eq!(fs::read(&bin).unwrap(), original_bin);
    }

    #[test]
    fn refuses_modified_binary_unsafe_dirs_and_rolls_back_on_write_error() {
        let ytdlp = b"fake-ytdlp-zipapp";
        let (_root, paths, bin) = setup_fake_home(ytdlp, "2.9.8");
        let original_bin = fs::read(&bin).unwrap();
        let original_svg = fs::read(paths.target("yt-music-gpui.svg").unwrap()).unwrap();
        let new_bin = b"#!/bin/sh\necho 'yt-music-gpui 0.2.54'\n";
        let pins = make_pins_json(ytdlp, "2.9.8");
        let archive = make_valid_archive(new_bin, b"[Desktop Entry]\nExec=yt-music-gpui\n", &pins);
        let commit_sha = "5".repeat(40);
        let tag_sha = "6".repeat(40);
        let base = start_fixture_server(fixture_routes(
            v(0, 2, 54),
            &archive,
            None,
            &commit_sha,
            &tag_sha,
        ));
        let client = test_client();

        // 1. Mid-install failure writing the binary rolls back already-updated svg and manifest
        let bin_target = bin.clone();
        let mut failing_write = move |path: &Path, content: &[u8], mode: u32| -> Result<()> {
            if path == bin_target.as_path() {
                bail!("simulated disk full on binary replacement");
            }
            atomic_write_safe(path, content, mode)
        };
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{base}/api"),
            release_download_base: &format!("{base}/dl"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| Ok(()),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut failing_write,
        };
        assert!(install_release_with(&paths, v(0, 2, 54), &mut hooks).is_err());
        assert_eq!(fs::read(&bin).unwrap(), original_bin);
        assert_eq!(
            fs::read(paths.target("yt-music-gpui.svg").unwrap()).unwrap(),
            original_svg
        );
        let (manifest, _) = load_and_validate_manifest(&paths).unwrap();
        assert_eq!(
            manifest["yt-music-gpui.svg"].sha256,
            sha256_hex(&original_svg)
        );
        assert_eq!(manifest["yt-music-gpui"].previous_sha256, None);

        // 2. Interrupted-update recovery: manifest has previous_sha256 matching on-disk binary
        let mut interrupted = manifest;
        interrupted
            .get_mut("yt-music-gpui")
            .unwrap()
            .previous_sha256 = Some(sha256_hex(&original_bin));
        interrupted.get_mut("yt-music-gpui").unwrap().sha256 = "9".repeat(64);
        atomic_write_safe(
            &paths.manifest,
            &serde_json::to_vec(&interrupted).unwrap(),
            0o600,
        )
        .unwrap();
        let mut ok_write = atomic_write_safe;
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{base}/api"),
            release_download_base: &format!("{base}/dl"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| Ok(()),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut ok_write,
        };
        install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap();
        assert_eq!(fs::read(&bin).unwrap(), new_bin);

        // 3. Externally modified binary is refused
        atomic_write_safe(&bin, b"custom-user-binary", 0o755).unwrap();
        let err = install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap_err();
        assert!(err.to_string().contains("modified outside the installer"));

        // 4. Group-writable directory is rejected
        let bin_dir = bin.parent().unwrap();
        let orig_mode = fs::metadata(bin_dir).unwrap().permissions().mode();
        fs::set_permissions(bin_dir, fs::Permissions::from_mode(orig_mode | 0o020)).unwrap();
        assert!(open_safe_dir(bin_dir, false).is_err());
        fs::set_permissions(bin_dir, fs::Permissions::from_mode(orig_mode)).unwrap();
    }

    #[test]
    fn find_safe_gh_resolves_mise_shim_and_prefers_direct_binary() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();

        let mise_dir = root.path().join("mise-bin");
        let shims_dir = root.path().join("shims");
        let real_dir = root.path().join("real-gh");
        let direct_dir = root.path().join("direct-gh");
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

    #[test]
    #[ignore = "downloads live v0.2.53 from GitHub and runs unauthenticated gh attestation verify"]
    fn live_v0_2_53_verified_install_into_fake_home() {
        let real_ytdlp = PathBuf::from(std::env::var_os("HOME").unwrap())
            .join(".local/share/yt-music-gpui/yt-dlp");
        let ytdlp_bytes = fs::read(&real_ytdlp)
            .expect("seed fake home with installed yt-dlp matching v0.2.53 pin");
        let (_root, paths, bin) = setup_fake_home(&ytdlp_bytes, "2.9.8");
        let path_env = std::env::var_os("PATH");
        let gh_path = find_safe_gh(path_env.as_deref())
            .expect("gh CLI must be installed for live attestation test");
        let client = download_client().unwrap();
        let verify_prov =
            |target: &ProvenanceTarget<'_>| verify_provenance_with_gh(&gh_path, target);
        let mut write_file = atomic_write_safe;
        let mut hooks = InstallHooks {
            client,
            api_base: GITHUB_API_BASE,
            release_download_base: GITHUB_RELEASE_DOWNLOAD_BASE,
            enforce_allowlist: true,
            path_env,
            verify_provenance: &verify_prov,
            verify_libraries: &check_required_shared_libraries,
            verify_binary: &verify_staged_binary,
            write_file: &mut write_file,
        };

        install_release_with(&paths, v(0, 2, 53), &mut hooks).unwrap();

        let output = Command::new(&bin).arg("--version").output().unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.starts_with("yt-music-gpui 0.2.53\n"),
            "unexpected installed version output: {stdout}"
        );
        let (manifest, _) = load_and_validate_manifest(&paths).unwrap();
        assert_eq!(manifest["yt-music-gpui"].previous_sha256, None);
    }
}
