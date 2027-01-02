use super::native;
use super::stream::{
    AVAILABLE_AT_PRINT, AgeRestricted, BotCheck, ConnectionFailed, PreparedTarget, ResolvedStream,
    ResolverLane, normalization_gain,
};
use crate::auth::PlaybackCredentials;
use crate::os::{
    AsWaitable, ChildOutput, ExitNotice, Group, child_output, exit_notice, private_file,
    wait_readable,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, ErrorKind, Read, Seek, Write},
    path::{Path, PathBuf},
    process::{ChildStdin, Command, ExitStatus, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime},
};

const ACCOUNT_EXTRACTOR: &str = include_str!("../ytdlp_account.py");

/// The account extractor's directory and the credentials it reads from stdin.
pub(super) struct ExtractorCredentials {
    pub(super) plugin_dir: PathBuf,
    pub(super) source: PlaybackCredentials,
}

pub(super) fn write_account_extractor(runtime: &Path) -> Result<PathBuf> {
    let root = runtime.join("plugins");
    let directory = root.join("account/yt_dlp_plugins/extractor");
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("account.py"), ACCOUNT_EXTRACTOR)?;
    Ok(root)
}

pub(super) const REVIEWED_YTDLP: &str = env!("REVIEWED_YTDLP");

const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// None when yt-dlp didn't answer, which says nothing about its version.
pub(super) fn account_playback_supported(ytdlp: &Path) -> Option<bool> {
    let version = account_version(ytdlp).ok()?;
    Some(version.trim() == REVIEWED_YTDLP)
}

fn wait_for_exit(
    child: &mut Group,
    exited: &ExitNotice,
    deadline: Instant,
) -> io::Result<Option<ExitStatus>> {
    let [ready] = wait_readable([Some(exited.as_waitable())], Some(deadline))?;
    if !ready {
        return Ok(None);
    }
    // macOS can signal NOTE_EXIT just before the parent can collect the status.
    // The child has already exited, but try_wait can still return None here.
    child.wait().map(Some)
}

fn account_version(ytdlp: &Path) -> Result<String> {
    // Waiting for a pipe to close could hang again if a descendant inherited it.
    let mut output = private_file()?;
    let mut command = ytdlp_command(ytdlp);
    command
        .args(["--ignore-config", "--no-plugin-dirs", "--version"])
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null());
    let mut child = Group::spawn(&mut command)?;
    let status = (|| {
        let exited = exit_notice(&child)?;
        wait_for_exit(&mut child, &exited, Instant::now() + VERSION_PROBE_TIMEOUT)?
            .context("yt-dlp version check timed out")
    })();
    if status.is_err() {
        child.kill();
        child.wait()?;
    }
    ensure!(status?.success(), "yt-dlp version check failed");
    output.rewind()?;
    let mut version = String::new();
    output.take(129).read_to_string(&mut version)?;
    ensure!(version.len() <= 128, "Oversized yt-dlp version");
    Ok(version)
}

pub(super) fn account_credentials(
    source: Option<PlaybackCredentials>,
    supported: impl FnOnce() -> bool,
    warned: bool,
    notice: &mut Option<String>,
) -> Option<PlaybackCredentials> {
    if source.is_none() || supported() {
        *notice = None;
        return source;
    }
    if !warned {
        *notice = Some(format!(
            "Signed-in playback requires yt-dlp {REVIEWED_YTDLP}. Playing public streams as a guest with the installed version. Account-only songs may be unavailable."
        ));
    }
    None
}

pub(super) fn extractor_arguments(
    command: &mut Command,
    credentials: Option<&ExtractorCredentials>,
) {
    command.args([
        "--ignore-config",
        "--no-playlist",
        "--no-warnings",
        "--quiet",
        "--get-url",
        "--print",
        AVAILABLE_AT_PRINT,
        // Extraction must not persist account data or signed URLs in a disk cache.
        "--no-cache-dir",
    ]);
    deno_arguments(command, std::env::var_os("PATH").as_deref());
    // TV clients' streams can wait for a pre-roll ad (see AVAILABLE_AT_PRINT).
    // Signed out, the default tv_samsung would make every play wait, while
    // VISIONOS needs none (#246). Signed in, tv_downgraded has the formats the
    // web clients lack without a PO token, as it did before yt-dlp 2026.10.26;
    // signed out it fails. The account extractor reads extractor arguments
    // under its own name.
    let clients = if credentials.is_some() {
        "default,-tv_samsung,tv_downgraded"
    } else {
        "default,-tv_samsung"
    };
    for extractor in ["youtube", "ytmusicaccount"] {
        command
            .arg("--extractor-args")
            .arg(format!("{extractor}:player_client={clients}"));
    }
    command.arg("--no-plugin-dirs");
    // The account extractor reads cookies and identity from stdin; see send_credentials.
    if let Some(credentials) = credentials {
        command
            .arg("--plugin-dirs")
            .arg(&credentials.plugin_dir)
            .args(["--use-extractors", "^ytmusicaccount$"]);
    }
}

fn deno_arguments(command: &mut Command, path: Option<&OsStr>) {
    // Only Deno: yt-dlp runs it without file, process or network permissions.
    // Bun and QuickJS get full access, and Node's permission model can still
    // be escaped by player code, so YouTube's player JavaScript never runs there.
    let mut deno = private_tool("deno");
    if cfg!(windows) {
        deno = deno.or_else(|| tool_on_path("deno", path));
    }
    match deno {
        Some(deno) => {
            let mut runtime = OsString::from("deno:");
            runtime.push(deno);
            command.arg("--js-runtimes").arg(runtime);
        }
        // yt-dlp's Windows lookup for its default runtime can choose a
        // different executable than the one the app found on PATH.
        None if cfg!(windows) => {
            command.arg("--no-js-runtimes");
        }
        None => {
            command.args(["--js-runtimes", "deno"]);
        }
    }
}

/// The credentials never touch argv, the environment or a file: the extractor
/// reads them from its own stdin pipe before its first request.
///
/// The line can exceed the pipe buffer, so a short-lived thread writes it and
/// the player thread never waits on the extractor. Killing the extractor
/// closes the pipe's read end, which ends the write with an error.
fn send_credentials(input: Arc<ChildStdin>, credentials: &ExtractorCredentials) -> Result<()> {
    let message = credentials.source.message.clone();
    thread::Builder::new()
        .name("credentials".into())
        .spawn(move || {
            let _ = (&*input).write_all(&message);
        })
        .context("Could not hand the account to the stream extractor")?;
    Ok(())
}

fn python_interpreter(ytdlp: &Path) -> Result<Command> {
    if let Some(command) = bundled_python_command(ytdlp) {
        return Ok(command);
    }
    let mut header = [0; 1024];
    let count = File::open(ytdlp)?.read(&mut header)?;
    let line = header[..count]
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let line = std::str::from_utf8(line)?
        .strip_prefix("#!")
        .context("Not a Python script")?;
    let words: Vec<_> = line.split_whitespace().collect();
    let executable = *words.first().context("Missing interpreter")?;
    let mut interpreter = 0;
    if Path::new(executable)
        .file_name()
        .is_some_and(|name| name == "env")
    {
        interpreter = if words.get(1) == Some(&"-S") { 2 } else { 1 };
    }
    let name = Path::new(
        words
            .get(interpreter)
            .context("Missing Python interpreter")?,
    )
    .file_name()
    .and_then(|name| name.to_str())
    .unwrap_or("");
    ensure!(
        name.strip_prefix("python").is_some_and(|version| {
            version
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
        }),
        "Not a Python interpreter"
    );
    let mut command = Command::new(executable);
    command.args(&words[1..]);
    Ok(command)
}

/// Why YouTube gave no stream, where ytdlp_resolver.py can tell.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ResolverFailure {
    Connection,
    Age,
    Bot,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ResolverResponse {
    Ready {
        ready: bool,
    },
    Stream {
        urls: Option<Vec<String>>,
        failure: Option<ResolverFailure>,
        // The selected audio format's loudness fields, see ytdlp_resolver.py.
        #[serde(default)]
        loudness: Value,
        // The player response's caption tracks, see ytdlp_resolver.py.
        #[serde(default)]
        captions: Value,
    },
}

pub(super) const RESOLVER_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct WarmResolver {
    pub(super) child: Group,
    pub(super) input: Arc<ChildStdin>,
    pub(super) output: ChildOutput,
    pub(super) bytes: Vec<u8>,
    pub(super) ready: bool,
    /// A signed-in resolver's request waits for `ready`: until then the
    /// account's credentials may still be on their way through stdin.
    pub(super) signed_in: bool,
    pub(super) request: Option<Vec<u8>>,
    /// When the current request was written to stdin, until its response line arrives.
    pub(super) in_flight: Option<Instant>,
    /// Whether the in-flight request was superseded or cancelled and its response
    /// should be discarded once it arrives so the warm process stays alive.
    pub(super) discarding: bool,
    pub(super) started: Instant,
    pub(super) last_used: Instant,
}

impl WarmResolver {
    pub(super) fn start(ytdlp: &Path, credentials: Option<&ExtractorCredentials>) -> Result<Self> {
        let mut command = python_interpreter(ytdlp)?;
        command
            .args(["-I", "-B", "-u", "-c", include_str!("../ytdlp_resolver.py")])
            .arg(ytdlp);
        extractor_arguments(&mut command, credentials);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // An extractor holds account cookies in memory. Its own process group keeps
        // it out of terminal signals, so it must not outlive the player thread.
        let mut child = Group::spawn(&mut command)?;
        let output = match (child.stdin.take(), child.stdout.take()) {
            (Some(input), Some(output)) => child_output(output).map(|output| (input, output)),
            _ => Err(io::Error::other("The resolver has no pipes")),
        };
        let (input, output) = match output {
            Ok(pipes) => pipes,
            Err(error) => {
                child.kill();
                let _ = child.wait();
                return Err(error).context("Could not read resolver output asynchronously");
            }
        };
        let now = Instant::now();
        let resolver = Self {
            input: Arc::new(input),
            output,
            child,
            bytes: Vec::new(),
            ready: false,
            signed_in: credentials.is_some(),
            request: None,
            in_flight: None,
            discarding: false,
            started: now,
            last_used: now,
        };
        if let Some(credentials) = credentials {
            send_credentials(resolver.input.clone(), credentials)?;
        }
        Ok(resolver)
    }

    pub(super) fn is_idle(&self) -> bool {
        self.ready && self.in_flight.is_none() && self.request.is_none()
    }

    pub(super) fn send(&mut self, target: &PreparedTarget) -> Result<()> {
        let mut request = serde_json::to_vec(&json!({
            "url": target.key.url,
            "format": target.key.selector(),
            "verify": target.lane == ResolverLane::Retry,
        }))?;
        request.push(b'\n');
        self.request = Some(request);
        self.last_used = Instant::now();
        self.flush()?;
        Ok(())
    }

    pub(super) fn discard(&mut self) {
        self.request = None;
        if self.in_flight.is_some() {
            self.discarding = true;
        }
    }

    fn flush(&mut self) -> Result<()> {
        if self.in_flight.is_none()
            && (self.ready || !self.signed_in)
            && let Some(request) = self.request.take()
        {
            (&*self.input).write_all(&request)?;
            let now = Instant::now();
            self.in_flight = Some(now);
            self.last_used = now;
        }
        Ok(())
    }

    pub(super) fn read(&mut self) -> Result<Option<Result<native::Selection>>> {
        loop {
            if let Some(end) = self.bytes.iter().position(|byte| *byte == b'\n') {
                let line: Vec<_> = self.bytes.drain(..=end).collect();
                match serde_json::from_slice(&line)? {
                    ResolverResponse::Ready { ready: true } if !self.ready => {
                        self.ready = true;
                        self.last_used = Instant::now();
                        self.flush()?;
                    }
                    ResolverResponse::Stream {
                        urls,
                        failure,
                        loudness,
                        captions,
                    } if self.ready => {
                        let discarding = self.discarding;
                        self.in_flight = None;
                        self.discarding = false;
                        self.last_used = Instant::now();
                        self.flush()?;
                        if discarding {
                            continue;
                        }
                        let gain_db =
                            normalization_gain(&loudness["audioConfig"], &loudness["format"]);
                        return Ok(Some(match (urls, failure) {
                            (Some(urls), _) => Ok(native::Selection {
                                urls,
                                gain_db,
                                captions: native::caption_tracks(&captions),
                            }),
                            (None, Some(ResolverFailure::Connection)) => {
                                Err(ConnectionFailed.into())
                            }
                            (None, Some(ResolverFailure::Age)) => Err(AgeRestricted.into()),
                            (None, Some(ResolverFailure::Bot)) => Err(BotCheck.into()),
                            (None, None) => Err(anyhow::anyhow!("Could not resolve the stream")),
                        }));
                    }
                    _ => bail!("Invalid resolver response"),
                }
            } else {
                let mut bytes = [0; 8192];
                match self.output.read(&mut bytes) {
                    Ok(0) => bail!("Resolver closed its output"),
                    Ok(count) => self.bytes.extend_from_slice(&bytes[..count]),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(None),
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error.into()),
                }
                // Caption tracks for every language a video offers can reach tens of kilobytes.
                ensure!(
                    self.bytes.len() <= 1024 * 1024,
                    "Oversized resolver response"
                );
            }
        }
    }
}

impl Drop for WarmResolver {
    fn drop(&mut self) {
        // The group can still contain a JS runtime after Python has exited.
        self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) struct StreamPreparation {
    pub(super) target: PreparedTarget,
    pub(super) child: Group,
    pub(super) output: File,
    pub(super) exited: ExitNotice,
}

impl StreamPreparation {
    pub(super) fn start(
        target: PreparedTarget,
        ytdlp: &Path,
        credentials: Option<&ExtractorCredentials>,
    ) -> Result<Self> {
        // Keep signed URLs and any extractor output in anonymous RAM, never disk.
        let output = private_file()?;
        let mut command = ytdlp_command(ytdlp);
        extractor_arguments(&mut command, credentials);
        command
            .arg("--format")
            .arg(target.key.selector())
            .stdin(if credentials.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(output.try_clone()?)
            .stderr(Stdio::null());
        command.arg(&target.key.url);
        let mut child = Group::spawn(&mut command)?;
        // stdout is a memfd, so watch process exit instead of polling try_wait.
        let exited = match exit_notice(&child) {
            Ok(exited) => exited,
            Err(error) => {
                child.kill();
                let _ = child.wait();
                return Err(error).context("Could not watch the stream extractor");
            }
        };
        let input = child.stdin.take();
        let job = Self {
            target,
            child,
            output,
            exited,
        };
        if let (Some(input), Some(credentials)) = (input, credentials) {
            // The writer closes the pipe afterwards: the extractor gets nothing more.
            send_credentials(Arc::new(input), credentials)?;
        }
        Ok(job)
    }

    pub(super) fn finish(&mut self) -> Result<Option<ResolvedStream>> {
        let Some(status) = wait_for_exit(&mut self.child, &self.exited, Instant::now())? else {
            return Ok(None);
        };
        ensure!(status.success(), "Could not prepare the next stream");
        self.output.rewind()?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut self.output)
            .take(16 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 16 * 1024, "Oversized prepared stream");
        // The CLI fallback prints only URLs and when they open, so these
        // streams play unnormalized.
        ResolvedStream::parse(self.target.key.clone(), &bytes, 0., SystemTime::now()).map(Some)
    }
}

impl Drop for StreamPreparation {
    fn drop(&mut self) {
        // yt-dlp can start a JS runtime. Cancel its process group as well.
        self.child.kill();
        let _ = self.child.wait();
    }
}

// Account cookies may reach these tools. Refuse a redirected or writable path,
// including every directory through `top`, before preferring a private copy.
#[cfg(unix)]
fn trusted_tool(path: &Path, top: &Path, owner: u32) -> bool {
    if !top.is_absolute() || !path.starts_with(top) {
        return false;
    }
    for entry in path.ancestors() {
        let Ok(metadata) = fs::symlink_metadata(entry) else {
            return false;
        };
        if metadata.uid() != owner || metadata.mode() & 0o022 != 0 {
            return false;
        }
        if entry == path {
            if !metadata.is_file() || metadata.mode() & 0o100 == 0 {
                return false;
            }
        } else if !metadata.is_dir() {
            return false;
        }
        if entry == top {
            return true;
        }
    }
    false
}

// .deb and .rpm packages ship their root-owned helpers here.
#[cfg(unix)]
const PACKAGE_HELPERS: &str = "/usr/lib/yt-music-gpui";

#[cfg(unix)]
const PYTHON: &str = "python/bin/python3";
#[cfg(windows)]
const PYTHON: &str = "python/python.exe";

// Each install prefers the helpers it shipped, whose versions it pins: the
// release installer's copies in HOME, or the copies bundled with the running
// executable. Builds without bundled helpers fall back to the package's.
#[cfg(unix)]
pub(crate) fn private_tool(name: &str) -> Option<PathBuf> {
    let installer = std::env::var_os("HOME").map(|home| {
        let home = PathBuf::from(home);
        let uid = unsafe { libc::geteuid() };
        (home.join(".local/share/yt-music-gpui"), home, uid)
    });
    // Package helpers must be root-owned all the way up from /. A macOS app's
    // need only match its executable: whoever can change them can change the app.
    let bundled = std::env::current_exe().ok().and_then(|exe| {
        let (directory, top) = bundled_helpers(&exe)?;
        let owner = if top == Path::new("/") {
            0
        } else {
            fs::metadata(&exe).ok()?.uid()
        };
        Some((directory, top, owner))
    });
    let candidates = match bundled {
        Some(bundled) => [Some(bundled), installer],
        None => [installer, Some((PACKAGE_HELPERS.into(), "/".into(), 0))],
    };
    candidates
        .into_iter()
        .flatten()
        .map(|(directory, top, owner)| (directory.join(name), top, owner))
        .find(|(path, top, owner)| trusted_tool(path, top, *owner))
        .map(|(path, ..)| path)
}

/// The helpers the Windows archive ships in `helpers` beside the executable.
/// Whoever can change that folder can change the app, so only links are refused.
#[cfg(windows)]
pub(crate) fn private_tool(name: &str) -> Option<PathBuf> {
    bundled_tool(&crate::os::app_exe().ok()?, name)
}

#[cfg(windows)]
fn bundled_tool(exe: &Path, name: &str) -> Option<PathBuf> {
    let helpers = exe
        .parent()
        .filter(|directory| directory.is_absolute())?
        .join("helpers");
    // Only yt-dlp is not an executable: the bundled Python runs its zipapp.
    let path = match name {
        "deno" => helpers.join("deno.exe"),
        _ => helpers.join(name),
    };
    let is_real = |entry: &Path, kind: fn(&fs::Metadata) -> bool| {
        fs::symlink_metadata(entry).is_ok_and(|metadata| kind(&metadata))
    };
    (is_real(&path, fs::Metadata::is_file)
        && path
            .ancestors()
            .skip(1)
            .take_while(|directory| directory.starts_with(&helpers))
            .all(|directory| is_real(directory, fs::Metadata::is_dir)))
    .then_some(path)
}

/// The Python inside the running macOS app, never a copy in the home folder.
#[cfg(target_os = "macos")]
pub(crate) fn app_python() -> Option<PathBuf> {
    let (resources, _) = bundled_helpers(&std::env::current_exe().ok()?)?;
    private_tool(PYTHON).filter(|python| python.starts_with(&resources))
}

/// The Python in the running Windows app's folder.
#[cfg(windows)]
pub(crate) fn app_python() -> Option<PathBuf> {
    private_tool(PYTHON)
}

// Where the running executable's own helpers live, by platform layout, and the
// directory they are checked up to. On Linux only the package binary has
// bundled helpers: /usr/bin/yt-music-gpui uses /usr/lib/yt-music-gpui. After a
// package upgrade replaces the running binary, Linux reports its old path with
// a " (deleted)" suffix. A macOS app keeps them in its Contents/Resources.
#[cfg(target_os = "macos")]
fn bundled_helpers(exe: &Path) -> Option<(PathBuf, PathBuf)> {
    let contents = exe.parent()?.parent()?;
    let app = contents.parent()?;
    (exe.parent()?.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension()? == "app")
        .then(|| (contents.join("Resources"), app.to_path_buf()))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn bundled_helpers(exe: &Path) -> Option<(PathBuf, PathBuf)> {
    let exe = exe.as_os_str().as_encoded_bytes();
    let exe = exe.strip_suffix(b" (deleted)").unwrap_or(exe);
    (exe == b"/usr/bin/yt-music-gpui").then(|| (PACKAGE_HELPERS.into(), "/".into()))
}

// macOS has no Python new enough for yt-dlp and Windows has none, so their apps
// bundle one beside the zipapp. Any other yt-dlp runs with the interpreter its
// shebang names.
fn bundled_python(ytdlp: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let python = app_python()?;
    #[cfg(unix)]
    let python = private_tool(PYTHON)?;
    (python == ytdlp.parent()?.join(PYTHON)).then_some(python)
}

/// The root certificates in the Windows app's folder. Windows downloads most public roots,
/// YouTube's included, only when its own TLS code first needs them. Python and libmpv read
/// its store as it is, so on a new PC they trust no YouTube certificate.
#[cfg(windows)]
pub(super) fn bundled_roots() -> Option<PathBuf> {
    private_tool("cacert.pem")
}

fn bundled_python_command(ytdlp: &Path) -> Option<Command> {
    #[cfg_attr(unix, expect(unused_mut, reason = "only Windows adds roots"))]
    let mut command = Command::new(bundled_python(ytdlp)?);
    #[cfg(windows)]
    if std::env::var_os("SSL_CERT_FILE").is_none()
        && let Some(roots) = bundled_roots()
    {
        command
            .env("SSL_CERT_FILE", roots)
            // Otherwise OpenSSL can't find the file when the path has letters outside the
            // system's code page, such as a Japanese user name on an English Windows.
            .env("OPENSSL_WIN32_UTF8", "1");
    }
    Some(command)
}

fn ytdlp_command(ytdlp: &Path) -> Command {
    let mut command = match bundled_python_command(ytdlp) {
        Some(mut command) => {
            command.args(["-I", "-B"]).arg(ytdlp);
            command
        }
        None => Command::new(ytdlp),
    };
    // The standalone zipapp and Python script can both use a shebang interpreter.
    // Keep its normal site packages, but don't let inherited paths select imports
    // from the app's working directory.
    command
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH")
        .env_remove("PYTHONUSERBASE");
    command
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.is_file()
            && std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
                .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0)
    }
    #[cfg(windows)]
    {
        path.is_file()
    }
}

fn tool_on_path(tool: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let name = format!("{tool}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(path?)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(&name))
        .find(|path| is_executable(path))
}

pub(crate) fn find_deno() -> Option<PathBuf> {
    private_tool("deno").or_else(|| tool_on_path("deno", std::env::var_os("PATH").as_deref()))
}

/// Lets a native test stand in for yt-dlp. The installer's private copy comes
/// before PATH, so a test cannot rely on PATH to replace it.
#[cfg(all(test, unix))]
pub(crate) static TEST_YTDLP: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub(crate) fn find_ytdlp() -> Result<PathBuf> {
    #[cfg(all(test, unix))]
    if let Some(path) = TEST_YTDLP.get() {
        return Ok(path.clone());
    }
    private_tool("yt-dlp")
        // Windows can't run the zipapp without the bundled Python.
        .filter(|path| cfg!(unix) || bundled_python(path).is_some())
        .or_else(|| tool_on_path("yt-dlp", std::env::var_os("PATH").as_deref()))
        .or_else(|| {
            let path = PathBuf::from(std::env::var_os("HOME")?).join(".local/bin/yt-dlp");
            is_executable(&path).then_some(path)
        })
        .context("Could not find yt-dlp. Install it, then restart the app.")
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::os::write_executable;
    #[cfg(unix)]
    use crate::player::stream::tests::resolver_target;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn extractor_does_not_inherit_python_search_paths() {
        let command = ytdlp_command(Path::new("yt-dlp"));
        let removed: Vec<_> = command
            .get_envs()
            .filter_map(|(name, value)| value.is_none().then_some(name))
            .collect();
        for name in ["PYTHONHOME", "PYTHONPATH", "PYTHONUSERBASE"] {
            assert!(removed.contains(&OsStr::new(name)));
        }
    }

    #[cfg(unix)]
    #[test]
    fn path_lookup_skips_a_non_executable_copy_of_yt_dlp() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let path = std::env::join_paths([first.path(), second.path()]).unwrap();
        fs::write(first.path().join("yt-dlp"), b"unfinished download").unwrap();
        let executable = second.path().join("yt-dlp");
        write_executable(&executable, "#!/bin/sh\n");
        assert_eq!(tool_on_path("yt-dlp", Some(&path)), Some(executable));
    }

    #[cfg(unix)]
    #[test]
    fn private_tools_require_owned_non_writable_parents_and_regular_executables() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join(".local/share/yt-music-gpui");
        fs::create_dir_all(&directory).unwrap();
        let tool = directory.join("yt-dlp");
        write_executable(&tool, "#!/bin/sh\n");
        let uid = unsafe { libc::geteuid() };
        assert!(trusted_tool(&tool, home.path(), uid));
        for path in [&tool, &directory, home.path()] {
            let mode = fs::metadata(path).unwrap().permissions().mode();
            fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o020)).unwrap();
            assert!(!trusted_tool(&tool, home.path(), uid));
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        let link = directory.join("deno");
        std::os::unix::fs::symlink(&tool, &link).unwrap();
        assert!(!trusted_tool(&link, home.path(), uid));
        assert!(!trusted_tool(&tool, &directory.join("other-home"), uid));
        // Packaged copies must be root-owned all the way up from /.
        assert!(!trusted_tool(&tool, Path::new("/"), 0));
        // NixOS, Guix and rootless builds have no root-owned /usr/bin/env.
        let env = fs::symlink_metadata("/usr/bin/env");
        if env.is_ok_and(|env| env.is_file() && env.uid() == 0) {
            assert!(trusted_tool(Path::new("/usr/bin/env"), Path::new("/"), 0));
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn only_the_package_binary_uses_bundled_helpers_even_after_an_upgrade_replaces_it() {
        let package = Some(("/usr/lib/yt-music-gpui".into(), "/".into()));
        assert_eq!(
            bundled_helpers(Path::new("/usr/bin/yt-music-gpui")),
            package
        );
        assert_eq!(
            bundled_helpers(Path::new("/usr/bin/yt-music-gpui (deleted)")),
            package
        );
        for exe in [
            "/usr/local/bin/yt-music-gpui",
            "/home/me/.local/bin/yt-music-gpui",
            "/home/me/yt-music-gpui/target/release/yt-music-gpui",
            "/usr/bin/yt-music-gpui-old",
        ] {
            assert_eq!(bundled_helpers(Path::new(exe)), None, "{exe}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_an_app_bundle_uses_its_resources_as_helpers() {
        assert_eq!(
            bundled_helpers(Path::new(
                "/Applications/YouTube Music.app/Contents/MacOS/yt-music-gpui"
            )),
            Some((
                "/Applications/YouTube Music.app/Contents/Resources".into(),
                "/Applications/YouTube Music.app".into()
            ))
        );
        for exe in [
            "/usr/bin/yt-music-gpui",
            "/Users/me/yt-music-gpui/target/release/yt-music-gpui",
            "/Users/me/Contents/MacOS/yt-music-gpui",
            "/Applications/YouTube Music.app/Contents/Resources/yt-music-gpui",
        ] {
            assert_eq!(bundled_helpers(Path::new(exe)), None, "{exe}");
        }
    }

    #[test]
    fn youtube_player_code_only_runs_in_sandboxed_deno() {
        let mut command = Command::new("yt-dlp");
        extractor_arguments(&mut command, None);
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let runtimes: Vec<_> = args
            .windows(2)
            .filter(|pair| pair[0] == "--js-runtimes")
            .map(|pair| pair[1].clone())
            .collect();
        assert!(
            !runtimes.is_empty()
                || (cfg!(windows) && args.iter().any(|arg| arg == "--no-js-runtimes"))
        );
        assert!(
            runtimes
                .iter()
                .all(|runtime| runtime == "deno" || runtime.starts_with("deno:")),
            "{runtimes:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_helpers_come_from_the_folder_beside_the_executable_and_never_a_link() {
        let app = tempfile::Builder::new()
            .prefix("Music de Sofia é-")
            .tempdir()
            .unwrap();
        let exe = app.path().join("yt-music-gpui.exe");
        let helpers = app.path().join("helpers");
        fs::create_dir_all(helpers.join("python")).unwrap();
        for file in ["yt-dlp", "deno.exe", "python/python.exe"] {
            assert_eq!(bundled_tool(&exe, file.trim_end_matches(".exe")), None);
            fs::write(helpers.join(file), []).unwrap();
        }
        assert_eq!(bundled_tool(&exe, "yt-dlp"), Some(helpers.join("yt-dlp")));
        assert_eq!(bundled_tool(&exe, "deno"), Some(helpers.join("deno.exe")));
        assert_eq!(
            bundled_tool(&exe, PYTHON),
            Some(helpers.join("python/python.exe"))
        );
        // A relative executable would look in the working directory.
        assert_eq!(bundled_tool(Path::new("yt-music-gpui.exe"), "yt-dlp"), None);

        let elsewhere = app.path().join("elsewhere");
        fs::rename(&helpers, &elsewhere).unwrap();
        let junction = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&helpers, &elsewhere])
            .output()
            .unwrap();
        assert!(junction.status.success());
        assert!(helpers.join("yt-dlp").is_file());
        assert_eq!(bundled_tool(&exe, "yt-dlp"), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_extraction_uses_the_deno_installed_on_path() {
        let directory = tempfile::Builder::new()
            .prefix("Deno de Sofia é-")
            .tempdir()
            .unwrap();
        let deno = directory.path().join("deno.exe");
        fs::write(&deno, []).unwrap();

        let mut command = Command::new("yt-dlp");
        deno_arguments(&mut command, Some(directory.path().as_os_str()));
        let expected = format!("deno:{}", deno.display());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--js-runtimes", &expected]
        );

        let mut command = Command::new("yt-dlp");
        deno_arguments(&mut command, None);
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["--no-js-runtimes"]);
    }

    #[cfg(unix)]
    #[test]
    fn hanging_version_probe_reaps_the_helper_and_uses_guest_streams() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = directory.path().join("extractor");
        write_executable(
            &extractor,
            "#!/bin/sh\n[ \"$3\" = --version ] || exit 1\nprintf '%s' \"$$\" > \"$0.pid\"\nexec /bin/sleep 86400\n",
        );
        let mut notice = None;
        let start = Instant::now();
        let credentials = account_credentials(
            Some(synthetic_credentials("INVENTED")),
            || account_playback_supported(&extractor).unwrap_or(false),
            false,
            &mut notice,
        );
        assert!(credentials.is_none());
        assert!(notice.unwrap().contains("guest"));
        assert!(start.elapsed() < VERSION_PROBE_TIMEOUT + Duration::from_secs(2));

        let pid: libc::pid_t = fs::read_to_string(extractor.with_extension("pid"))
            .unwrap()
            .parse()
            .unwrap();
        assert!(pid > 0);
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }

    #[test]
    fn mismatched_extractor_uses_guest_streams_and_notifies_only_once() {
        let mut notice = None;
        for _ in 0..2 {
            assert!(
                account_credentials(
                    Some(synthetic_credentials("INVENTED")),
                    || false,
                    false,
                    &mut notice
                )
                .is_none()
            );
        }
        let message = notice
            .take()
            .expect("fallback notice must wait for playback");
        assert!(message.contains("2026.12.12"));
        assert!(message.contains("guest"));
        assert!(!message.contains("update yt-dlp"));
        assert!(
            account_credentials(
                Some(synthetic_credentials("INVENTED")),
                || false,
                true,
                &mut notice
            )
            .is_none()
        );
        assert!(
            notice.is_none(),
            "a displayed fallback notice must not repeat"
        );
        assert!(
            account_credentials(
                Some(synthetic_credentials("INVENTED")),
                || true,
                false,
                &mut notice
            )
            .is_some()
        );
        account_credentials(
            Some(synthetic_credentials("INVENTED")),
            || false,
            false,
            &mut notice,
        );
        account_credentials(
            None,
            || panic!("sign-out must not probe account support"),
            false,
            &mut notice,
        );
        assert!(
            notice.is_none(),
            "sign-out must cancel an undisplayed account notice"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_preparation_reaps_the_signed_in_extractor() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = directory.path().join("extractor");
        write_executable(&extractor, "#!/bin/sh\nexec sleep 30\n");
        let credentials = signed_in(synthetic_credentials("INVENTED"), directory.path());
        let target = resolver_target("abcdefghijk", 1);
        let mut job = StreamPreparation::start(target, &extractor, Some(&credentials)).unwrap();
        let pid = job.child.id();
        assert!(job.finish().unwrap().is_none());
        drop(job);
        assert!(!alive(pid));
    }

    #[cfg(unix)]
    /// Whether `pid` exists, including as an unreaped zombie.
    pub(crate) fn alive(pid: impl Into<u64>) -> bool {
        unsafe { libc::kill(pid.into() as libc::pid_t, 0) == 0 }
    }

    pub(crate) fn synthetic_account(
        value: &str,
        authuser: &str,
        brand: &str,
        user: &str,
    ) -> PlaybackCredentials {
        let session: crate::auth::Session = serde_json::from_value(json!({
            "cookie": format!("SAPISID={value}"),
            "playback_cookie": format!(
                "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\t{value}\n"
            ),
            "authuser": authuser,
            "delegated_session_id": brand,
            "data_sync_id": format!("{brand}||{user}"),
            "client_version": "synthetic",
        }))
        .unwrap();
        session.playback_credentials().unwrap()
    }

    pub(crate) fn synthetic_credentials(value: &str) -> PlaybackCredentials {
        synthetic_account(value, "2", "brand", "user")
    }

    pub(crate) fn signed_in(
        source: PlaybackCredentials,
        plugin_dir: &Path,
    ) -> ExtractorCredentials {
        ExtractorCredentials {
            plugin_dir: plugin_dir.to_owned(),
            source,
        }
    }
}
