//! Authenticated self-updater for Linux x86_64 home-folder installations.
//!
//! Downloads the official release archive directly in Rust, resolves the release
//! tag to its commit (peeling annotated tags), verifies both the published
//! SHA-256 digest and a signed Sigstore SLSA v1 build provenance attestation
//! natively in Rust, downloads the yt-dlp and Deno the archive pins when the
//! installed copies differ, checks them and the system libraries before
//! touching installed files, preserves user-modified files, and updates the
//! manifest and targets atomically with rollback support. Never downloads or
//! executes `install.sh`, and never falls back to checksum-only installation.

use super::Version;
use super::release::{
    BINARY_CHECK_TIMEOUT, GITHUB_API_BASE, GITHUB_RELEASE_DOWNLOAD_BASE, ReleaseSource,
    VerifyProvenanceFn, download_bytes, download_client, find_safe_tool_on_path, is_sha256_hex,
    open_safe_dir, path_to_cstr, run_command_with_timeout, sha256_hex, stat_fd,
    verify_provenance_native,
};
use anyhow::{Context, Result, anyhow, bail};
use flate2::read::{DeflateDecoder, GzDecoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::{CString, OsString},
    fs,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, MutexGuard, PoisonError},
};

const MAX_ARCHIVE_DOWNLOAD_BYTES: usize = 150_000_000;
const MAX_YTDLP_DOWNLOAD_BYTES: usize = 20_000_000;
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

/// In the order they are replaced. The app needs exactly its own yt-dlp, so those two come last
/// and together: an update cut short before them leaves a pair that works.
const INSTALL_ORDER: &[&str] = &[
    "deno",
    "yt-music-gpui.desktop",
    "yt-music-gpui.svg",
    "LICENSE",
    "LICENSE-APACHE",
    "LICENSE-FEATHER",
    "LICENSE-LUCIDE",
    "LICENSE-VIEWPORTER",
    "NOTICE",
    "OFL.txt",
    "yt-dlp",
    "yt-music-gpui",
];

/// The release archive only names these with their hashes. They come from their own projects,
/// and only when the installed copy differs.
const HELPERS: &[&str] = &["yt-dlp", "deno"];

const STAGE_PREFIX: &str = ".yt-music-update-";

/// The yt-dlp the running app started with, under a name no update replaces.
const RUNNING_YTDLP: &str = ".yt-dlp-running";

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

fn open_safe_file(path: &Path) -> Result<(fs::File, u32)> {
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
    Ok((fs::File::from(owned), info.st_mode & 0o777))
}

fn installed_sha256(path: &Path) -> Result<(String, u32)> {
    let (mut file, mode) = open_safe_file(path)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).with_context(|| format!("Could not read {}", path.display()))?;
    Ok((super::release::hex(&hash.finalize()), mode))
}

fn read_safe_file(path: &Path) -> Result<(Vec<u8>, u32)> {
    let (mut file, mode) = open_safe_file(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("Could not read {}", path.display()))?;
    Ok((bytes, mode))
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
    sync_parent(replace_file(path, content, mode)?, path)
}

fn sync_parent(dir: fs::File, path: &Path) -> Result<()> {
    dir.sync_all()
        .with_context(|| format!("Could not sync the directory containing {}", path.display()))
}

/// Return the open parent directory once the new file is visible.
fn replace_file(path: &Path, content: &[u8], mode: u32) -> Result<fs::File> {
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
        Ok(())
    })();

    if write_result.is_err() {
        unsafe {
            libc::unlinkat(dir_fd.as_raw_fd(), c_tmp.as_ptr(), 0);
        }
    }
    write_result.with_context(|| format!("Could not write {}", path.display()))?;
    Ok(dir_fd.into())
}

fn load_and_validate_manifest(paths: &InstallPaths) -> Result<(Manifest, Vec<u8>)> {
    let (raw, _) = read_safe_file(&paths.manifest)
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

/// The word after `prefix` on the first line the program prints.
fn reported_version(program: &Path, args: &[&str], prefix: &str) -> Result<String> {
    let mut command = Command::new(program);
    command.env_clear().args(args);
    if let Some(path_env) = std::env::var_os("PATH") {
        command.env("PATH", path_env);
    }
    let output = run_command_with_timeout(command, BINARY_CHECK_TIMEOUT)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .next()
        .filter(|_| output.status.success())
        .and_then(|line| line.strip_prefix(prefix)?.split(' ').next())
        .map(str::to_owned)
        .with_context(|| format!("{} does not run on this system", program.display()))
}

fn ytdlp_version(ytdlp: &Path) -> Result<String> {
    let args = ["--ignore-config", "--no-plugin-dirs", "--version"];
    reported_version(ytdlp, &args, "")
}

fn deno_version(deno: &Path) -> Result<String> {
    reported_version(deno, &["--version"], "deno ")
}

fn download_pinned(
    hooks: &InstallHooks<'_>,
    path: &str,
    max_bytes: usize,
    sha256: &str,
) -> Result<Vec<u8>> {
    let bytes = download_bytes(
        hooks.client,
        &format!("{}/{path}", hooks.helper_download_base),
        None,
        max_bytes,
        hooks.enforce_allowlist,
    )?;
    if sha256_hex(&bytes) != sha256 {
        bail!("{path} does not match the hash this release pins");
    }
    Ok(bytes)
}

/// Reads the only file in Deno's release zip, which has already matched its pinned hash.
fn unzip_deno(archive: &[u8]) -> Result<Vec<u8>> {
    const DEFLATED: [u8; 2] = [8, 0];
    let length = |start: usize| {
        archive
            .get(start..start + 2)
            .map(|bytes| usize::from(u16::from_le_bytes([bytes[0], bytes[1]])))
    };
    let body = (|| {
        let name = 30..30 + length(26)?;
        let deno = archive.starts_with(b"PK\x03\x04")
            && archive.get(8..10)? == DEFLATED
            && archive.get(name.clone())? == b"deno";
        deno.then_some(archive.get(name.end + length(28)?..)?)
    })()
    .context("Unexpected Deno release archive")?;
    let mut deno = Vec::new();
    DeflateDecoder::new(body)
        .take(MAX_ENTRY_BYTES as u64 + 1)
        .read_to_end(&mut deno)
        .context("Could not unpack Deno")?;
    if deno.len() > MAX_ENTRY_BYTES {
        bail!("Deno exceeds the size limit");
    }
    Ok(deno)
}

fn stage_helper(stage: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let staged = stage.join(name);
    fs::write(&staged, bytes)?;
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o700))?;
    Ok(staged)
}

/// Downloads each helper whose installed copy is not the one this release pins.
fn changed_helpers(
    paths: &InstallPaths,
    manifest: &Manifest,
    pins: &RuntimePins,
    stage: &Path,
    hooks: &InstallHooks<'_>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let installed_helper = |name| -> Result<Option<(String, u32)>> {
        let path = paths.target(name)?;
        if !file_exists_in_safe_dir(path)? {
            return Ok(None);
        }
        if !manifest.contains_key(name) {
            bail!(
                "Existing file is not tracked in install-manifest.json: {}",
                path.display()
            );
        }
        installed_sha256(path).map(Some)
    };
    let mut changed = BTreeMap::new();

    let same_ytdlp = installed_helper("yt-dlp")?
        .is_some_and(|(hash, mode)| mode & 0o100 != 0 && hash == pins.ytdlp_sha256);
    let same_deno = match installed_helper("deno")? {
        Some((hash, _)) => {
            let untouched = manifest.get("deno").is_some_and(|entry| {
                entry.sha256 == hash || entry.previous_sha256.as_ref() == Some(&hash)
            });
            untouched
                && deno_version(paths.target("deno")?)
                    .is_ok_and(|version| version == pins.deno_version)
        }
        None => find_safe_tool_on_path("deno", hooks.path_env.as_deref()).is_some_and(|deno| {
            // DenoJsRuntime.MIN_SUPPORTED_VERSION in the reviewed yt-dlp. A new
            // extractor can raise it, so use the release's pin when replacing yt-dlp.
            let minimum = if same_ytdlp {
                "2.3.0"
            } else {
                &pins.deno_version
            };
            deno_version(&deno)
                .ok()
                .and_then(|version| Version::parse_semver(&version))
                .zip(Version::parse_semver(minimum))
                .is_some_and(|(installed, required)| installed >= required)
        }),
    };

    if !same_ytdlp {
        let ytdlp = download_pinned(
            hooks,
            &format!(
                "yt-dlp/yt-dlp/releases/download/{}/yt-dlp",
                pins.ytdlp_version
            ),
            MAX_YTDLP_DOWNLOAD_BYTES,
            &pins.ytdlp_sha256,
        )?;
        if ytdlp_version(&stage_helper(stage, "yt-dlp", &ytdlp)?)? != pins.ytdlp_version {
            bail!("Downloaded yt-dlp reported an unexpected version");
        }
        changed.insert("yt-dlp".into(), ytdlp);
    }
    if !same_deno {
        let archive = download_pinned(
            hooks,
            &format!(
                "denoland/deno/releases/download/v{}/deno-x86_64-unknown-linux-gnu.zip",
                pins.deno_version
            ),
            usize::try_from(pins.deno_size)?,
            &pins.deno_sha256,
        )?;
        let deno = unzip_deno(&archive)?;
        if deno_version(&stage_helper(stage, "deno", &deno)?)? != pins.deno_version {
            bail!("Downloaded Deno reported an unexpected version");
        }
        changed.insert("deno".into(), deno);
    }
    Ok(changed)
}

/// Gives the running app a yt-dlp that stays the same when an update replaces the installed one:
/// signed-in playback needs exactly the version this app was built with.
pub fn hold_ytdlp(installed: &Path) -> PathBuf {
    let running = installed.with_file_name(RUNNING_YTDLP);
    let _ = fs::remove_file(&running);
    match fs::hard_link(installed, &running) {
        Ok(()) => running,
        Err(_) => installed.to_owned(),
    }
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

type WriteFileFn<'a> = &'a mut dyn FnMut(&Path, &[u8], u32) -> Result<fs::File>;
type VerifyBinaryFn<'a> = &'a dyn Fn(&Path, &[u8], Version) -> Result<()>;

fn verify_installed_binary(path: &Path, manifest: &Manifest) -> Result<()> {
    let entry = manifest
        .get("yt-music-gpui")
        .ok_or_else(|| anyhow!("Install manifest does not track yt-music-gpui"))?;
    let (hash, _) = installed_sha256(path)
        .context("Could not safely read the currently installed yt-music-gpui binary")?;
    if hash != entry.sha256 && entry.previous_sha256.as_deref() != Some(hash.as_str()) {
        bail!("The installed yt-music-gpui binary was modified outside the installer.");
    }
    Ok(())
}

static REPLACING_FILES: Mutex<()> = Mutex::new(());

/// Waits for an update that is replacing the installed files, so quitting can't leave the
/// new helpers beside the old app. No other update starts while the guard lives.
pub fn finish_staged_update() -> MutexGuard<'static, ()> {
    REPLACING_FILES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn apply_staged_files(
    paths: &InstallPaths,
    mut unpacked: BTreeMap<String, Vec<u8>>,
    manifest: &mut Manifest,
    original_manifest_raw: &[u8],
    write_fn: WriteFileFn<'_>,
) -> Result<()> {
    let _replacing = finish_staged_update();
    let bin_path = paths.target("yt-music-gpui")?;
    verify_installed_binary(bin_path, manifest)?;

    let mut plans = Vec::new();
    for &name in INSTALL_ORDER {
        let Some(raw_content) = unpacked.remove(name) else {
            continue;
        };
        let dest = paths.target(name)?.to_path_buf();
        let content = if name == "yt-music-gpui.desktop" {
            render_desktop_entry(&raw_content, bin_path)?
        } else {
            raw_content
        };
        let is_helper = HELPERS.contains(&name);
        let mode = if is_helper || name == "yt-music-gpui" {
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
                let (current_bytes, current_mode) = read_safe_file(&dest)?;
                let current_hash = sha256_hex(&current_bytes);
                let matches_manifest = current_hash == entry.sha256
                    || entry.previous_sha256.as_deref() == Some(current_hash.as_str());
                // The app only runs the helpers it pins, so a changed copy is no use to keep.
                if !matches_manifest && !is_helper {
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
                (Some((current_bytes, current_mode)), prev_for_phase)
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

    let write_manifest = |manifest: &Manifest, write: WriteFileFn<'_>| {
        let dir = write(&paths.manifest, &serde_json::to_vec(manifest)?, 0o600)?;
        sync_parent(dir, &paths.manifest)
    };
    let mut applied = 0;
    let result = plans.iter().try_for_each(|plan| {
        let mut entry = ManifestEntry {
            path: plan.dest.to_string_lossy().into_owned(),
            sha256: plan.new_sha256.clone(),
            previous_sha256: plan.previous_hash_for_phase.clone(),
        };
        manifest.insert(plan.name.to_owned(), entry.clone());
        write_manifest(manifest, write_fn)?;

        let dir = write_fn(&plan.dest, &plan.content, plan.mode)?;
        // A failed directory sync does not undo the rename.
        applied += 1;
        sync_parent(dir, &plan.dest)?;

        if entry.previous_sha256.take().is_some() {
            manifest.insert(plan.name.to_owned(), entry);
            write_manifest(manifest, write_fn)?;
        }
        Ok(())
    });
    if result.is_err() {
        rollback(paths, &plans[..applied], manifest, original_manifest_raw);
    }
    result
}

fn rollback(
    paths: &InstallPaths,
    applied: &[FilePlan],
    manifest: &mut Manifest,
    original_manifest_raw: &[u8],
) {
    let mut all_restored = true;
    for plan in applied.iter().rev() {
        if let Some((original_bytes, mode)) = &plan.rollback_original {
            if atomic_write_safe(&plan.dest, original_bytes, *mode).is_err() {
                all_restored = false;
            }
        } else {
            let unlinked = match (plan.dest.parent(), plan.dest.file_name()) {
                (Some(parent), Some(name)) => open_safe_dir(parent, false)
                    .and_then(|dir_fd| {
                        let cname = path_to_cstr(name)?;
                        let rc = unsafe { libc::unlinkat(dir_fd.as_raw_fd(), cname.as_ptr(), 0) };
                        if rc == 0
                            || io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT)
                        {
                            Ok(())
                        } else {
                            Err(anyhow!("unlinkat failed"))
                        }
                    })
                    .is_ok(),
                _ => false,
            };
            if !unlinked {
                all_restored = false;
            }
        }
    }
    if all_restored {
        let _ = atomic_write_safe(&paths.manifest, original_manifest_raw, 0o600);
        return;
    }
    // Some files are old again and some are still new. Record both hashes for each, as Phase 1
    // does, or the next attempt takes the restored ones for files the user changed.
    for plan in applied {
        if let Some(entry) = manifest.get_mut(plan.name) {
            entry
                .previous_sha256
                .clone_from(&plan.previous_hash_for_phase);
        }
    }
    if let Ok(mixed) = serde_json::to_vec(manifest) {
        let _ = atomic_write_safe(&paths.manifest, &mixed, 0o600);
    }
}

struct InstallHooks<'a> {
    client: &'a reqwest::blocking::Client,
    api_base: &'a str,
    release_download_base: &'a str,
    helper_download_base: &'a str,
    enforce_allowlist: bool,
    path_env: Option<OsString>,
    verify_provenance: VerifyProvenanceFn<'a>,
    verify_libraries: &'a dyn Fn() -> Result<()>,
    verify_binary: VerifyBinaryFn<'a>,
    write_file: WriteFileFn<'a>,
}

/// An update that was killed leaves its downloads behind. Only one app runs, so none is in use.
fn remove_leftover_stages(private: &Path) {
    for entry in fs::read_dir(private).into_iter().flatten().flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGE_PREFIX)
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn install_release_with(
    paths: &InstallPaths,
    version: Version,
    hooks: &mut InstallHooks<'_>,
) -> Result<()> {
    // Validate the manifest and installed binary before downloading anything.
    let (mut manifest, original_manifest_raw) = load_and_validate_manifest(paths)?;
    verify_installed_binary(paths.target("yt-music-gpui")?, &manifest)?;

    // The staged binary runs its own version check, and /tmp is often mounted noexec.
    // Stage in the private folder, in the home folder beside the installed app.
    let private = paths
        .manifest
        .parent()
        .ok_or_else(|| anyhow!("Install manifest has no parent directory"))?;
    remove_leftover_stages(private);
    let stage = tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .tempdir_in(private)
        .context("Could not create private staging directory")?;
    fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;

    let source = ReleaseSource {
        client: hooks.client,
        api_base: hooks.api_base,
        download_base: hooks.release_download_base,
        enforce_allowlist: hooks.enforce_allowlist,
        verify_provenance: hooks.verify_provenance,
    };
    let archive_name = format!("yt-music-gpui-{version}-x86_64-linux.tar.gz");
    let archive_bytes = source.download_verified(
        stage.path(),
        version,
        &archive_name,
        MAX_ARCHIVE_DOWNLOAD_BYTES,
    )?;

    let mut unpacked = unpack_release_tar_gz(&archive_bytes)?;
    drop(archive_bytes);
    let pins_bytes = unpacked
        .get("runtime-pins.json")
        .ok_or_else(|| anyhow!("Release archive is missing runtime-pins.json"))?;
    let pins = RuntimePins::parse(pins_bytes)?;

    (hooks.verify_libraries)()?;

    let staged_binary = unpacked
        .get("yt-music-gpui")
        .ok_or_else(|| anyhow!("Release archive is missing yt-music-gpui"))?;
    (hooks.verify_binary)(stage.path(), staged_binary, version)?;
    unpacked.extend(changed_helpers(
        paths,
        &manifest,
        &pins,
        stage.path(),
        hooks,
    )?);

    apply_staged_files(
        paths,
        unpacked,
        &mut manifest,
        &original_manifest_raw,
        hooks.write_file,
    )
}

pub fn install_release(version: Version) -> Result<()> {
    let paths = InstallPaths::from_env()?;
    let path_env = std::env::var_os("PATH");
    let client = download_client()?;

    let mut write_file = replace_file;
    let mut hooks = InstallHooks {
        client,
        api_base: GITHUB_API_BASE,
        release_download_base: GITHUB_RELEASE_DOWNLOAD_BASE,
        helper_download_base: "https://github.com",
        enforce_allowlist: true,
        path_env,
        verify_provenance: &verify_provenance_native,
        verify_libraries: &check_required_shared_libraries,
        verify_binary: &verify_staged_binary,
        write_file: &mut write_file,
    };

    install_release_with(&paths, version, &mut hooks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::collections::HashMap;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::time::Duration;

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
        let verify_prov = move |target: &super::super::release::ProvenanceTarget<'_>| {
            *seen_commit_clone.lock().unwrap() = target.commit_sha.to_owned();
            Ok(())
        };
        let private = paths.manifest.parent().unwrap().to_path_buf();
        // /tmp can be mounted noexec, so the staged binary must run from the home folder.
        let verify_binary = |stage: &Path, bytes: &[u8], version: Version| {
            assert!(stage.starts_with(&private), "{}", stage.display());
            verify_staged_binary(stage, bytes, version)
        };
        let mut write_file = replace_file;
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{base}/api"),
            release_download_base: &format!("{base}/dl"),
            helper_download_base: &format!("{base}/helpers"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &verify_prov,
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_binary,
            write_file: &mut write_file,
        };

        install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap();

        let leftovers: Vec<_> = fs::read_dir(&private)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(STAGE_PREFIX))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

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
    fn rejects_sha_mismatch_attestation_failure_and_tampered_helpers_without_touching_install() {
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
        let mut write_file = replace_file;
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{bad_sha_base}/api"),
            release_download_base: &format!("{bad_sha_base}/dl"),
            helper_download_base: &format!("{bad_sha_base}/helpers"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| Ok(()),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut write_file,
        };
        let err = install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap_err();
        assert!(err.to_string().contains("SHA-256"), "{err}");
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
            helper_download_base: &format!("{good_base}/helpers"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| bail!("sigstore provenance verification failed"),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut write_file,
        };
        let err = install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap_err();
        assert!(err.to_string().contains("provenance"), "{err}");
        assert_eq!(fs::read(&bin).unwrap(), original_bin);

        // 3. A helper that differs from its pin
        let changed_pins = make_pins_json(b"newer-ytdlp-bytes", "2.9.8");
        let changed_archive = make_valid_archive(
            new_bin,
            b"[Desktop Entry]\nExec=yt-music-gpui\n",
            &changed_pins,
        );
        let mut routes = fixture_routes(v(0, 2, 54), &changed_archive, None, &commit_sha, &tag_sha);
        routes.insert(
            "/helpers/yt-dlp/yt-dlp/releases/download/2026.03.17/yt-dlp".into(),
            b"tampered-ytdlp-bytes".to_vec(),
        );
        let pin_base = start_fixture_server(routes);
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{pin_base}/api"),
            release_download_base: &format!("{pin_base}/dl"),
            helper_download_base: &format!("{pin_base}/helpers"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| Ok(()),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut write_file,
        };
        let err = install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap_err();
        assert!(err.to_string().contains("does not match"), "{err}");
        assert_eq!(fs::read(&bin).unwrap(), original_bin);
        assert_eq!(fs::read(paths.target("yt-dlp").unwrap()).unwrap(), ytdlp);
    }

    fn zip_deno(deno: &[u8]) -> Vec<u8> {
        let mut zip = vec![0; 30];
        zip[..4].copy_from_slice(b"PK\x03\x04");
        zip[8] = 8;
        zip[26] = 4;
        zip.extend_from_slice(b"deno");
        let mut encoder = flate2::write::DeflateEncoder::new(zip, Compression::fast());
        encoder.write_all(deno).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn verifies_a_helper_after_an_inherited_writer_closes() {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("deno");
        crate::os::write_executable(&helper, "#!/bin/sh\necho 'deno 2.9.8'\n");
        let writer = fs::OpenOptions::new().write(true).open(&helper).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                drop(writer);
            });
            assert_eq!(deno_version(&helper).unwrap(), "2.9.8");
        });
    }

    #[test]
    fn a_release_with_newer_helpers_installs_them_while_the_running_app_keeps_its_own() {
        let old_ytdlp = b"#!/bin/sh\necho 2026.03.17\n";
        let (_root, paths, bin) = setup_fake_home(old_ytdlp, "2.9.8");
        let running_ytdlp = hold_ytdlp(paths.target("yt-dlp").unwrap());

        let new_bin = b"#!/bin/sh\necho 'yt-music-gpui 0.2.54'\n";
        let new_ytdlp = b"#!/bin/sh\necho 2026.12.12\n";
        let new_deno = b"#!/bin/sh\necho 'deno 2.9.9 (release)'\n";
        let deno_zip = zip_deno(new_deno);
        let pins = format!(
            r#"{{"ytdlp_version":"2026.12.12","ytdlp_sha256":"{}","deno_version":"2.9.9","deno_sha256":"{}","deno_size":{}}}"#,
            sha256_hex(new_ytdlp),
            sha256_hex(&deno_zip),
            deno_zip.len(),
        );
        let archive = make_valid_archive(
            new_bin,
            b"[Desktop Entry]\nExec=yt-music-gpui\n",
            pins.as_bytes(),
        );
        let mut routes = fixture_routes(
            v(0, 2, 54),
            &archive,
            None,
            &"1".repeat(40),
            &"2".repeat(40),
        );
        routes.insert(
            "/helpers/yt-dlp/yt-dlp/releases/download/2026.12.12/yt-dlp".into(),
            new_ytdlp.to_vec(),
        );
        routes.insert(
            "/helpers/denoland/deno/releases/download/v2.9.9/deno-x86_64-unknown-linux-gnu.zip"
                .into(),
            deno_zip,
        );
        let base = start_fixture_server(routes);
        let client = test_client();
        let private = paths.manifest.parent().unwrap();
        let interrupted = private.join(format!("{STAGE_PREFIX}interrupted"));
        fs::create_dir(&interrupted).unwrap();

        let install = |path_env: Option<OsString>, write_file: WriteFileFn<'_>| {
            let mut hooks = InstallHooks {
                client: &client,
                api_base: &format!("{base}/api"),
                release_download_base: &format!("{base}/dl"),
                helper_download_base: &format!("{base}/helpers"),
                enforce_allowlist: false,
                path_env,
                verify_provenance: &|_| Ok(()),
                verify_libraries: &|| Ok(()),
                verify_binary: &verify_staged_binary,
                write_file,
            };
            install_release_with(&paths, v(0, 2, 54), &mut hooks)
        };

        // The app's own binary can't be written, so the helpers go back too
        let old_deno = fs::read(paths.target("deno").unwrap()).unwrap();
        let mut full_disk = |path: &Path, content: &[u8], mode: u32| {
            if path == bin {
                bail!("simulated disk full");
            }
            replace_file(path, content, mode)
        };
        assert!(install(None, &mut full_disk).is_err());
        assert_eq!(
            fs::read(paths.target("yt-dlp").unwrap()).unwrap(),
            old_ytdlp
        );
        assert_eq!(fs::read(paths.target("deno").unwrap()).unwrap(), old_deno);
        assert!(!interrupted.exists());

        // Without a private Deno, one on PATH that is older than the pin is not enough
        let system = private.join("system");
        fs::create_dir(&system).unwrap();
        atomic_write_safe(&system.join("deno"), &old_deno, 0o755).unwrap();
        fs::remove_file(paths.target("deno").unwrap()).unwrap();
        let with_system_deno = || install(Some(system.clone().into()), &mut replace_file).unwrap();
        with_system_deno();

        assert_eq!(fs::read(&bin).unwrap(), new_bin);
        let (manifest, _) = load_and_validate_manifest(&paths).unwrap();
        for (name, content) in [("yt-dlp", &new_ytdlp[..]), ("deno", &new_deno[..])] {
            let path = paths.target(name).unwrap();
            assert_eq!(fs::read(path).unwrap(), content);
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o755
            );
            assert_eq!(manifest[name].sha256, sha256_hex(content));
            assert_eq!(manifest[name].previous_sha256, None);
        }
        // The next update has identical pins, but the player cannot run this copy.
        let ytdlp = paths.target("yt-dlp").unwrap();
        fs::set_permissions(ytdlp, fs::Permissions::from_mode(0o600)).unwrap();
        let mode = || fs::metadata(ytdlp).unwrap().permissions().mode() & 0o777;
        assert!(install(None, &mut full_disk).is_err());
        assert_eq!(mode(), 0o600);
        install(None, &mut replace_file).unwrap();
        assert_eq!(mode(), 0o755);

        // With the same yt-dlp, a compatible system Deno can be older than the pin.
        let deno = paths.target("deno").unwrap();
        fs::remove_file(deno).unwrap();
        with_system_deno();
        assert!(!deno.exists());
        atomic_write_safe(&system.join("deno"), b"#!/bin/sh\nexit 1\n", 0o755).unwrap();
        with_system_deno();
        assert_eq!(fs::read(deno).unwrap(), new_deno);

        assert_eq!(fs::read(running_ytdlp).unwrap(), old_ytdlp);
        assert_eq!(
            fs::read(hold_ytdlp(paths.target("yt-dlp").unwrap())).unwrap(),
            new_ytdlp
        );
    }

    #[test]
    fn refuses_modified_binary_and_rolls_back_on_write_error() {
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
        let mut failing_write = move |path: &Path, content: &[u8], mode: u32| -> Result<fs::File> {
            if path == bin_target.as_path() {
                bail!("simulated disk full on binary replacement");
            }
            replace_file(path, content, mode)
        };
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{base}/api"),
            release_download_base: &format!("{base}/dl"),
            helper_download_base: &format!("{base}/helpers"),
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
        let mut ok_write = replace_file;
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{base}/api"),
            release_download_base: &format!("{base}/dl"),
            helper_download_base: &format!("{base}/helpers"),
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
    }

    #[test]
    fn quitting_waits_until_an_update_has_replaced_every_file() {
        let (_root, paths, bin) = setup_fake_home(b"old helper", "2.9.8");
        let helper = paths.target("yt-dlp").unwrap();
        let (mut manifest, original) = load_and_validate_manifest(&paths).unwrap();
        let staged = BTreeMap::from([
            ("yt-dlp".into(), b"new helper".to_vec()),
            ("yt-music-gpui".into(), b"new binary".to_vec()),
        ]);
        let (helper_written, quit) = std::sync::mpsc::channel();

        std::thread::scope(|scope| {
            scope.spawn(|| {
                apply_staged_files(
                    &paths,
                    staged,
                    &mut manifest,
                    &original,
                    &mut |path, data, mode| {
                        let dir = replace_file(path, data, mode)?;
                        if path == helper {
                            helper_written.send(())?;
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        Ok(dir)
                    },
                )
                .unwrap();
            });
            quit.recv().unwrap();
            let _updated = finish_staged_update();
            assert_eq!(fs::read(&bin).unwrap(), b"new binary");
        });
    }

    #[test]
    fn a_sync_failure_after_binary_replacement_restores_a_retryable_install() {
        let (_root, paths, bin) = setup_fake_home(b"old helper", "2.9.8");
        let (mut manifest, original) = load_and_validate_manifest(&paths).unwrap();
        let old_bin = fs::read(&bin).unwrap();
        let staged = BTreeMap::from([("yt-music-gpui".into(), b"new binary".to_vec())]);

        let result = apply_staged_files(
            &paths,
            staged,
            &mut manifest,
            &original,
            &mut |path, data, mode| {
                let dir = replace_file(path, data, mode)?;
                if path == bin {
                    // Linux rejects fsync on /dev/null.
                    return Ok(fs::File::open("/dev/null")?);
                }
                Ok(dir)
            },
        );
        assert_eq!(
            result
                .unwrap_err()
                .downcast_ref::<io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(libc::EINVAL)
        );
        let (restored, _) = load_and_validate_manifest(&paths).unwrap();
        verify_installed_binary(&bin, &restored)
            .expect("an update retry must accept the installed app");
        assert_eq!(fs::read(&bin).unwrap(), old_bin);
    }

    #[test]
    fn rollback_preserves_phase1_manifest_when_file_restore_fails() {
        let ytdlp = b"fake-ytdlp-zipapp";
        let (_root, paths, bin) = setup_fake_home(ytdlp, "2.9.8");
        let original_bin = fs::read(&bin).unwrap();
        let new_bin = b"#!/bin/sh\necho 'yt-music-gpui 0.2.54'\n";
        let pins = make_pins_json(ytdlp, "2.9.8");
        let archive = make_valid_archive(new_bin, b"[Desktop Entry]\nExec=yt-music-gpui\n", &pins);
        let commit_sha = "7".repeat(40);
        let tag_sha = "8".repeat(40);
        let base = start_fixture_server(fixture_routes(
            v(0, 2, 54),
            &archive,
            None,
            &commit_sha,
            &tag_sha,
        ));
        let client = test_client();

        let bin_dir = bin.parent().unwrap().to_path_buf();
        let orig_bin_dir_mode = fs::metadata(&bin_dir).unwrap().permissions().mode();
        let bin_target = bin.clone();
        let manifest_target = paths.manifest.clone();
        let mut bin_written = false;
        let mut failing_phase2 =
            move |path: &Path, content: &[u8], mode: u32| -> Result<fs::File> {
                if bin_written && path == manifest_target.as_path() {
                    // Make the binary's parent directory unsafe before failing Phase 2 so
                    // rollback's `atomic_write_safe` cannot restore the old binary.
                    fs::set_permissions(
                        &bin_dir,
                        fs::Permissions::from_mode(orig_bin_dir_mode | 0o020),
                    )?;
                    bail!("simulated phase 2 manifest write failure");
                }
                let dir = replace_file(path, content, mode)?;
                if path == bin_target.as_path() {
                    bin_written = true;
                }
                Ok(dir)
            };
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{base}/api"),
            release_download_base: &format!("{base}/dl"),
            helper_download_base: &format!("{base}/helpers"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| Ok(()),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut failing_phase2,
        };

        let result = install_release_with(&paths, v(0, 2, 54), &mut hooks);
        fs::set_permissions(
            bin.parent().unwrap(),
            fs::Permissions::from_mode(orig_bin_dir_mode),
        )
        .unwrap();
        assert!(result.is_err());

        // The new binary could not be rolled back, so the manifest on disk must accept the old
        // and the new version of every file instead of returning to the original.
        assert_eq!(fs::read(&bin).unwrap(), new_bin);
        let svg = paths.target("yt-music-gpui.svg").unwrap();
        assert_eq!(fs::read(svg).unwrap(), b"<svg>v1</svg>");
        let (manifest, _) = load_and_validate_manifest(&paths).unwrap();
        assert_eq!(manifest["yt-music-gpui"].sha256, sha256_hex(new_bin));
        assert_eq!(
            manifest["yt-music-gpui"].previous_sha256.as_deref(),
            Some(sha256_hex(&original_bin).as_str())
        );

        // The next update recovers, including the files that were rolled back.
        let mut ok_write = replace_file;
        let mut hooks = InstallHooks {
            client: &client,
            api_base: &format!("{base}/api"),
            release_download_base: &format!("{base}/dl"),
            helper_download_base: &format!("{base}/helpers"),
            enforce_allowlist: false,
            path_env: std::env::var_os("PATH"),
            verify_provenance: &|_| Ok(()),
            verify_libraries: &|| Ok(()),
            verify_binary: &verify_staged_binary,
            write_file: &mut ok_write,
        };
        install_release_with(&paths, v(0, 2, 54), &mut hooks).unwrap();
        assert_eq!(fs::read(svg).unwrap(), b"<svg>v2</svg>");
    }

    #[test]
    #[ignore = "downloads live v0.2.72, yt-dlp and Deno from GitHub and verifies them natively"]
    fn live_v0_2_72_verified_install_replaces_old_helpers_in_a_fake_home() {
        let (_root, paths, bin) = setup_fake_home(b"older-ytdlp", "2.9.7");
        let path_env = std::env::var_os("PATH");
        let client = download_client().unwrap();
        let mut write_file = replace_file;
        let mut hooks = InstallHooks {
            client,
            api_base: GITHUB_API_BASE,
            release_download_base: GITHUB_RELEASE_DOWNLOAD_BASE,
            helper_download_base: "https://github.com",
            enforce_allowlist: true,
            path_env,
            verify_provenance: &verify_provenance_native,
            verify_libraries: &check_required_shared_libraries,
            verify_binary: &verify_staged_binary,
            write_file: &mut write_file,
        };

        install_release_with(&paths, v(0, 2, 72), &mut hooks).unwrap();

        let output = Command::new(&bin).arg("--version").output().unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.starts_with("yt-music-gpui 0.2.72\n"),
            "unexpected installed version output: {stdout}"
        );
        let (manifest, _) = load_and_validate_manifest(&paths).unwrap();
        assert_eq!(manifest["yt-music-gpui"].previous_sha256, None);
        let deno = paths.target("deno").unwrap();
        assert_eq!(deno_version(deno).unwrap(), "2.9.8");
        let ytdlp = paths.target("yt-dlp").unwrap();
        assert_eq!(ytdlp_version(ytdlp).unwrap(), "2026.12.12");
    }
}
