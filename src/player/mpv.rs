#[cfg(target_os = "linux")]
use super::sound_server::SoundServer;
use super::stream::ResolvedStream;
use super::{AudioDevice, PlayOptions, PlaybackSpeed, PlayerEvent, PlayerOptions};
use crate::os::{AsWaitable, IpcStream, Waitable, Waker};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    ffi::{CStr, CString, c_char, c_int, c_void},
    io::{ErrorKind, Read, Write},
    path::Path,
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[repr(C)]
struct MpvEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

type WakeupCallback = Option<unsafe extern "C" fn(*mut c_void)>;

#[cfg(not(any(target_os = "linux", windows)))]
#[link(name = "mpv")]
unsafe extern "C" {
    fn mpv_create() -> *mut c_void;
    fn mpv_set_option_string(
        handle: *mut c_void,
        name: *const c_char,
        value: *const c_char,
    ) -> c_int;
    fn mpv_initialize(handle: *mut c_void) -> c_int;
    fn mpv_observe_property(
        handle: *mut c_void,
        userdata: u64,
        name: *const c_char,
        format: c_int,
    ) -> c_int;
    fn mpv_wait_event(handle: *mut c_void, timeout: f64) -> *const MpvEvent;
    fn mpv_set_wakeup_callback(handle: *mut c_void, callback: WakeupCallback, data: *mut c_void);
    fn mpv_terminate_destroy(handle: *mut c_void);
}

struct MpvApi {
    create: unsafe extern "C" fn() -> *mut c_void,
    set_option_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    initialize: unsafe extern "C" fn(*mut c_void) -> c_int,
    observe_property: unsafe extern "C" fn(*mut c_void, u64, *const c_char, c_int) -> c_int,
    wait_event: unsafe extern "C" fn(*mut c_void, f64) -> *const MpvEvent,
    set_wakeup_callback: unsafe extern "C" fn(*mut c_void, WakeupCallback, *mut c_void),
    terminate_destroy: unsafe extern "C" fn(*mut c_void),
    #[cfg(windows)]
    _library: libloading::os::windows::Library,
}

#[cfg(not(any(target_os = "linux", windows)))]
fn api() -> Result<&'static MpvApi> {
    static API: MpvApi = MpvApi {
        create: mpv_create,
        set_option_string: mpv_set_option_string,
        initialize: mpv_initialize,
        observe_property: mpv_observe_property,
        wait_event: mpv_wait_event,
        set_wakeup_callback: mpv_set_wakeup_callback,
        terminate_destroy: mpv_terminate_destroy,
    };
    Ok(&API)
}

#[cfg(target_os = "linux")]
fn api() -> Result<&'static MpvApi> {
    static API: std::sync::OnceLock<Result<MpvApi, String>> = std::sync::OnceLock::new();
    API.get_or_init(|| MpvApi::load_linux().map_err(|error| format!("{error:#}")))
        .as_ref()
        .map_err(|message| anyhow::anyhow!(message.clone()))
}

#[cfg(target_os = "linux")]
impl MpvApi {
    fn load_linux() -> Result<Self> {
        let dlerror = || -> String {
            let err = unsafe { libc::dlerror() };
            if err.is_null() {
                "unknown dlopen error".into()
            } else {
                unsafe { CStr::from_ptr(err) }
                    .to_string_lossy()
                    .into_owned()
            }
        };
        let handle =
            unsafe { libc::dlopen(c"libmpv.so.2".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            bail!("Could not load libmpv.so.2: {}", dlerror());
        }
        unsafe fn symbol<T: Copy>(
            handle: *mut c_void,
            name: &CStr,
            dlerror: &impl Fn() -> String,
        ) -> Result<T> {
            const {
                assert!(std::mem::size_of::<T>() == std::mem::size_of::<*mut c_void>());
            }
            let _ = unsafe { libc::dlerror() };
            let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
            if ptr.is_null() {
                bail!(
                    "Could not resolve {} in libmpv.so.2: {}",
                    name.to_string_lossy(),
                    dlerror()
                );
            }
            Ok(unsafe { std::mem::transmute_copy(&ptr) })
        }
        let result = (|| unsafe {
            Ok(Self {
                create: symbol(handle, c"mpv_create", &dlerror)?,
                set_option_string: symbol(handle, c"mpv_set_option_string", &dlerror)?,
                initialize: symbol(handle, c"mpv_initialize", &dlerror)?,
                observe_property: symbol(handle, c"mpv_observe_property", &dlerror)?,
                wait_event: symbol(handle, c"mpv_wait_event", &dlerror)?,
                set_wakeup_callback: symbol(handle, c"mpv_set_wakeup_callback", &dlerror)?,
                terminate_destroy: symbol(handle, c"mpv_terminate_destroy", &dlerror)?,
            })
        })();
        if result.is_err() {
            unsafe { libc::dlclose(handle) };
        }
        result
    }
}

#[cfg(windows)]
fn api() -> Result<&'static MpvApi> {
    static API: std::sync::OnceLock<Result<MpvApi, String>> = std::sync::OnceLock::new();
    API.get_or_init(|| MpvApi::load().map_err(|error| format!("{error:#}")))
        .as_ref()
        .map_err(|message| anyhow::anyhow!(message.clone()))
}

#[cfg(windows)]
impl MpvApi {
    fn load() -> Result<Self> {
        use libloading::os::windows::{
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
        };
        use std::env;

        const DLL: &str = "libmpv-2.dll";
        let beside_app = crate::os::app_exe()?.with_file_name(DLL);
        let path = env::var_os("PATH").unwrap_or_default();
        let dll = std::iter::once(beside_app)
            .chain(
                env::split_paths(&path)
                    .filter(|directory| directory.is_absolute())
                    .map(|directory| directory.join(DLL)),
            )
            .find(|candidate| candidate.is_file())
            .context("Could not find libmpv-2.dll. Put the Windows libmpv DLL next to yt-music-gpui.exe or in a directory on PATH.")?
            .canonicalize()
            .context("Could not resolve the path to libmpv-2.dll")?;
        // Use named install locations for libmpv, and the DLL's directory
        // and System32 for its dependencies.
        let library = unsafe {
            Library::load_with_flags(
                &dll,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
        .with_context(|| format!("Could not load {}", dll.display()))?;
        // These are libmpv's public C declarations. The library stays loaded
        // as long as the function pointers are available.
        let api = unsafe {
            Self {
                create: *library.get(b"mpv_create\0")?,
                set_option_string: *library.get(b"mpv_set_option_string\0")?,
                initialize: *library.get(b"mpv_initialize\0")?,
                observe_property: *library.get(b"mpv_observe_property\0")?,
                wait_event: *library.get(b"mpv_wait_event\0")?,
                set_wakeup_callback: *library.get(b"mpv_set_wakeup_callback\0")?,
                terminate_destroy: *library.get(b"mpv_terminate_destroy\0")?,
                _library: library,
            }
        };
        Ok(api)
    }
}

#[cfg(windows)]
pub(crate) fn check_libmpv() -> Result<()> {
    api().map(|_| ())
}

pub(super) struct MpvCore {
    pub(super) handle: NonNull<c_void>,
    api: &'static MpvApi,
    _wake: Option<Arc<Waker>>,
}

unsafe extern "C" fn wake_player(data: *mut c_void) {
    // The core holds an Arc until libmpv stops calling this function.
    unsafe { &*data.cast::<Waker>() }.wake();
}

const MPV_ERROR_OPTION_NOT_FOUND: c_int = -5;

impl MpvCore {
    pub(super) fn new(options: &PlayerOptions, socket: &Path) -> Result<Self> {
        let api = api()?;
        let core = Self {
            handle: NonNull::new(unsafe { (api.create)() }).context("Could not create mpv")?,
            api,
            _wake: None,
        };
        for (name, value) in [
            (c"terminal", "no"),
            (c"config", "no"),
            (c"idle", "yes"),
            (c"vid", "no"),
            (c"vo", "libmpv"),
            (c"hwdec", "auto-safe"),
            (c"audio-display", "no"),
            (c"input-default-bindings", "no"),
            (c"input-vo-keyboard", "no"),
            (c"tls-verify", "yes"),
            (c"network-timeout", "20"),
            (c"cache", "yes"),
            (c"gapless-audio", "yes"),
            (c"prefetch-playlist", "yes"),
            (c"demuxer-max-bytes", "32MiB"),
            (c"demuxer-max-back-bytes", "8MiB"),
            (c"audio-client-name", "YouTube Music"),
        ] {
            core.set_option(name, value)?;
        }
        // YouTube slows a request for more than about 10 MB to 30 KB/s, so read long streams
        // in parts. mpv 0.42 can download with curl; other builds use FFmpeg, which ignores
        // the size before 8.1.
        core.set_optional(c"curl-max-request-size", c"10000000")?;
        core.set_option(c"stream-lavf-o", "request_size=10000000")?;
        // mpv also starts a Lua VM for each built-in script. This player is
        // controlled only over IPC, so none of them has any use. Older mpv
        // releases lack some of these scripts, and so their switches; an mpv
        // built without scripting, like the macOS app's, lacks all of them.
        for name in [
            c"load-scripts",
            c"osc",
            c"ytdl",
            c"load-auto-profiles",
            c"load-commands",
            c"load-context-menu",
            c"load-positioning",
            c"load-select",
            c"load-stats-overlay",
        ] {
            core.set_optional(name, c"no")?;
        }
        // mpv 0.39 and older call this switch load-osd-console. Newer releases
        // warn that the old name is deprecated, so set it only as a fallback.
        if !core.set_optional(c"load-console", c"no")? {
            core.set_optional(c"load-osd-console", c"no")?;
        }
        // On macOS OpenGL runs over AppleMetalOpenGLRenderer: avoid multi-pass
        // separable scalers and intermediate float FBOs (collapsing each frame
        // into a single GPU pass), and keep VideoToolbox on one decode thread
        // so FFmpeg worker threads do not serialize on VTDecompressionSession.
        #[cfg(target_os = "macos")]
        for (name, value) in [
            (c"hwdec-threads", c"1"),
            (c"scale", c"bilinear"),
            (c"dscale", c"bilinear"),
            (c"cscale", c"bilinear"),
            (c"dither", c"no"),
            (c"correct-downscaling", c"no"),
            (c"linear-downscaling", c"no"),
            (c"sigmoid-upscaling", c"no"),
            (c"hdr-compute-peak", c"no"),
        ] {
            core.set_optional(name, value)?;
        }
        // Captions as the web draws them over video: white Roboto on a 75%
        // black box per line, 2% above the bottom, sized to 16/360 of the
        // player's height (mpv sizes at a 720-pixel-high window). mpv 0.38
        // renamed sub-border-color, so older releases keep their own box color.
        for (name, value) in [
            (c"sub-font", c"Roboto"),
            (c"sub-font-size", c"38"),
            (c"sub-color", c"#FFFFFF"),
            (c"sub-border-style", c"opaque-box"),
            (c"sub-outline-color", c"#BF080808"),
            (c"sub-border-color", c"#BF080808"),
            (c"sub-outline-size", c"2"),
            (c"sub-shadow-offset", c"0"),
            (c"sub-margin-y", c"14"),
        ] {
            core.set_optional(name, value)?;
        }
        // Without this libmpv trusts only the roots already in the Windows store, and a new PC's
        // store lacks the ones YouTube uses.
        #[cfg(windows)]
        if let Some(roots) = super::ytdlp::bundled_roots()
            && let Some(roots) = roots.to_str()
        {
            core.set_option(c"tls-ca-file", roots)?;
        }
        core.set_option(
            c"volume",
            &super::volume::mpv_volume(options.volume).to_string(),
        )?;
        core.set_option(c"speed", &f64::from(options.speed).to_string())?;
        core.set_option(c"af", &options.equalizer.filter())?;
        core.set_option(
            c"input-ipc-server",
            socket
                .to_str()
                .context("Invalid private playback directory")?,
        )?;
        if let Some(device) = &options.audio_device {
            core.set_option(c"audio-device", device)?;
        }
        if let Some(ao) = &options.audio_output {
            core.set_option(c"ao", ao)?;
        }
        ensure!(
            unsafe { (api.initialize)(core.handle.as_ptr()) } >= 0,
            "Could not initialize mpv"
        );
        Ok(core)
    }

    /// Set an option that older mpv releases may not have, and report whether
    /// this one has it.
    fn set_optional(&self, name: &CStr, value: &CStr) -> Result<bool> {
        let result = unsafe {
            (self.api.set_option_string)(self.handle.as_ptr(), name.as_ptr(), value.as_ptr())
        };
        ensure!(
            result >= 0 || result == MPV_ERROR_OPTION_NOT_FOUND,
            "Could not set mpv startup option {} ({result})",
            name.to_string_lossy()
        );
        Ok(result >= 0)
    }

    fn set_option(&self, name: &CStr, value: &str) -> Result<()> {
        let value = CString::new(value).context("Invalid mpv startup option")?;
        let result = unsafe {
            (self.api.set_option_string)(self.handle.as_ptr(), name.as_ptr(), value.as_ptr())
        };
        ensure!(
            result >= 0,
            "Could not set mpv startup option {} ({result})",
            name.to_string_lossy()
        );
        Ok(())
    }

    /// Open mpv's control socket and observe the properties the player reports.
    pub(super) fn connect(
        &self,
        socket_path: &Path,
        watch_audio_devices: bool,
    ) -> Result<MpvConnection> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let socket = loop {
            match IpcStream::connect(socket_path) {
                Ok(socket) => break socket,
                Err(_) if Instant::now() < deadline => {
                    self.poll_events().context("mpv exited during startup")?;
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => return Err(error).context("mpv did not open its control socket"),
            }
        };
        let mut connection = MpvConnection::new(socket);
        connection
            .socket
            .set_write_timeout(Some(Duration::from_secs(2)))?;
        // Settings and desktop controls own volume and speed. A delayed
        // notification from mpv could overwrite a newer choice.
        for (id, name) in [
            "time-pos",
            "duration",
            "pause",
            "paused-for-cache",
            "demuxer-cache-time",
            #[cfg(test)]
            "speed",
        ]
        .iter()
        .enumerate()
        {
            connection.command(json!(["observe_property", id + 1, name]), None)?;
        }
        // Position observers use 1 + 6n; reserve zero for seekability.
        connection.command(json!(["observe_property", 0, "seekable"]), None)?;
        if watch_audio_devices {
            connection.command(observe_audio_devices(), None)?;
        }
        #[cfg(target_os = "linux")]
        for observer in SoundServer::observers() {
            connection.command(observer, None)?;
        }
        #[cfg(target_os = "macos")]
        connection.command(json!(["observe_property", 8, "video-params"]), None)?;
        // IPC always observes time-pos as a double. libmpv can wake the
        // actor only when the whole second on the clock changes.
        const MPV_FORMAT_INT64: c_int = 4;
        let result = unsafe {
            (self.api.observe_property)(
                self.handle.as_ptr(),
                1,
                c"time-pos".as_ptr(),
                MPV_FORMAT_INT64,
            )
        };
        if result < 0 {
            eprintln!(
                "Could not observe whole seconds in mpv ({result}). Keeping continuous updates."
            );
        }
        Ok(connection)
    }

    /// The core can announce shutdown while its control socket is still open.
    pub(super) fn wake_on_events(&mut self, wake: &Arc<Waker>) {
        let data = Arc::as_ptr(wake).cast_mut().cast();
        unsafe { (self.api.set_wakeup_callback)(self.handle.as_ptr(), Some(wake_player), data) };
        self._wake = Some(wake.clone());
    }

    /// The only property on this client is the whole-second clock.
    pub(super) fn poll_events(&self) -> Result<bool> {
        let mut tick = false;
        loop {
            let event = unsafe { (self.api.wait_event)(self.handle.as_ptr(), 0.) };
            match unsafe { (*event).event_id } {
                0 => return Ok(tick),
                1 => bail!("mpv stopped unexpectedly"),
                22 => tick = true, // MPV_EVENT_PROPERTY_CHANGE
                _ => {}
            }
        }
    }
}

impl Drop for MpvCore {
    fn drop(&mut self) {
        // Clear the callback before releasing its Arc.
        unsafe {
            (self.api.set_wakeup_callback)(self.handle.as_ptr(), None, std::ptr::null_mut());
            (self.api.terminate_destroy)(self.handle.as_ptr());
        }
    }
}

pub(super) fn speed_command(speed: PlaybackSpeed) -> Value {
    json!(["set_property", "speed", speed])
}

pub(super) fn observe_audio_devices() -> Value {
    json!(["observe_property", 9, "audio-device-list"])
}

/// The outputs of the first audio system mpv would use. It lists each output again
/// under every other system it supports, and ALSA's many aliases.
fn audio_devices(list: &Value) -> Vec<AudioDevice> {
    let devices = || {
        list.as_array().into_iter().flatten().filter_map(|device| {
            let name = device["name"].as_str()?;
            let (system, _) = name.split_once('/')?;
            let description = device["description"]
                .as_str()
                .filter(|text| !text.is_empty());
            Some((system, name, description.unwrap_or(name)))
        })
    };
    let preferred = devices().next().map(|(system, ..)| system);
    devices()
        .filter(|(system, ..)| Some(*system) == preferred)
        .map(|(_, name, description)| AudioDevice {
            name: name.to_owned(),
            description: description.to_owned(),
        })
        .collect()
}

pub(super) fn load_command(url: &str, title: &str, gain_db: f64, options: PlayOptions) -> Value {
    // Named arguments, because mpv 0.38 inserted an index argument before the
    // options; positional ones work with only one side of that change.
    json!({"name": "loadfile", "url": url, "flags": "replace", "options": {
        "force-media-title": title,
        "start": options.start.to_string(),
        "pause": if options.paused { "yes" } else { "no" },
        // A file-local option: it applies to this entry only, including when
        // mpv reaches a prepared entry on its own, and sits on top of the
        // user's volume instead of changing it. mpv before 0.38 ignores it,
        // so songs play unlevelled there.
        "volume-gain": gain_db.to_string(),
    }})
}

/// What mpv's HLS workarounds would pass on to the segments' connections: the certificate
/// check with its roots, and the network timeout in microseconds.
fn segment_options() -> String {
    let options = "tls_verify=1,timeout=20000000";
    #[cfg(windows)]
    if let Some(roots) = super::ytdlp::bundled_roots()
        && let Some(roots) = roots.to_str()
    {
        return format!("{options},ca_file=%{}%{roots}", roots.len());
    }
    options.into()
}

impl ResolvedStream {
    pub(super) fn load_command(&self, title: &str, options: PlayOptions) -> Value {
        let mut command = load_command(&self.url, title, self.gain_db, options);
        if self.is_live()
            && let Some(options) = command["options"].as_object_mut()
        {
            options.remove("start");
            // With its HLS workarounds, mpv first seeks a live stream to the start of its
            // rewind window, often an hour back. FFmpeg 9.1 made these streams seekable.
            options.insert("demuxer-lavf-hacks".into(), json!("no"));
            options.insert("demuxer-lavf-o".into(), json!(segment_options()));
            if let Some(audio) = &self.live_audio {
                options.insert("audio-file".into(), json!(audio));
                // The two playlists can start a segment apart, so keep YouTube's timestamps.
                options.insert("rebase-start-time".into(), json!("no"));
            }
        }
        command
    }
}

/// mpv accepts signed integer request IDs. Zero is an untagged command,
/// positive IDs are loads or seeks, and negative IDs carry a tag and a
/// track ID or revision. Reserve every eighth ID for requests with no tag.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ReplyTag(i64);

impl ReplyTag {
    const STRIDE: i64 = 8;
    pub(super) const PREPARE: Self = Self(1);
    const LOADED_SEEKABLE: Self = Self(2);
    const LOADED_DURATION: Self = Self(3);
    const OPENING_POSITION: Self = Self(4);
    const SEEKABLE: Self = Self(5);
    const SEEK_POSITION: Self = Self(6);
    const PAUSE: Self = Self(7);

    pub(super) fn id(self, serial: u64) -> Result<i64> {
        i64::try_from(serial)?
            .checked_mul(-Self::STRIDE)
            .and_then(|base| base.checked_sub(self.0))
            .context("mpv request ID overflow")
    }

    fn split(id: i64) -> (Self, u64) {
        (
            Self(-(id % Self::STRIDE)),
            (id / Self::STRIDE).unsigned_abs(),
        )
    }
}

/// Owns the socket and its unread messages across both request and event reads.
pub(super) struct MpvConnection {
    socket: IpcStream,
    pending: Vec<u8>,
    buffer: [u8; 16384],
}

const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

impl AsWaitable for MpvConnection {
    fn as_waitable(&self) -> Waitable<'_> {
        self.socket.as_waitable()
    }
}

impl MpvConnection {
    pub(super) fn new(socket: IpcStream) -> Self {
        Self {
            socket,
            pending: Vec::new(),
            buffer: [0; 16384],
        }
    }

    pub(super) fn command(&mut self, command: Value, request_id: Option<i64>) -> Result<()> {
        let mut message = json!({ "command": command });
        if let Some(id) = request_id {
            message["request_id"] = id.into();
        }
        self.send(message)
    }

    fn send(&mut self, message: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(b'\n');
        self.socket
            .write_all(&bytes)
            .context("Could not send the command to mpv")
    }

    /// Subtitle and video downloads must not block Pause, Next or Quit.
    pub(super) fn async_command(&mut self, command: Value) -> Result<i64> {
        let request_id = Self::next_request_id();
        self.send(json!({"command": command, "async": true, "request_id": request_id}))?;
        Ok(request_id)
    }

    pub(super) fn pause(&mut self, paused: bool, revision: u64) -> Result<()> {
        self.command(json!(["set_property", "pause", paused]), None)?;
        // A no-op set produces no property-change; always acknowledge the latest intent.
        self.command(
            json!(["get_property", "pause"]),
            Some(ReplyTag::PAUSE.id(revision)?),
        )
    }

    fn next_request_id() -> i64 {
        static NEXT_REQUEST_ID: AtomicI64 = AtomicI64::new(-ReplyTag::STRIDE);
        NEXT_REQUEST_ID.fetch_sub(ReplyTag::STRIDE, Ordering::Relaxed)
    }

    pub(super) fn request(
        &mut self,
        command: Value,
        mut on_event: impl FnMut(Value),
    ) -> Result<Value> {
        let request_id = Self::next_request_id();
        self.command(command, Some(request_id))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let value = self.read_message(deadline)?;
            if value["request_id"].as_i64() == Some(request_id) {
                ensure!(
                    value["error"] == "success",
                    "mpv could not update playback credentials"
                );
                return Ok(value["data"].clone());
            }
            on_event(value);
        }
    }

    /// mpv starts a track enabled during a file's opening seek from 0:00, not from
    /// the position the other tracks seek to. A video resumed partway would then
    /// read and decode everything before that point first, which at 720p and up
    /// takes minutes. Seeking again starts every track at that position.
    pub(super) fn resync_opening_seek(&mut self, mut on_event: impl FnMut(Value)) -> Result<()> {
        let seeking = self.request(json!(["get_property", "seeking"]), &mut on_event);
        if !seeking.is_ok_and(|seeking| seeking == true) {
            return Ok(());
        }
        // While seeking, mpv reports the seek's target as the position.
        let Ok(position) = self.request(json!(["get_property", "time-pos"]), &mut on_event) else {
            return Ok(());
        };
        let Some(position) = position
            .as_f64()
            .filter(|position| position.is_finite() && *position >= 0.)
        else {
            return Ok(());
        };
        self.command(json!(["seek", position, "absolute+exact"]), None)
    }

    pub(super) fn has_message(&self) -> bool {
        self.pending.contains(&b'\n')
    }

    fn take_message(&mut self) -> Option<Result<Value>> {
        let end = self.pending.iter().position(|byte| *byte == b'\n')?;
        let message = serde_json::from_slice(&self.pending[..=end]).context("Invalid mpv response");
        drop(self.pending.drain(..=end));
        Some(message)
    }

    fn read_chunk(&mut self, closed: &str) -> Result<bool> {
        match self.socket.read(&mut self.buffer) {
            Ok(0) => bail!("{closed}"),
            Ok(size) => {
                self.pending.extend_from_slice(&self.buffer[..size]);
                Ok(true)
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(error).context("Lost the connection to mpv"),
        }
    }

    pub(super) fn read_message(&mut self, deadline: Instant) -> Result<Value> {
        loop {
            let timeout = deadline
                .checked_duration_since(Instant::now())
                .filter(|timeout| !timeout.is_zero())
                .context("mpv stopped responding")?;
            if let Some(message) = self.take_message() {
                return message;
            }
            self.socket.set_read_timeout(Some(timeout))?;
            if self.read_chunk("mpv closed its connection")? {
                ensure!(
                    self.pending.len() <= MAX_RESPONSE_BYTES,
                    "Oversized mpv response"
                );
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct SeekRequest {
    pub(super) track_id: u64,
    pub(super) revision: u64,
    pub(super) seconds: f64,
}

#[derive(PartialEq)]
enum SeekPhase {
    Opening,
    CheckStart,
    Seekability,
    Command,
    Acceptance,
    Start,
    Restart,
    PositionRequest,
    Position,
}

pub(super) struct ActiveSeek {
    request: SeekRequest,
    phase: SeekPhase,
}

const HIGH_RES_POSITION_INTERVAL: Duration = Duration::from_millis(200);
const EARLY_TRACK_HIGH_RES_SECONDS: f64 = 3.5;
const CLOCK_BUFFER_SECONDS: f64 = 3.;
const LOW_RES_POSITION_INTERVAL: Duration = Duration::from_secs(2);
const POSITION_JUMP_SECONDS: f64 = 0.5;
const BUFFERED_EMIT_INTERVAL: Duration = Duration::from_millis(1000);
const BUFFERED_JUMP_SECONDS: f64 = 5.;
const VIDEO_LAG_SECONDS: f64 = 1.;
const END_MARGIN_SECONDS: f64 = 5.;

/// Only the picture failed. Leave the audio stream open through every retry.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum VideoRecovery {
    #[default]
    Idle,
    CheckAt(Instant),
    Checking(i64),
    Interrupted,
    Adding(i64),
    Selecting,
    NeedsSync,
    /// The replacement has its own buffer outside the original EDL.
    External,
}

impl VideoRecovery {
    pub(super) fn cancel_check(&mut self) {
        if matches!(self, Self::CheckAt(_) | Self::Checking(_)) {
            *self = Self::Idle;
        }
    }

    pub(super) fn expect_picture(&mut self, now: Instant) {
        self.cancel_check();
        if *self == Self::Idle {
            *self = Self::CheckAt(now + Duration::from_secs(2));
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum PositionClock {
    #[default]
    Continuous,
    Seconds,
    Sampling(i64),
}

#[derive(Clone, Copy)]
pub(super) struct EmittedPosition {
    track_id: u64,
    seconds: f64,
    at: Instant,
    /// Set once an advancing sample follows the initial one, so play-to-audio
    /// latency and desktop clock startup stay unthrottled.
    advancing: bool,
}

#[derive(Clone, Copy)]
pub(super) struct EmittedBuffered {
    track_id: u64,
    seconds: f64,
    at: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PauseSync {
    #[default]
    Synced,
    /// Reapply `target` once the current file finishes loading.
    AfterLoad { target: bool },
    /// Waiting for `pause:{revision}` confirmation after applying `target`.
    AwaitingAck { target: bool, revision: u64 },
}

impl PauseSync {
    fn target(self) -> Option<bool> {
        match self {
            Self::Synced => None,
            Self::AfterLoad { target } | Self::AwaitingAck { target, .. } => Some(target),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum SpeedChange {
    WaitingForProgress,
    ResumeAt(f64),
}

#[derive(Default)]
pub(super) struct PlaybackState {
    pub(super) file_active: bool,
    /// The acknowledged next entry between the current file's EOF and its start-file.
    pub(super) advancing_to: Option<u64>,
    pub(super) desired: Option<u64>,
    pub(super) upcoming: Option<u64>,
    pub(super) current: Option<u64>,
    pub(super) entries: HashMap<u64, u64>,
    pub(super) loaded: bool,
    pub(super) metadata_requested: bool,
    pub(super) start: f64,
    pub(super) upcoming_start: f64,
    pub(super) drain_audio: bool,
    pub(super) position: Option<f64>,
    pub(super) speed_change: Option<SpeedChange>,
    pub(super) duration: Option<f64>,
    pub(super) seekable: bool,
    pub(super) buffering: bool,
    pub(super) paused: bool,
    pub(super) pause_sync: PauseSync,
    pub(super) pause_revision: u64,
    pub(super) restarted: bool,
    pub(super) seek: Option<ActiveSeek>,
    pub(super) next_seek: Option<SeekRequest>,
    /// Where the last seek accepted by mpv aimed. A seek into the last seconds
    /// can land at an earlier keyframe and then end at once.
    pub(super) accepted_seek_target: Option<f64>,
    pub(super) position_observer: u64,
    pub(super) position_clock: PositionClock,
    /// Caption tracks of the loaded and upcoming tracks, by track ID.
    pub(super) captions: HashMap<u64, super::native::ResolvedCaptions>,
    /// Preferred caption track, or `None` for the automatic default.
    pub(super) caption_language: Option<super::CaptionPreference>,
    /// Which of the loaded and upcoming tracks stream live.
    pub(super) live: HashSet<u64>,
    /// Where in its rewind window the loaded live stream started playing.
    pub(super) live_origin: Option<f64>,
    pub(super) captions_enabled: bool,
    /// In-flight `sub-add` request ID and its URL, serialized so switches never race in mpv.
    pub(super) caption_request: Option<(i64, String)>,
    /// Caption URL confirmed loaded on the active file, removed before loading a replacement.
    pub(super) caption_loaded: Option<String>,
    /// Set when a completed/failed in-flight download leaves a newer caption choice waiting.
    pub(super) caption_sync_needed: bool,
    /// Cleared once we've returned the detached decoder's freed memory.
    pub(super) video_detached_at: Option<Instant>,
    pub(super) video_recovery: VideoRecovery,
    /// Set when `desired` ends with `StreamInterrupted` or `Error` so the actor
    /// synchronously clears the playlist and stops mpv before an appended track starts.
    pub(super) stop_on_failure: bool,
    /// Native display size (`dw`, `dh`) of the active video stream on macOS.
    #[cfg(target_os = "macos")]
    pub(super) video_source_size: Option<(i32, i32)>,
    pub(super) last_position: Option<EmittedPosition>,
    pub(super) last_buffered: Option<EmittedBuffered>,
    pub(super) buffered: Option<f64>,
    pub(super) cue: Option<std::ops::Range<f64>>,
    #[cfg(target_os = "linux")]
    pub(super) sound_server: SoundServer,
}

/// glibc and macOS libmalloc keep freed memory resident, so the decoder and
/// renderer buffers that leaving video frees would stay in the process.
/// Keep this off the UI thread and out of the window switch.
pub(crate) fn release_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
    #[cfg(target_os = "macos")]
    unsafe {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
        }
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

/// Losing the picture alone does not end the file. mpv can report a full
/// cache containing only audio, or a video stream cut short mid-play.
fn video_ended_early(cache: &Value, seconds: f64) -> bool {
    let Some(streams) = cache["ts-per-stream"].as_array() else {
        return false;
    };
    let stream = |kind: &str| streams.iter().find(|s| s["type"] == kind);
    let Some(audio_end) = stream("audio").and_then(|s| s["cache-end"].as_f64()) else {
        return false;
    };
    if cache["eof"] != true || audio_end <= seconds + END_MARGIN_SECONDS {
        return false;
    }
    stream("video").is_none_or(|v| {
        v["cache-end"]
            .as_f64()
            .is_some_and(|end| seconds > end + VIDEO_LAG_SECONDS)
    })
}

impl PlaybackState {
    pub(super) fn loaded_track(&self) -> Option<u64> {
        self.current
            .filter(|id| self.loaded && Some(*id) == self.desired)
    }

    /// Only coalesce steady playback. Keep the precise observer when
    /// starting, seeking, pausing, following lyrics or nearing a buffer edge.
    pub(super) fn sync_position_clock(
        &mut self,
        connection: &mut MpvConnection,
        tick: bool,
    ) -> Result<()> {
        // Keep the original observer until libmpv actually sends a tick.
        if !tick && self.position_clock == PositionClock::Continuous {
            return Ok(());
        }
        let steady = self.restarted
            && !self.paused
            && self.cue.is_none()
            && self.speed_change.is_none()
            && self.seek.is_none()
            && self.next_seek.is_none()
            && self.last_position.is_some_and(|last| {
                last.advancing
                    && last.seconds >= EARLY_TRACK_HIGH_RES_SECONDS
                    && self.loaded_track() == Some(last.track_id)
                    && self
                        .buffered
                        .is_some_and(|end| end > last.seconds + CLOCK_BUFFER_SECONDS)
            });
        if !steady {
            if self.position_clock != PositionClock::Continuous {
                self.position_clock = PositionClock::Continuous;
                connection.command(
                    json!(["observe_property", self.position_observer, "time-pos"]),
                    None,
                )?;
            }
            return Ok(());
        }
        if self.position_clock == PositionClock::Continuous {
            let old = self.position_observer.max(1);
            connection.command(json!(["unobserve_property", old]), None)?;
            self.position_observer = old + 6;
            self.position_clock = PositionClock::Seconds;
        }
        if tick && self.position_clock == PositionClock::Seconds {
            // Use the exact position, including the fractional second. The
            // socket orders the reply with track changes, seeks and pauses.
            let id = MpvConnection::next_request_id();
            connection.command(json!(["get_property", "time-pos"]), Some(id))?;
            self.position_clock = PositionClock::Sampling(id);
        }
        Ok(())
    }

    pub(super) fn request_video_cache(
        &mut self,
        connection: &mut MpvConnection,
        now: Instant,
    ) -> Result<Option<Instant>> {
        let VideoRecovery::CheckAt(due) = self.video_recovery else {
            return Ok(None);
        };
        if now < due {
            return Ok(Some(due));
        }
        let id = MpvConnection::next_request_id();
        connection.command(json!(["get_property", "demuxer-cache-state"]), Some(id))?;
        self.video_recovery = VideoRecovery::Checking(id);
        Ok(None)
    }

    pub(super) fn should_resync_opening_seek(&self) -> bool {
        !self.restarted
            && self
                .seek
                .as_ref()
                .is_none_or(|seek| seek.phase == SeekPhase::Opening)
    }

    pub(super) fn set_desired(&mut self, desired: Option<u64>) {
        self.desired = desired;
        self.video_recovery = VideoRecovery::Idle;
        self.stop_on_failure = false;
        if self.current != desired {
            self.loaded = false;
        }
    }

    pub(super) fn set_speed(
        &mut self,
        speed: PlaybackSpeed,
        connection: &mut MpvConnection,
    ) -> Result<()> {
        self.speed_change = self.loaded_track().and(self.position).map(|position| {
            if self.paused && self.pause_sync == PauseSync::Synced && self.seekable {
                SpeedChange::ResumeAt(position)
            } else {
                SpeedChange::WaitingForProgress
            }
        });
        connection.command(speed_command(speed), None)
    }

    pub(super) fn set_paused(
        &mut self,
        paused: bool,
        connection: &mut MpvConnection,
    ) -> Result<()> {
        // mpv still has audio queued at the old speed. Refill once on Play,
        // even if the user changed speed several times while paused.
        if !paused && let Some(SpeedChange::ResumeAt(at)) = self.speed_change {
            self.speed_change = Some(SpeedChange::WaitingForProgress);
            if self.seekable && self.seek.is_none() && self.next_seek.is_none() {
                connection.command(json!(["seek", at, "absolute+exact"]), None)?;
            }
        }
        self.pause_revision += 1;
        self.paused = paused;
        self.pause_sync = if self.loaded_track().is_some() {
            PauseSync::AwaitingAck {
                target: paused,
                revision: self.pause_revision,
            }
        } else {
            PauseSync::AfterLoad { target: paused }
        };
        connection.pause(paused, self.pause_revision)
    }

    pub(super) fn pause_after_load(&mut self, paused: bool) {
        self.paused = paused;
        self.pause_sync = PauseSync::AfterLoad { target: paused };
    }

    /// Reconcile post-load metadata, captions, and deferred pause state once
    /// the desired file is loaded. Called both from `read_messages` and once per
    /// actor loop iteration so `file-loaded` arriving during a synchronous
    /// `MpvConnection::request` can never stall post-load sync.
    pub(super) fn sync_loaded_file(&mut self, connection: &mut MpvConnection) -> Result<()> {
        let Some(track_id) = self.loaded_track() else {
            return Ok(());
        };
        // A seek to the next episode's bookmark flushes the audio output. Let the
        // current track finish first, then restore gapless playback for ordinary songs.
        let drain = self.upcoming_start > 0.;
        if self.drain_audio != drain {
            let gapless = if drain { "no" } else { "yes" };
            connection.command(json!(["set_property", "gapless-audio", gapless]), None)?;
            self.drain_audio = drain;
        }
        let need_metadata = !self.metadata_requested;
        if need_metadata {
            self.metadata_requested = true;
            connection.command(
                json!(["get_property", "seekable"]),
                Some(ReplyTag::LOADED_SEEKABLE.id(track_id)?),
            )?;
            connection.command(
                json!(["get_property", "duration"]),
                Some(ReplyTag::LOADED_DURATION.id(track_id)?),
            )?;
        }
        if let PauseSync::AfterLoad { target } = self.pause_sync {
            self.pause_revision += 1;
            self.pause_sync = PauseSync::AwaitingAck {
                target,
                revision: self.pause_revision,
            };
            connection.pause(target, self.pause_revision)?;
        }
        if need_metadata || std::mem::take(&mut self.caption_sync_needed) {
            self.apply_captions(connection)?;
        }
        Ok(())
    }

    pub(super) fn stop_after_failure(&mut self, connection: &mut MpvConnection) -> Result<bool> {
        if !std::mem::take(&mut self.stop_on_failure) {
            return Ok(false);
        }
        self.discard_upcoming();
        connection.command(json!(["playlist-clear"]), None)?;
        connection.command(json!(["stop"]), None)?;
        Ok(true)
    }

    pub(super) fn read_messages(
        &mut self,
        connection: &mut MpvConnection,
        events: &async_channel::Sender<PlayerEvent>,
    ) -> Result<bool> {
        // A synchronous request can leave complete events after its reply.
        if !connection.has_message()
            && !connection.read_chunk("mpv closed its connection. Restart the app to reconnect.")?
        {
            return Ok(false);
        }
        let mut stopped_on_failure = false;
        // Asynchronous events have no caller awaiting a specific response.
        while let Some(message) = connection.take_message() {
            let Ok(message) = message else { continue };
            self.message(message, events);
            stopped_on_failure |= self.stop_after_failure(connection)?;
            self.sync_loaded_file(connection)?;
            self.write_seek(connection)?;
        }
        ensure!(
            connection.pending.len() <= MAX_RESPONSE_BYTES,
            "mpv returned an oversized response."
        );
        Ok(stopped_on_failure)
    }

    /// Remember what mpv can't tell about a stream it is about to load as `track_id`.
    pub(super) fn remember_stream(&mut self, track_id: u64, stream: &ResolvedStream) {
        let keep = [self.current, self.desired, self.upcoming];
        let kept = |id: &u64| *id != track_id && keep.contains(&Some(*id));
        self.captions.retain(|id, _| kept(id));
        self.live.retain(kept);
        if !stream.captions.is_empty() {
            self.captions.insert(track_id, stream.captions.clone());
        }
        if stream.is_live() {
            self.live.insert(track_id);
        }
    }

    fn plays_live(&self) -> bool {
        self.current.is_some_and(|id| self.live.contains(&id))
    }

    fn wanted_caption_url(&self) -> Option<&str> {
        let track_id = self.loaded_track()?;
        self.captions
            .get(&track_id)?
            .select_url(self.caption_language.as_ref())
            .map(|(_, url)| url)
    }

    pub(super) fn emit_caption_tracks(
        &self,
        track_id: u64,
        events: &async_channel::Sender<PlayerEvent>,
    ) {
        if let Some(caps) = self.captions.get(&track_id)
            && caps.tracks.len() > 1
        {
            let _ = events.send_blocking(PlayerEvent::CaptionTracks {
                track_id,
                tracks: caps.public_tracks(),
                active: caps.select(self.caption_language.as_ref()),
            });
        }
    }

    /// Show or hide captions on the loaded file. mpv fetches the track the
    /// first time they show, so a video watched without them never loads it.
    pub(super) fn apply_captions(&mut self, connection: &mut MpvConnection) -> Result<()> {
        if self.captions_enabled
            && self.caption_request.is_none()
            && let Some(url) = self.wanted_caption_url().map(str::to_owned)
            && self.caption_loaded.as_deref() != Some(url.as_str())
        {
            if self.caption_loaded.take().is_some() {
                connection.command(json!(["sub-remove"]), None)?;
            }
            let id = connection.async_command(json!(["sub-add", &url, "select"]))?;
            self.caption_request = Some((id, url));
        }
        connection.command(
            json!(["set_property", "sub-visibility", self.captions_enabled]),
            None,
        )
    }

    pub(super) fn discard_upcoming(&mut self) {
        self.upcoming = None;
        self.advancing_to = None;
        self.upcoming_start = 0.;
        // Next can adopt an entry before mpv delivers start-file. Preparing the
        // following song must preserve that entry's event identity as well.
        self.entries
            .retain(|_, id| Some(*id) == self.current || Some(*id) == self.desired);
    }

    pub(super) fn replace_entry(&mut self, track_id: u64) {
        // After EOF, mpv can start the prepared entry before its start-file
        // event arrives. When we load it again, the old stop belongs to that
        // entry even though both loads share the app's track ID.
        self.entries.retain(|_, id| *id != track_id);
        if self.current == Some(track_id) {
            self.current = None;
        }
        self.loaded = false;
        self.stop_on_failure = false;
        self.reset_telemetry();
    }

    pub(super) fn invalidate_seeks(&mut self) {
        self.seek = None;
        self.next_seek = None;
        self.accepted_seek_target = None;
        self.restarted = false;
        self.reset_telemetry();
    }

    fn reset_telemetry(&mut self) {
        if matches!(self.position_clock, PositionClock::Sampling(_)) {
            self.position_clock = PositionClock::Seconds;
        }
        self.speed_change = None;
        self.last_position = None;
        self.last_buffered = None;
        self.buffered = None;
    }

    fn flush_position_for_pause(
        &mut self,
        track_id: u64,
        events: &async_channel::Sender<PlayerEvent>,
    ) {
        if let Some(seconds) = self.position
            && self
                .last_position
                .is_some_and(|last| last.track_id == track_id && last.seconds != seconds)
        {
            let _ = events.send_blocking(PlayerEvent::Position { track_id, seconds });
        }
        self.last_position = None;
    }

    pub(super) fn queue_seek(
        &mut self,
        request: SeekRequest,
        events: &async_channel::Sender<PlayerEvent>,
    ) {
        if !self.loaded && self.desired == Some(request.track_id) {
            self.seek = Some(ActiveSeek {
                request,
                phase: SeekPhase::Opening,
            });
        } else if self.loaded
            && self.current == Some(request.track_id)
            && self.current == self.desired
        {
            self.next_seek = Some(request);
        } else {
            Self::seek_finished(
                request,
                Err("This track is no longer ready to seek.".into()),
                events,
            );
        }
    }

    fn seek_finished(
        request: SeekRequest,
        result: Result<f64, String>,
        events: &async_channel::Sender<PlayerEvent>,
    ) {
        let _ = events.send_blocking(PlayerEvent::SeekFinished {
            track_id: request.track_id,
            revision: request.revision,
            result,
        });
    }

    /// Ends seeks mpv will no longer answer. They count as done when the song finished or
    /// reopens at the latest one's target.
    fn end_seeks(&mut self, done: bool, events: &async_channel::Sender<PlayerEvent>) {
        for request in [
            self.seek.take().map(|seek| seek.request),
            self.next_seek.take(),
        ]
        .into_iter()
        .flatten()
        {
            let result = if done {
                Ok(request.seconds)
            } else {
                Err("Playback ended before the seek completed.".into())
            };
            Self::seek_finished(request, result, events);
        }
        self.restarted = false;
    }

    pub(super) fn write_seek(&mut self, connection: &mut MpvConnection) -> Result<()> {
        if let Some(seek) = &mut self.seek
            && seek.phase == SeekPhase::Opening
            && self.current == Some(seek.request.track_id)
            && self.current == self.desired
        {
            // mpv rejects seek commands before file-loaded, but still reads the
            // file's start option while opening the stream. Keep the connection.
            if !self.loaded
                && !self.live.contains(&seek.request.track_id)
                && self.start != seek.request.seconds
            {
                self.start = seek.request.seconds;
                connection.command(
                    json!([
                        "set_property",
                        "file-local-options/start",
                        self.start.to_string()
                    ]),
                    None,
                )?;
            }
            if self.restarted {
                connection.command(
                    json!(["get_property", "time-pos"]),
                    Some(ReplyTag::OPENING_POSITION.id(seek.request.revision)?),
                )?;
                seek.phase = SeekPhase::CheckStart;
            }
        }
        // When a seek beyond the buffer stalls, let the listener jump back
        // without waiting for that data. Keep coalescing jumps further ahead.
        if let Some(buffered) = self.buffered
            && let Some(seek) = &mut self.seek
            && seek.phase == SeekPhase::Restart
            && seek.request.seconds > buffered
            && let Some(request) = self.next_seek.take_if(|next| next.seconds <= buffered)
        {
            seek.request = request;
            seek.phase = SeekPhase::Command;
        }
        if self.seek.is_none()
            && self.restarted
            && let Some(request) = self.next_seek.take()
        {
            connection.command(
                json!(["get_property", "seekable"]),
                Some(ReplyTag::SEEKABLE.id(request.revision)?),
            )?;
            self.seek = Some(ActiveSeek {
                request,
                phase: SeekPhase::Seekability,
            });
        }
        if let Some(seek) = &mut self.seek
            && seek.phase == SeekPhase::Command
        {
            connection.command(
                json!(["seek", seek.request.seconds, "absolute"]),
                Some(seek.request.revision.try_into()?),
            )?;
            seek.phase = SeekPhase::Acceptance;
        }
        if let Some(seek) = &mut self.seek
            && seek.phase == SeekPhase::PositionRequest
        {
            // A fresh observer fences out cached position notifications from before the seek.
            let old_observer = self.position_observer.max(1);
            self.position_observer = old_observer + 6;
            connection.command(json!(["unobserve_property", old_observer]), None)?;
            connection.command(
                json!(["observe_property", self.position_observer, "time-pos"]),
                Some(ReplyTag::SEEK_POSITION.id(seek.request.revision)?),
            )?;
            seek.phase = SeekPhase::Position;
        }
        Ok(())
    }

    fn video_interrupted(&mut self, events: &async_channel::Sender<PlayerEvent>) {
        if let Some(track_id) = self.loaded_track() {
            self.video_recovery = VideoRecovery::Interrupted;
            let _ = events.send_blocking(PlayerEvent::VideoStreamInterrupted { track_id });
        }
    }

    pub(super) fn message(&mut self, value: Value, events: &async_channel::Sender<PlayerEvent>) {
        self.message_at(value, events, Instant::now());
    }

    fn message_at(
        &mut self,
        value: Value,
        events: &async_channel::Sender<PlayerEvent>,
        now: Instant,
    ) {
        let request_id = value["request_id"].as_i64().unwrap_or(0);
        if self.position_clock == PositionClock::Sampling(request_id) {
            self.position_clock = PositionClock::Seconds;
            if let Some(track_id) = self.loaded_track() {
                self.update_position(track_id, &value["data"], events, now);
            }
            return;
        }
        if self.video_recovery == VideoRecovery::Checking(request_id) {
            self.video_recovery = VideoRecovery::Idle;
            let cache = &value["data"];
            if cache["underrun"] == true {
                self.video_recovery.expect_picture(now);
            } else if video_ended_early(cache, self.position.unwrap_or(self.start)) {
                self.video_interrupted(events);
            }
            return;
        }
        if self.video_recovery == VideoRecovery::Adding(request_id) {
            if value["error"] == "success" {
                self.video_recovery = VideoRecovery::NeedsSync;
            } else {
                self.video_interrupted(events);
            }
            return;
        }
        if self
            .caption_request
            .as_ref()
            .is_some_and(|(id, _)| *id == request_id)
        {
            let Some((_, url)) = self.caption_request.take() else {
                return;
            };
            let wanted = self.wanted_caption_url();
            let superseded = wanted != Some(url.as_str());
            if value["error"] == "success" {
                self.caption_loaded = Some(url);
                if self.captions_enabled && superseded {
                    self.caption_sync_needed = true;
                }
            } else if self.captions_enabled && superseded {
                self.caption_sync_needed = true;
            } else if self.captions_enabled
                && let Some(track_id) = self.loaded_track()
            {
                let _ = events.send_blocking(PlayerEvent::CaptionsFailed { track_id });
            }
            return;
        }
        if request_id < 0 && self.tagged_reply(request_id, &value, events) {
            return;
        }
        if request_id > 0 && self.numbered_reply(request_id.unsigned_abs(), &value, events) {
            return;
        }
        match value["event"].as_str() {
            Some("seek") if self.loaded && self.current == self.desired => {
                self.video_recovery.expect_picture(now);
                self.restarted = false;
                if let Some(seek) = &mut self.seek
                    && seek.phase == SeekPhase::Start
                {
                    seek.phase = SeekPhase::Restart;
                }
            }
            Some("playback-restart") if self.loaded && self.current == self.desired => {
                self.restarted = true;
                self.last_position = None;
                if let Some(seek) = &mut self.seek
                    && seek.phase == SeekPhase::Restart
                {
                    seek.phase = SeekPhase::PositionRequest;
                }
            }
            Some("video-reconfig") if self.video_recovery == VideoRecovery::Selecting => {
                self.video_recovery = VideoRecovery::NeedsSync;
            }
            Some("video-reconfig") => self.video_recovery.cancel_check(),
            Some("start-file") => {
                self.video_recovery = VideoRecovery::Idle;
                self.file_active = true;
                self.caption_request = None;
                self.caption_loaded = None;
                self.caption_sync_needed = false;
                self.advancing_to = None;
                self.loaded = false;
                self.seekable = false;
                self.buffering = false;
                self.position = None;
                self.duration = None;
                self.live_origin = None;
                self.accepted_seek_target = None;
                #[cfg(target_os = "macos")]
                {
                    self.video_source_size = None;
                }
                self.reset_telemetry();
                self.current = value["playlist_entry_id"]
                    .as_u64()
                    .and_then(|id| self.entries.get(&id).copied());
                if self.current.is_some() && self.current == self.upcoming {
                    self.desired = self.current;
                    self.upcoming = None;
                    self.start = std::mem::take(&mut self.upcoming_start);
                    self.paused = false;
                    self.pause_sync = PauseSync::AfterLoad { target: false };
                    self.invalidate_seeks();
                }
            }
            Some("file-loaded")
                if let Some(track_id) = self.current.filter(|id| Some(*id) == self.desired) =>
            {
                self.loaded = true;
                self.metadata_requested = false;
                self.caption_request = None;
                self.caption_loaded = None;
                self.caption_sync_needed = false;
                self.reset_telemetry();
                if self.video_detached_at.take().is_some() {
                    release_freed_memory();
                }
                let _ = events.send_blocking(PlayerEvent::Started {
                    track_id,
                    paused: self.paused,
                    captions: self.captions.contains_key(&track_id),
                    live: self.live.contains(&track_id),
                });
                self.emit_caption_tracks(track_id, events);
                if self.seekable {
                    let _ = events.send_blocking(PlayerEvent::Seekable {
                        track_id,
                        seekable: true,
                    });
                }
                if self.buffering {
                    let _ = events.send_blocking(PlayerEvent::Buffering {
                        track_id,
                        buffering: true,
                    });
                }
            }
            Some("end-file") => {
                let ended_track = value["playlist_entry_id"]
                    .as_u64()
                    .and_then(|id| self.entries.remove(&id));
                let ended_current = match (ended_track, self.current) {
                    (Some(ended), Some(current)) => ended == current,
                    (None, None) | (Some(_), None) => true,
                    (None, Some(_)) => value["playlist_entry_id"].is_null(),
                };
                if ended_current {
                    self.file_active = false;
                    self.buffering = false;
                    #[cfg(target_os = "macos")]
                    {
                        self.video_source_size = None;
                    }
                }
                if let Some(track_id) = ended_track.filter(|id| Some(*id) == self.desired) {
                    let reason = value["reason"].as_str();
                    // The IPC event carries only libmpv's text for MPV_ERROR_AO_INIT_FAILED.
                    let no_audio_output =
                        value["file_error"].as_str() == Some("audio output initialization failed");
                    let interrupted = self.interrupted_at(reason);
                    self.end_seeks(interrupted.is_some() || reason == Some("eof"), events);
                    match reason {
                        _ if let Some(seconds) = interrupted => {
                            self.discard_upcoming();
                            self.stop_on_failure = true;
                            let _ = events.send_blocking(PlayerEvent::StreamInterrupted {
                                track_id,
                                seconds,
                                no_audio_output,
                            });
                        }
                        Some("eof") => {
                            // Reject a late seek instead of waiting for this file to open again.
                            self.desired = None;
                            self.advancing_to = self
                                .upcoming
                                .filter(|next| self.entries.values().any(|id| id == next));
                            let _ = events.send_blocking(PlayerEvent::Ended { track_id });
                        }
                        Some("stop") => {
                            self.desired = None;
                            let _ = events.send_blocking(PlayerEvent::Stopped { track_id });
                        }
                        Some("error") => {
                            self.discard_upcoming();
                            self.stop_on_failure = true;
                            let message = if no_audio_output {
                                super::NO_AUDIO_OUTPUT
                            } else {
                                "YouTube could not provide this stream. Try another track or update yt-dlp."
                            };
                            let _ = events.send_blocking(PlayerEvent::Error {
                                track_id: Some(track_id),
                                message: message.into(),
                                lookup_failed: false,
                            });
                        }
                        _ => {}
                    }
                    self.current = None;
                    self.loaded = false;
                    self.reset_telemetry();
                } else if ended_current {
                    self.current = None;
                    self.loaded = false;
                    self.reset_telemetry();
                }
            }
            Some("property-change") => self.property_change_at(&value, events, now),
            _ => {}
        }
    }

    fn interrupted_at(&self, reason: Option<&str>) -> Option<f64> {
        if !self.loaded {
            return None;
        }
        let position = self.position.unwrap_or(self.start);
        // EOF can arrive before the latest seek's reply. Once mpv rejects it,
        // that request is gone and can no longer make an early EOF look normal.
        let pending_target = self
            .next_seek
            .or_else(|| self.seek.as_ref().map(|seek| seek.request))
            .map(|request| request.seconds);
        let resume = Some(pending_target.unwrap_or(position));
        let seek_target = pending_target.or(self.accepted_seek_target);
        let end_position = seek_target.map_or(position, |target| position.max(target));
        match reason {
            Some("error") => resume,
            // A live stream's link expires after about six hours, and mpv calls that and a
            // lost connection EOF. Only another lookup tells whether the stream is over.
            Some("eof") if self.plays_live() => resume,
            // libmpv also calls a truncated download EOF. Leave room for
            // duration rounding and a user's seek to the end of the track.
            Some("eof") if end_position + END_MARGIN_SECONDS < self.duration? => resume,
            _ => None,
        }
    }

    fn tagged_reply(
        &mut self,
        request_id: i64,
        value: &Value,
        events: &async_channel::Sender<PlayerEvent>,
    ) -> bool {
        match ReplyTag::split(request_id) {
            (ReplyTag::PREPARE, track_id) => {
                if self.upcoming == Some(track_id)
                    && let Some(entry) = value
                        .pointer("/data/playlist_entry_id")
                        .and_then(Value::as_u64)
                {
                    self.entries.insert(entry, track_id);
                }
            }
            (ReplyTag::LOADED_SEEKABLE, track_id) => {
                if self.loaded && self.current == Some(track_id) && self.desired == Some(track_id) {
                    self.seekable = value["error"] == "success"
                        && value["data"].as_bool().unwrap_or(false)
                        && !self.plays_live();
                    let _ = events.send_blocking(PlayerEvent::Seekable {
                        track_id,
                        seekable: self.seekable,
                    });
                }
            }
            (ReplyTag::LOADED_DURATION, track_id) => {
                if self.loaded
                    && self.current == Some(track_id)
                    && self.desired == Some(track_id)
                    && value["error"] == "success"
                    && !self.plays_live()
                    && let Some(seconds) =
                        value["data"].as_f64().filter(|seconds| seconds.is_finite())
                {
                    self.duration = Some(seconds);
                    let _ = events.send_blocking(PlayerEvent::Duration { track_id, seconds });
                }
            }
            (ReplyTag::OPENING_POSITION, revision) => {
                if let Some(seek) = self.seek.take_if(|seek| {
                    seek.request.revision == revision && seek.phase == SeekPhase::CheckStart
                }) {
                    if self.plays_live() {
                        Self::seek_finished(seek.request, Ok(self.start), events);
                    } else if let Some(seconds) = value["data"].as_f64().filter(|seconds| {
                        *seconds >= 0.
                            && (seconds - seek.request.seconds).abs() < POSITION_JUMP_SECONDS
                    }) {
                        self.position = Some(seconds);
                        self.accepted_seek_target = Some(seek.request.seconds);
                        Self::seek_finished(seek.request, Ok(seconds), events);
                    } else {
                        // The file could have opened before mpv applied the option.
                        // Use a regular seek unless a newer one is already queued.
                        self.next_seek.get_or_insert(seek.request);
                    }
                }
            }
            (ReplyTag::SEEKABLE, revision) => {
                if let Some(mut seek) = self.seek.take_if(|seek| {
                    seek.request.revision == revision && seek.phase == SeekPhase::Seekability
                }) {
                    if value["error"] == "success" && value["data"] == true {
                        seek.phase = SeekPhase::Command;
                        self.seek = Some(seek);
                    } else {
                        // mpv accepts a seek before demuxing it, and emits no completion if it cannot seek.
                        Self::seek_finished(
                            seek.request,
                            Err("This stream does not support seeking.".into()),
                            events,
                        );
                    }
                }
            }
            (ReplyTag::SEEK_POSITION, revision) => {
                if value["error"] != "success"
                    && let Some(seek) = self.seek.take_if(|seek| {
                        seek.request.revision == revision && seek.phase == SeekPhase::Position
                    })
                {
                    Self::seek_finished(
                        seek.request,
                        Err("mpv could not observe the seek position.".into()),
                        events,
                    );
                }
            }
            (ReplyTag::PAUSE, revision) => {
                if let Some(track_id) = self.loaded_track()
                    && matches!(
                        self.pause_sync,
                        PauseSync::AwaitingAck { revision: expected, .. } if expected == revision
                    )
                    && value["error"] == "success"
                    && let Some(paused) = value["data"].as_bool()
                {
                    self.pause_sync = PauseSync::Synced;
                    self.paused = paused;
                    if paused {
                        self.flush_position_for_pause(track_id, events);
                    } else {
                        self.last_position = None;
                    }
                    let _ = events.send_blocking(PlayerEvent::Paused { track_id, paused });
                }
            }
            _ => return false,
        }
        true
    }

    /// The reply to a load, tagged with its track ID, or a seek, tagged with
    /// its revision. Returns true when it was the seek's.
    fn numbered_reply(
        &mut self,
        id: u64,
        value: &Value,
        events: &async_channel::Sender<PlayerEvent>,
    ) -> bool {
        if let Some(mut seek) = self
            .seek
            .take_if(|seek| seek.request.revision == id && seek.phase == SeekPhase::Acceptance)
        {
            if value["error"] == "success" {
                self.accepted_seek_target = Some(seek.request.seconds);
                seek.phase = SeekPhase::Start;
                self.seek = Some(seek);
            } else {
                Self::seek_finished(
                    seek.request,
                    Err("mpv could not seek in this track.".into()),
                    events,
                );
            }
            return true;
        }
        if let Some(entry) = value
            .pointer("/data/playlist_entry_id")
            .and_then(Value::as_u64)
        {
            self.entries.insert(entry, id);
        } else if value["error"].as_str() != Some("success") && self.desired == Some(id) {
            self.discard_upcoming();
            self.stop_on_failure = true;
            let _ = events.send_blocking(PlayerEvent::Error {
                track_id: Some(id),
                message: "mpv could not load this track. Try another track or update yt-dlp."
                    .into(),
                lookup_failed: false,
            });
        }
        false
    }

    fn update_position(
        &mut self,
        track_id: u64,
        data: &Value,
        events: &async_channel::Sender<PlayerEvent>,
        now: Instant,
    ) {
        if self.seek.is_some() || self.next_seek.is_some() {
            return;
        }
        let Some(seconds) = data
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.)
        else {
            return;
        };
        let seconds = if self.plays_live() {
            // mpv can report 0 before it reads the broadcast's own clock.
            if !self.restarted || seconds == 0. {
                return;
            }
            let origin = *self.live_origin.get_or_insert(seconds);
            self.start + (seconds - origin).max(0.)
        } else {
            seconds
        };
        // mpv recalculates the duration of buffered audio at the new
        // speed. Ignore the resulting clock shift until playback moves
        // forward or a seek supplies a fresh position.
        let speed_changed = self.speed_change.is_some();
        if speed_changed {
            if self.paused || self.position.is_some_and(|at| seconds <= at) {
                return;
            }
            self.speed_change = None;
        }
        let prev_position = self.position.replace(seconds);
        // With separate streams, audio can advance past the last video packet.
        if self.video_recovery == VideoRecovery::Idle
            && let Some(end) = self.buffered
            && seconds > end + VIDEO_LAG_SECONDS
            && prev_position.is_some_and(|at| at <= end + VIDEO_LAG_SECONDS)
        {
            self.video_recovery = VideoRecovery::CheckAt(now);
        }
        let early = seconds < EARLY_TRACK_HIGH_RES_SECONDS;
        let jumped =
            prev_position.is_some_and(|prev| (seconds - prev).abs() >= POSITION_JUMP_SECONDS);
        let emit = match self.last_position {
            Some(last) if last.track_id == track_id => {
                if last.seconds == seconds {
                    false
                } else {
                    speed_changed
                        || (!last.advancing && seconds > last.seconds)
                        || seconds.floor() != last.seconds.floor()
                        || jumped
                        || self.cue.as_ref().is_some_and(|cue| !cue.contains(&seconds))
                        || (early
                            && now.saturating_duration_since(last.at) >= HIGH_RES_POSITION_INTERVAL)
                        || now.saturating_duration_since(last.at) >= LOW_RES_POSITION_INTERVAL
                }
            }
            _ => true,
        };
        if emit {
            let advancing = self.last_position.is_some_and(|last| {
                last.track_id == track_id && (last.advancing || seconds > last.seconds)
            });
            self.last_position = Some(EmittedPosition {
                track_id,
                seconds,
                at: now,
                advancing,
            });
            let _ = events.send_blocking(PlayerEvent::Position { track_id, seconds });
            if let Some(buffered) = self.buffered
                && self
                    .last_buffered
                    .is_none_or(|last| last.track_id != track_id || last.seconds != buffered)
            {
                self.last_buffered = Some(EmittedBuffered {
                    track_id,
                    seconds: buffered,
                    at: now,
                });
                let _ = events.send_blocking(PlayerEvent::Buffered {
                    track_id,
                    seconds: buffered,
                });
            }
        }
    }

    fn property_change_at(
        &mut self,
        value: &Value,
        events: &async_channel::Sender<PlayerEvent>,
        now: Instant,
    ) {
        if value["name"] == "time-pos"
            && value["id"].as_u64() == Some(self.position_observer.max(1))
            && let Some(seek) = self.seek.take_if(|seek| seek.phase == SeekPhase::Position)
        {
            // observe_property guarantees an initial notification, even for a no-op seek.
            let result = value["data"]
                .as_f64()
                .filter(|seconds| seconds.is_finite() && *seconds >= 0.)
                .ok_or_else(|| "mpv could not confirm the seek position.".into());
            if let Ok(seconds) = result {
                self.position = Some(seconds);
            }
            self.reset_telemetry();
            Self::seek_finished(seek.request, result, events);
            return;
        }
        #[cfg(test)]
        if value["name"] == "speed" {
            if let Some(speed) = value["data"]
                .as_f64()
                .and_then(|value| PlaybackSpeed::try_from(value).ok())
            {
                let _ = events.send_blocking(PlayerEvent::Speed(speed));
            }
            return;
        }
        #[cfg(target_os = "linux")]
        if self.sound_server.property_change(value) {
            return;
        }
        if value["name"] == "audio-device-list" {
            let _ = events.send_blocking(PlayerEvent::AudioDevices(audio_devices(&value["data"])));
            return;
        }
        #[cfg(target_os = "macos")]
        if value["name"] == "video-params" {
            let width = value["data"]["dw"]
                .as_i64()
                .or_else(|| value["data"]["w"].as_i64())
                .and_then(|value| i32::try_from(value).ok())
                .filter(|value| *value > 0);
            let height = value["data"]["dh"]
                .as_i64()
                .or_else(|| value["data"]["h"].as_i64())
                .and_then(|value| i32::try_from(value).ok())
                .filter(|value| *value > 0);
            let rotated = value["data"]["rotate"]
                .as_i64()
                .is_some_and(|deg| deg.rem_euclid(180) == 90);
            self.video_source_size = width
                .zip(height)
                .map(|(w, h)| if rotated { (h, w) } else { (w, h) });
            return;
        }
        if value["name"] == "seekable" && self.current.is_some() && self.current == self.desired {
            self.seekable = value["data"].as_bool().unwrap_or(false) && !self.plays_live();
        }
        if value["name"] == "paused-for-cache"
            && let Some(buffering) = value["data"].as_bool()
        {
            self.buffering = buffering;
        }
        if value["name"] == "pause"
            && self.current.is_some()
            && self.current == self.desired
            && let Some(paused) = value["data"].as_bool()
        {
            if self
                .pause_sync
                .target()
                .is_some_and(|target| target != paused)
            {
                return;
            }
            self.paused = paused;
        }
        let Some(track_id) = self
            .current
            .filter(|id| self.loaded && Some(*id) == self.desired)
        else {
            return;
        };
        match value["name"].as_str() {
            // mpv measures a live stream only as far as it has downloaded.
            Some("duration" | "demuxer-cache-time") if self.plays_live() => {}
            Some("time-pos") if value["id"].as_u64() == Some(self.position_observer.max(1)) => {
                self.update_position(track_id, &value["data"], events, now);
            }
            Some("demuxer-cache-time") => {
                let Some(seconds) = value["data"]
                    .as_f64()
                    .filter(|seconds| seconds.is_finite() && *seconds >= 0.)
                else {
                    return;
                };
                self.buffered = Some(seconds);
                let emit = match self.last_buffered {
                    Some(last) if last.track_id == track_id => {
                        if last.seconds == seconds {
                            false
                        } else if !self.paused
                            && self.last_position.is_some_and(|pos| {
                                pos.track_id == track_id
                                    && now.saturating_duration_since(pos.at)
                                        < BUFFERED_EMIT_INTERVAL
                            })
                        {
                            // While playing, the next 1 Hz Position event flushes the
                            // updated buffered edge in the same main-thread wakeup batch.
                            false
                        } else {
                            (seconds - last.seconds).abs() >= BUFFERED_JUMP_SECONDS
                                || now.saturating_duration_since(last.at) >= BUFFERED_EMIT_INTERVAL
                        }
                    }
                    _ => true,
                };
                if emit {
                    self.last_buffered = Some(EmittedBuffered {
                        track_id,
                        seconds,
                        at: now,
                    });
                    let _ = events.send_blocking(PlayerEvent::Buffered { track_id, seconds });
                }
            }
            Some("duration") => {
                if let Some(seconds) = value["data"].as_f64() {
                    self.duration = Some(seconds);
                    let _ = events.send_blocking(PlayerEvent::Duration { track_id, seconds });
                }
            }
            Some("seekable") => {
                let _ = events.send_blocking(PlayerEvent::Seekable {
                    track_id,
                    seekable: self.seekable,
                });
            }
            Some("pause") => {
                if let Some(paused) = value["data"].as_bool() {
                    if paused {
                        self.flush_position_for_pause(track_id, events);
                    } else {
                        self.last_position = None;
                    }
                    let _ = events.send_blocking(PlayerEvent::Paused { track_id, paused });
                }
            }
            Some("paused-for-cache") => {
                if let Some(buffering) = value["data"].as_bool() {
                    let _ = events.send_blocking(PlayerEvent::Buffering {
                        track_id,
                        buffering,
                    });
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::player::{
        AudioQuality, VideoQuality,
        stream::{ResolvedStream, StreamKey},
    };
    use std::time::SystemTime;

    struct Playback {
        state: PlaybackState,
        events: async_channel::Sender<PlayerEvent>,
        received: async_channel::Receiver<PlayerEvent>,
    }

    impl Playback {
        fn new(state: PlaybackState) -> Self {
            let (events, received) = async_channel::unbounded();
            Self {
                state,
                events,
                received,
            }
        }

        fn with_loaded_track(restarted: bool) -> Self {
            Self::new(PlaybackState {
                desired: Some(1),
                current: Some(1),
                loaded: true,
                restarted,
                ..Default::default()
            })
        }

        fn message(&mut self, message: Value) {
            self.state.message(message, &self.events);
        }

        fn reply(&mut self, tag: ReplyTag, serial: u64, data: impl Into<Value>) {
            let id = tag.id(serial).unwrap();
            let data = data.into();
            self.message(json!({"request_id": id, "error": "success", "data": data}));
        }

        fn start_file(&mut self, entry: u64) {
            self.message(json!({"event":"start-file","playlist_entry_id":entry}));
        }

        fn end_file(&mut self, entry: u64, reason: &str) {
            self.message(json!({"event":"end-file","playlist_entry_id":entry,"reason":reason}));
        }

        fn time_pos(&mut self, observer: u64, seconds: f64) {
            self.message(
                json!({"event":"property-change","id":observer,"name":"time-pos","data":seconds}),
            );
        }

        fn seek(&mut self, revision: u64, seconds: f64) {
            self.state
                .queue_seek(seek_request(revision, seconds), &self.events);
        }

        fn accepted_seek_command(
            &mut self,
            socket: &mut MpvConnection,
            mpv: &mut IpcStream,
        ) -> Value {
            self.state.write_seek(socket).unwrap();
            let check = socket_message(mpv);
            assert_eq!(check["command"], json!(["get_property", "seekable"]));
            self.message(json!({"request_id":check["request_id"],"error":"success","data":true}));
            self.state.write_seek(socket).unwrap();
            socket_message(mpv)
        }
    }

    #[test]
    fn report_missing_video_only_when_it_ends_before_buffered_audio() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut connection = MpvConnection::new(socket);
        let mut playback = Playback::with_loaded_track(true);
        let mut check = |playback: &mut Playback| {
            playback
                .state
                .request_video_cache(&mut connection, Instant::now() + Duration::from_secs(3))
                .unwrap();
            let command = socket_message(&mut mpv);
            assert_eq!(
                command["command"],
                json!(["get_property", "demuxer-cache-state"])
            );
            command["request_id"].clone()
        };
        let audio = json!({"type":"audio","cache-end":74.});
        playback.time_pos(1, 4.);
        playback.message(json!({"event":"property-change","name":"demuxer-cache-time","data":4.9}));
        playback.time_pos(1, 6.5);
        while let Ok(event) = playback.received.try_recv() {
            assert!(matches!(
                event,
                PlayerEvent::Position { .. } | PlayerEvent::Buffered { .. }
            ));
        }
        let id = check(&mut playback);
        playback.message(json!({"request_id":id, "error":"success", "data":{
            "eof":true, "ts-per-stream":[{"type":"video","cache-end":4.9},audio]
        }}));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::VideoStreamInterrupted { track_id: 1 })
        ));
        assert!(playback.received.is_empty());

        // A slow response and a check overtaken by the first picture are harmless.
        for (eof, picture) in [(false, false), (true, true), (true, false)] {
            let mut playback = Playback::with_loaded_track(true);
            playback.message(json!({"event":"seek"}));
            let id = check(&mut playback);
            if picture {
                playback.message(json!({"event":"video-reconfig"}));
            }
            playback.message(json!({"request_id":id, "error":"success", "data":{
                "eof":eof, "ts-per-stream":[audio]
            }}));
            if eof && !picture {
                assert!(matches!(
                    playback.received.try_recv(),
                    Ok(PlayerEvent::VideoStreamInterrupted { track_id: 1 })
                ));
            }
            assert!(playback.received.is_empty());
        }
    }

    #[test]
    fn a_premature_stream_end_reopens_the_song_where_the_listener_seeked() {
        for (target, interrupted) in [(170., true), (240., false)] {
            let mut playback = Playback::new(PlaybackState {
                desired: Some(1),
                entries: HashMap::from([(42, 1)]),
                ..PlaybackState::default()
            });
            for message in [
                json!({"event":"start-file", "playlist_entry_id":42}),
                json!({"event":"file-loaded"}),
                json!({"event":"property-change", "name":"duration", "data":240.}),
                json!({"event":"property-change", "name":"time-pos", "id":1, "data":60.}),
            ] {
                playback.message(message);
            }
            while playback.received.try_recv().is_ok() {}
            playback.seek(2, target);
            playback.end_file(42, "eof");
            assert!(matches!(
                playback.received.try_recv(),
                Ok(PlayerEvent::SeekFinished { result: Ok(seconds), .. }) if seconds == target
            ));
            match playback.received.try_recv().unwrap() {
                PlayerEvent::StreamInterrupted {
                    track_id: 1,
                    seconds,
                    no_audio_output: false,
                } if interrupted => {
                    assert_eq!(seconds, target);
                }
                PlayerEvent::Ended { track_id: 1 } if !interrupted => {}
                event => panic!("unexpected event at {target}s: {event:?}"),
            }
        }
    }

    #[test]
    fn a_missing_audio_output_is_not_blamed_on_the_stream() {
        let audio_output = "audio output initialization failed";
        for (loaded, file_error) in [
            (true, audio_output),
            (false, audio_output),
            (true, "loading failed"),
            (false, "loading failed"),
        ] {
            let mut playback = Playback::new(PlaybackState {
                desired: Some(1),
                entries: HashMap::from([(42, 1)]),
                ..PlaybackState::default()
            });
            playback.message(json!({"event":"start-file", "playlist_entry_id":42}));
            if loaded {
                for message in [
                    json!({"event":"file-loaded"}),
                    json!({"event":"property-change", "name":"duration", "data":240.}),
                    json!({"event":"property-change", "name":"time-pos", "id":1, "data":60.}),
                ] {
                    playback.message(message);
                }
            }
            while playback.received.try_recv().is_ok() {}
            playback.message(json!({
                "event":"end-file", "playlist_entry_id":42, "reason":"error", "file_error":file_error
            }));
            let no_audio_output = file_error == audio_output;
            match playback.received.try_recv().unwrap() {
                // Losing the output mid-song still reopens the song first, as a dropped stream does.
                PlayerEvent::StreamInterrupted {
                    track_id: 1,
                    seconds: 60.,
                    no_audio_output: lost,
                } if loaded => assert_eq!(lost, no_audio_output),
                // mpv's own failures, including its "could not provide this stream",
                // are never a failed lookup.
                PlayerEvent::Error {
                    track_id: Some(1),
                    message,
                    lookup_failed: false,
                } if !loaded => assert_eq!(
                    message == crate::player::NO_AUDIO_OUTPUT,
                    no_audio_output,
                    "{message}"
                ),
                event => panic!("unexpected event for {file_error}, loaded={loaded}: {event:?}"),
            }
        }
    }

    #[test]
    fn a_rejected_end_seek_preserves_early_eof_recovery() {
        for (seekable, newer_seek) in [(false, false), (true, false), (true, true)] {
            let (socket, mut mpv) = IpcStream::pair().unwrap();
            let mut socket = MpvConnection::new(socket);
            let mut playback = Playback::new(PlaybackState {
                desired: Some(1),
                entries: HashMap::from([(42, 1)]),
                ..Default::default()
            });
            for message in [
                json!({"event":"start-file", "playlist_entry_id":42}),
                json!({"event":"file-loaded"}),
                json!({"event":"playback-restart"}),
                json!({"event":"property-change", "name":"duration", "data":30.008}),
                json!({"event":"property-change", "name":"time-pos", "id":1, "data":7.4}),
            ] {
                playback.message(message);
            }
            while playback.received.try_recv().is_ok() {}

            playback.seek(2, 30.008);
            let rejection = if seekable {
                let command = playback.accepted_seek_command(&mut socket, &mut mpv);
                json!({"request_id":command["request_id"], "error":"error running command"})
            } else {
                playback.state.write_seek(&mut socket).unwrap();
                let check = socket_message(&mut mpv);
                json!({"request_id":check["request_id"], "error":"success", "data":false})
            };
            if newer_seek {
                playback.seek(3, 30.);
            }
            playback.message(rejection);
            assert!(matches!(
                playback.received.try_recv(),
                Ok(PlayerEvent::SeekFinished {
                    revision: 2,
                    result: Err(_),
                    ..
                })
            ));

            playback.end_file(42, "eof");
            if newer_seek {
                assert!(matches!(
                    playback.received.try_recv(),
                    Ok(PlayerEvent::SeekFinished {
                        revision: 3,
                        result: Ok(30.),
                        ..
                    })
                ));
            }
            let outcome = playback.received.try_recv().unwrap();
            match outcome {
                PlayerEvent::Ended { track_id: 1 } if newer_seek => {}
                PlayerEvent::StreamInterrupted {
                    track_id: 1,
                    seconds: 7.4,
                    no_audio_output: false,
                } if !newer_seek => {}
                event => panic!("unexpected EOF after rejection, seekable={seekable}: {event:?}"),
            }
        }
    }

    #[test]
    fn a_seek_to_the_end_finishes_the_track_even_when_mpv_lands_earlier() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        let mut socket = MpvConnection::new(socket);
        let mut playback = Playback::new(PlaybackState {
            desired: Some(1),
            entries: HashMap::from([(42, 1)]),
            ..PlaybackState::default()
        });
        for message in [
            json!({"event":"start-file", "playlist_entry_id":42}),
            json!({"event":"file-loaded"}),
            json!({"event":"playback-restart"}),
            json!({"event":"property-change", "name":"duration", "data":247.1}),
            json!({"event":"property-change", "name":"time-pos", "id":1, "data":242.}),
        ] {
            playback.message(message);
        }
        playback.seek(2, 247.1);
        // Seen with YouTube's WebM audio: mpv confirms the seek at the last
        // keyframe, seconds before the end, then reports end of file.
        let command = playback.accepted_seek_command(&mut socket, &mut mpv);
        for message in [
            json!({"request_id":command["request_id"], "error":"success"}),
            json!({"event":"seek"}),
            json!({"event":"playback-restart"}),
        ] {
            playback.message(message);
        }
        playback.state.write_seek(&mut socket).unwrap();
        socket_message(&mut mpv);
        let observer = socket_message(&mut mpv);
        playback.message(json!({"event":"property-change", "name":"time-pos", "id":observer["command"][1], "data":241.9}));
        playback.end_file(42, "eof");
        let events: Vec<_> = std::iter::from_fn(|| playback.received.try_recv().ok()).collect();
        assert!(
            matches!(
                events.as_slice(),
                [
                    ..,
                    PlayerEvent::SeekFinished {
                        result: Ok(241.9),
                        ..
                    },
                    PlayerEvent::Ended { track_id: 1 },
                ]
            ),
            "{events:?}"
        );
    }

    #[test]
    fn preparing_another_song_during_adoption_keeps_start_and_position_events() {
        // Next has adopted entry 11, but mpv has not delivered its start-file yet.
        let mut playback = Playback::new(PlaybackState {
            desired: Some(2),
            current: Some(1),
            entries: HashMap::from([(10, 1), (11, 2), (12, 3)]),
            ..Default::default()
        });
        // The app's next render immediately prepares the following queue entry.
        playback.state.discard_upcoming();
        playback.end_file(10, "stop");
        playback.start_file(11);
        playback.message(json!({"event":"file-loaded"}));
        playback.time_pos(1, 0.25);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Started { track_id: 2, .. })
        ));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Position {
                track_id: 2,
                seconds: 0.25
            })
        ));
        assert!(
            !playback.state.entries.contains_key(&12),
            "cancelled preparations must still be discarded"
        );
    }

    #[test]
    fn only_an_upcoming_bookmark_interrupts_gapless_playback() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut connection = MpvConnection::new(socket);
        let mut playback = Playback::with_loaded_track(true);
        let state = &mut playback.state;
        state.metadata_requested = true;
        state.upcoming = Some(2);
        state.upcoming_start = 97.;
        state.sync_loaded_file(&mut connection).unwrap();
        assert_eq!(
            socket_message(&mut mpv)["command"],
            json!(["set_property", "gapless-audio", "no"])
        );

        state.discard_upcoming();
        state.sync_loaded_file(&mut connection).unwrap();
        assert_eq!(
            socket_message(&mut mpv)["command"],
            json!(["set_property", "gapless-audio", "yes"])
        );
    }

    #[test]
    fn natural_prefetched_transition_reports_the_old_end_and_new_start_in_order() {
        let mut playback = Playback::new(PlaybackState {
            desired: Some(1),
            current: Some(1),
            loaded: true,
            upcoming: Some(2),
            entries: HashMap::from([(10, 1)]),
            ..Default::default()
        });
        playback.reply(ReplyTag::PREPARE, 2, json!({"playlist_entry_id":11}));
        playback.end_file(10, "eof");
        playback.start_file(11);
        playback.message(json!({"event":"file-loaded"}));
        assert!(matches!(
            playback.received.try_recv().unwrap(),
            PlayerEvent::Ended { track_id: 1 }
        ));
        assert!(matches!(
            playback.received.try_recv().unwrap(),
            PlayerEvent::Started { track_id: 2, .. }
        ));
        assert_eq!(playback.state.desired, Some(2));
        assert!(playback.state.loaded);
        // A replaced preparation cannot reinsert a removed playlist entry.
        playback.reply(ReplyTag::PREPARE, 3, json!({"playlist_entry_id":12}));
        assert!(!playback.state.entries.contains_key(&12));
    }

    #[test]
    fn synchronous_reads_use_the_remaining_deadline() {
        let (socket, _mpv) = IpcStream::pair().unwrap();
        let mut socket = MpvConnection::new(socket);
        socket
            .socket
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let start = Instant::now();
        let result = socket.read_message(start + Duration::from_millis(25));
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("stopped responding")
        );
        assert!(start.elapsed() < Duration::from_millis(250));
    }

    fn seek_request(revision: u64, seconds: f64) -> SeekRequest {
        SeekRequest {
            track_id: 1,
            revision,
            seconds,
        }
    }

    /// Reads one request as a fake mpv. A fake mpv thread returns its end of
    /// the socket instead of dropping it, so it hangs up only after the test
    /// joins it: macOS refuses to set a read timeout once the peer has hung
    /// up, even with replies still unread, while mpv itself never does.
    pub(crate) fn socket_message(socket: &mut IpcStream) -> Value {
        let mut line = Vec::new();
        loop {
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
        }
        serde_json::from_slice(&line).unwrap()
    }

    #[test]
    fn synchronous_requests_ignore_zero_and_previous_request_replies() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        let mut socket = MpvConnection::new(socket);
        socket
            .socket
            .set_read_timeout(Some(Duration::from_millis(80)))
            .unwrap();
        mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let worker = thread::spawn(move || {
            let first_id = socket_message(&mut mpv)["request_id"].clone();
            let replies = format!(
                "{}\n{}\n{}\n",
                json!({"request_id":0,"error":"success"}),
                json!({"request_id":first_id,"error":"property unavailable"}),
                json!({"request_id":first_id,"error":"success"}),
            );
            mpv.write_all(replies.as_bytes()).unwrap();
            let second_id = socket_message(&mut mpv)["request_id"].clone();
            writeln!(
                mpv,
                "{}",
                json!({"request_id":second_id,"error":"property unavailable"})
            )
            .unwrap();
            (first_id, second_id, mpv)
        });
        let first = socket.request(json!(["set_property", "vid", "auto"]), |_| {});
        let second = socket.request(json!(["set_property", "vid", "no"]), |_| {});
        let (first_id, second_id, _mpv) = worker.join().unwrap();
        for result in [first, second] {
            assert_eq!(
                result.unwrap_err().to_string(),
                "mpv could not update playback credentials"
            );
        }
        assert!(first_id.as_i64().unwrap() < 0);
        assert!(second_id.as_i64().unwrap() < 0);
        assert_ne!(first_id, second_id);
    }

    #[test]
    fn buffered_seek_completion_is_delivered_while_mpv_is_silent() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        let mut socket = MpvConnection::new(socket);
        socket
            .socket
            .set_read_timeout(Some(Duration::from_millis(80)))
            .unwrap();
        mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let worker = thread::spawn(move || {
            let command = socket_message(&mut mpv);
            let replies = format!(
                "{}\n{}\n",
                json!({"request_id":command["request_id"],"error":"success"}),
                json!({"event":"property-change","id":7,"name":"time-pos","data":20.}),
            );
            mpv.write_all(replies.as_bytes()).unwrap();
            mpv
        });
        let mut playback = Playback::new(PlaybackState {
            desired: Some(1),
            current: Some(1),
            loaded: true,
            position_observer: 7,
            seek: Some(ActiveSeek {
                request: seek_request(2, 20.),
                phase: SeekPhase::Position,
            }),
            ..Default::default()
        });
        socket
            .request(json!(["set_property", "vid", "auto"]), |value| {
                playback.message(value)
            })
            .unwrap();
        let _mpv = worker.join().unwrap();
        assert!(socket.has_message());
        assert!(playback.received.try_recv().is_err());

        playback
            .state
            .read_messages(&mut socket, &playback.events)
            .unwrap();
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::SeekFinished {
                track_id: 1,
                revision: 2,
                result: Ok(20.),
            })
        ));
    }

    #[test]
    fn seek_waits_for_restart_then_confirms_position_with_a_fresh_observer() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        let mut socket = MpvConnection::new(socket);
        mpv.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut playback = Playback::with_loaded_track(false);
        playback.seek(2, 10.);
        playback.seek(3, 20.);
        playback.state.write_seek(&mut socket).unwrap();
        assert!(
            playback.state.seek.is_none(),
            "initial loading restart is a separate boundary"
        );
        playback.message(json!({"event":"playback-restart"}));
        assert_eq!(
            playback.accepted_seek_command(&mut socket, &mut mpv),
            json!({"command":["seek",20.,"absolute"],"request_id":3})
        );
        playback.message(json!({"request_id":3,"error":"success"}));
        playback.message(json!({"event":"playback-restart"}));
        assert!(matches!(
            playback.state.seek.as_ref().map(|seek| &seek.phase),
            Some(SeekPhase::Start)
        ));
        playback.message(json!({"event":"seek"}));
        playback.time_pos(1, 1.);
        playback.message(json!({"event":"playback-restart"}));
        assert!(playback.received.try_recv().is_err());
        playback.state.write_seek(&mut socket).unwrap();
        assert_eq!(
            socket_message(&mut mpv)["command"],
            json!(["unobserve_property", 1])
        );
        assert_eq!(
            socket_message(&mut mpv),
            json!({"command":["observe_property",7,"time-pos"],"request_id":ReplyTag::SEEK_POSITION.id(3).unwrap()})
        );
        playback.reply(ReplyTag::SEEK_POSITION, 2, 10.);
        assert!(playback.received.try_recv().is_err());
        playback.time_pos(7, 19.999);
        assert!(
            matches!(playback.received.try_recv(), Ok(PlayerEvent::SeekFinished { track_id:1, revision:3, result:Ok(seconds) }) if seconds == 19.999)
        );
        playback.reply(ReplyTag::SEEK_POSITION, 3, Value::Null);
        assert!(
            playback.received.try_recv().is_err(),
            "the initial sample can precede registration acknowledgment"
        );
        playback.time_pos(1, 1.);
        assert!(playback.received.try_recv().is_err());
        playback.time_pos(7, 20.1);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Position {
                track_id: 1,
                seconds: 20.1
            })
        ));
    }

    #[test]
    fn seeking_while_a_stream_opens_checks_the_start_before_seeking_again() {
        for (landed, newer) in [(30.01, false), (0., false), (0., true)] {
            let (socket, mut mpv) = IpcStream::pair().unwrap();
            mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let mut socket = MpvConnection::new(socket);
            let mut playback = Playback::new(PlaybackState {
                desired: Some(1),
                entries: HashMap::from([(10, 1)]),
                ..Default::default()
            });
            playback.seek(2, 10.);
            playback.start_file(10);
            playback.seek(3, 30.);
            playback.state.write_seek(&mut socket).unwrap();
            assert_eq!(
                socket_message(&mut mpv)["command"],
                json!(["set_property", "file-local-options/start", "30"])
            );
            playback.message(json!({"event":"file-loaded"}));
            assert!(playback.state.should_resync_opening_seek());
            assert!(matches!(
                playback.received.try_recv(),
                Ok(PlayerEvent::Started { .. })
            ));
            playback.message(json!({"event":"playback-restart"}));
            playback.state.write_seek(&mut socket).unwrap();
            let check = socket_message(&mut mpv);
            assert_eq!(check["command"], json!(["get_property", "time-pos"]));
            if newer {
                playback.seek(4, 40.);
            }
            playback
                .message(json!({"request_id":check["request_id"],"error":"success","data":landed}));
            if landed == 0. {
                let seek = playback.accepted_seek_command(&mut socket, &mut mpv);
                let target = if newer { 40. } else { 30. };
                assert_eq!(seek["command"], json!(["seek", target, "absolute"]));
            } else {
                assert!(
                    matches!(playback.received.try_recv(), Ok(PlayerEvent::SeekFinished {
                    revision: 3, result: Ok(seconds), ..
                }) if seconds == landed)
                );
            }
        }
    }

    #[test]
    fn seeking_back_during_buffering_does_not_wait_for_the_abandoned_position() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut socket = MpvConnection::new(socket);
        let mut playback = Playback::with_loaded_track(true);
        playback.state.buffered = Some(12.);
        playback.seek(2, 300.);
        playback.accepted_seek_command(&mut socket, &mut mpv);
        playback.message(json!({"request_id":2,"error":"success"}));
        playback.message(json!({"event":"seek"}));

        // The network never supplies the first target. Only the last input matters.
        playback.seek(3, 90.);
        playback.state.write_seek(&mut socket).unwrap();
        playback.seek(4, 3.);
        playback.state.write_seek(&mut socket).unwrap();
        assert_eq!(
            socket_message(&mut mpv),
            json!({"command":["seek",3.,"absolute"],"request_id":4})
        );
        playback.message(json!({"request_id":4,"error":"success"}));
        playback.message(json!({"event":"playback-restart"}));
        playback.time_pos(1, 300.);
        assert!(playback.received.try_recv().is_err());
        playback.message(json!({"event":"seek"}));
        playback.message(json!({"event":"playback-restart"}));
        playback.state.write_seek(&mut socket).unwrap();
        socket_message(&mut mpv);
        let observer = socket_message(&mut mpv)["command"][1].as_u64().unwrap();
        playback.time_pos(observer, 3.);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::SeekFinished {
                revision: 4,
                result: Ok(3.),
                ..
            })
        ));
    }

    #[test]
    fn rapid_seeks_coalesce_behind_one_in_flight_seek_and_no_op_is_acknowledged() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        let mut socket = MpvConnection::new(socket);
        let mut playback = Playback::with_loaded_track(true);
        playback.seek(2, 10.);
        assert_eq!(
            playback.accepted_seek_command(&mut socket, &mut mpv)["request_id"],
            2
        );
        playback.seek(3, 20.);
        playback.seek(4, 10.);
        playback.state.write_seek(&mut socket).unwrap();
        assert_eq!(playback.state.seek.as_ref().unwrap().request.revision, 2);
        assert_eq!(playback.state.next_seek.unwrap().revision, 4);
        for value in [
            json!({"request_id":2,"error":"success"}),
            json!({"event":"seek"}),
            json!({"event":"playback-restart"}),
        ] {
            playback.message(value);
        }
        playback.state.write_seek(&mut socket).unwrap();
        for _ in 0..2 {
            socket_message(&mut mpv);
        }
        playback.reply(ReplyTag::SEEK_POSITION, 2, Value::Null);
        assert!(
            playback.received.try_recv().is_err(),
            "registration alone does not confirm a position"
        );
        playback.time_pos(7, 10.);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::SeekFinished {
                revision: 2,
                result: Ok(10.),
                ..
            })
        ));
        assert_eq!(
            playback.accepted_seek_command(&mut socket, &mut mpv),
            json!({"command":["seek",10.,"absolute"],"request_id":4})
        );
        for value in [
            json!({"request_id":4,"error":"success"}),
            json!({"event":"seek"}),
            json!({"event":"playback-restart"}),
        ] {
            playback.message(value);
        }
        playback.state.write_seek(&mut socket).unwrap();
        for _ in 0..2 {
            socket_message(&mut mpv);
        }
        playback.time_pos(13, 10.);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::SeekFinished {
                revision: 4,
                result: Ok(10.),
                ..
            })
        ));
        assert!(playback.state.seek.is_none() && playback.state.next_seek.is_none());
    }

    #[test]
    fn seek_errors_end_of_file_and_invalidation_do_not_leave_pending_work() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        let mut socket = MpvConnection::new(socket);
        let mut playback = Playback::new(PlaybackState {
            desired: Some(1),
            current: Some(1),
            loaded: true,
            restarted: true,
            entries: HashMap::from([(10, 1)]),
            ..Default::default()
        });
        playback.seek(2, 10.);
        playback.accepted_seek_command(&mut socket, &mut mpv);
        playback.message(json!({"request_id":2,"error":"INVENTED_PRIVATE_DIAGNOSTIC"}));
        assert!(
            matches!(playback.received.try_recv(),Ok(PlayerEvent::SeekFinished{revision:2,result:Err(message),..}) if !message.contains("INVENTED_PRIVATE_DIAGNOSTIC"))
        );
        playback.seek(3, 10.);
        playback.accepted_seek_command(&mut socket, &mut mpv);
        playback.seek(4, 20.);
        playback.end_file(10, "eof");
        for (revision, target) in [(3, 10.), (4, 20.)] {
            assert!(
                matches!(playback.received.try_recv(),Ok(PlayerEvent::SeekFinished{revision:id,result:Ok(seconds),..}) if id == revision && seconds == target)
            );
        }
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Ended { track_id: 1 })
        ));
        assert!(
            playback.state.seek.is_none()
                && playback.state.next_seek.is_none()
                && !playback.state.restarted
                && playback.state.current.is_none()
        );

        playback.state.set_desired(Some(1));
        playback.state.current = Some(1);
        playback.state.loaded = true;
        playback.state.restarted = true;
        playback.seek(5, 10.);
        playback.accepted_seek_command(&mut socket, &mut mpv);
        playback.state.invalidate_seeks();
        playback.state.desired = Some(6);
        playback.message(json!({"request_id":5,"error":"error"}));
        playback.reply(ReplyTag::SEEK_POSITION, 5, 10.);
        assert!(playback.received.try_recv().is_err());
        assert!(playback.state.seek.is_none() && playback.state.next_seek.is_none());
        playback.seek(7, 10.);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::SeekFinished {
                revision: 7,
                result: Err(_),
                ..
            })
        ));
    }

    #[test]
    fn seek_observer_registration_and_unavailable_initial_sample_fail_explicitly() {
        for response in [
            json!({"request_id":ReplyTag::SEEK_POSITION.id(2).unwrap(),"error":"INVENTED_PRIVATE_DIAGNOSTIC"}),
            json!({"event":"property-change","id":7,"name":"time-pos","data":null}),
            json!({"event":"property-change","id":7,"name":"time-pos","data":-1.}),
        ] {
            let mut playback = Playback::new(PlaybackState {
                desired: Some(1),
                current: Some(1),
                loaded: true,
                restarted: true,
                position_observer: 7,
                seek: Some(ActiveSeek {
                    request: seek_request(2, 10.),
                    phase: SeekPhase::Position,
                }),
                ..Default::default()
            });
            playback.message(response);
            assert!(
                matches!(playback.received.try_recv(),Ok(PlayerEvent::SeekFinished{revision:2,result:Err(message),..}) if !message.contains("INVENTED_PRIVATE_DIAGNOSTIC"))
            );
            assert!(playback.state.seek.is_none());
            playback.time_pos(7, 10.);
            assert!(!matches!(
                playback.received.try_recv(),
                Ok(PlayerEvent::SeekFinished { .. })
            ));
        }
    }

    #[test]
    fn unseekable_or_unknown_streams_fail_before_seeking_and_cancelled_checks_are_ignored() {
        for response in [
            json!({"error":"success","data":false}),
            json!({"error":"property unavailable"}),
        ] {
            let (socket, mut mpv) = IpcStream::pair().unwrap();
            let mut socket = MpvConnection::new(socket);
            let mut playback = Playback::with_loaded_track(true);
            playback.seek(2, 10.);
            playback.state.write_seek(&mut socket).unwrap();
            assert_eq!(
                socket_message(&mut mpv)["command"],
                json!(["get_property", "seekable"])
            );
            let mut response = response;
            response["request_id"] = json!(ReplyTag::SEEKABLE.id(2).unwrap());
            playback.message(response);
            assert!(matches!(
                playback.received.try_recv(),
                Ok(PlayerEvent::SeekFinished {
                    revision: 2,
                    result: Err(_),
                    ..
                })
            ));
            assert!(playback.state.seek.is_none());
        }
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        let mut socket = MpvConnection::new(socket);
        let mut playback = Playback::with_loaded_track(true);
        playback.seek(2, 10.);
        playback.state.write_seek(&mut socket).unwrap();
        socket_message(&mut mpv);
        playback.state.invalidate_seeks();
        playback.state.desired = Some(3);
        playback.reply(ReplyTag::SEEKABLE, 2, true);
        assert!(playback.state.seek.is_none() && playback.state.next_seek.is_none());
        assert!(playback.received.try_recv().is_err());
    }

    #[test]
    fn started_preserves_pause_intent_across_loading_notifications() {
        for (requested, observed, override_pause, expected) in [
            (false, Some(true), None, false),
            (true, Some(false), None, true),
            (true, Some(true), None, true),
            (true, None, None, true),
            (true, Some(true), Some(false), false),
        ] {
            let mut playback = Playback::new(PlaybackState {
                current: Some(1),
                desired: Some(1),
                paused: override_pause.unwrap_or(requested),
                pause_sync: PauseSync::AfterLoad {
                    target: override_pause.unwrap_or(requested),
                },
                ..Default::default()
            });
            if let Some(paused) = observed {
                playback.message(json!({"event":"property-change","name":"pause","data":paused}));
            }
            assert!(playback.received.try_recv().is_err());
            playback.message(json!({"event":"file-loaded"}));
            assert!(matches!(
                playback.received.try_recv(),
                Ok(PlayerEvent::Started { track_id: 1, paused, .. }) if paused == expected
            ));
        }
    }

    #[test]
    fn pending_pause_survives_stale_events_until_the_latest_write_is_confirmed() {
        let mut playback = Playback::new(PlaybackState {
            current: Some(1),
            desired: Some(1),
            paused: true,
            pause_sync: PauseSync::AfterLoad { target: true },
            pause_revision: 1,
            ..Default::default()
        });
        playback.message(json!({"event":"property-change","name":"pause","data":false}));
        assert!(playback.state.paused);
        assert!(playback.received.try_recv().is_err());
        playback.message(json!({"event":"property-change","name":"pause","data":true}));
        playback.reply(ReplyTag::PAUSE, 1, true);
        assert_eq!(
            playback.state.pause_sync,
            PauseSync::AfterLoad { target: true }
        );
        playback.message(json!({"event":"file-loaded"}));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Started { paused: true, .. })
        ));

        // The worker reapplies the target after per-file options, even for a no-op.
        playback.state.pause_revision = 2;
        playback.state.pause_sync = PauseSync::AwaitingAck {
            target: true,
            revision: 2,
        };
        playback.message(json!({"event":"property-change","name":"pause","data":false}));
        playback.reply(ReplyTag::PAUSE, 1, true);
        assert!(playback.received.try_recv().is_err());
        assert_eq!(
            playback.state.pause_sync,
            PauseSync::AwaitingAck {
                target: true,
                revision: 2,
            }
        );
        playback.reply(ReplyTag::PAUSE, 2, true);
        assert_eq!(playback.state.pause_sync, PauseSync::Synced);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Paused { paused: true, .. })
        ));

        // A newer opposite request supersedes both old replies and observations.
        playback.state.pause_revision = 3;
        playback.state.pause_sync = PauseSync::AwaitingAck {
            target: false,
            revision: 3,
        };
        playback.state.paused = false;
        playback.reply(ReplyTag::PAUSE, 2, true);
        playback.message(json!({"event":"property-change","name":"pause","data":true}));
        assert!(playback.received.try_recv().is_err());
        assert!(!playback.state.paused);
        playback.reply(ReplyTag::PAUSE, 3, false);
        assert_eq!(playback.state.pause_sync, PauseSync::Synced);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Paused { paused: false, .. })
        ));

        // Once acknowledged, ordinary external media controls remain authoritative.
        playback.message(json!({"event":"property-change","name":"pause","data":true}));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Paused { paused: true, .. })
        ));

        // An external pause can win between the set and its confirmation query.
        playback.state.pause_revision = 4;
        playback.state.pause_sync = PauseSync::AwaitingAck {
            target: true,
            revision: 4,
        };
        playback.reply(ReplyTag::PAUSE, 4, false);
        assert_eq!(playback.state.pause_sync, PauseSync::Synced);
        assert!(!playback.state.paused);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Paused { paused: false, .. })
        ));
    }

    #[test]
    fn changing_speed_does_not_rewind_playback_or_move_a_paused_song() {
        let mut playback = Playback::with_loaded_track(true);
        let (client, _mpv) = IpcStream::pair().unwrap();
        let mut connection = MpvConnection::new(client);
        let mut change = |playback: &mut Playback, rate, reported| {
            playback
                .state
                .set_speed(PlaybackSpeed::try_from(rate).unwrap(), &mut connection)
                .unwrap();
            playback.time_pos(1, reported);
        };

        playback.time_pos(1, 60.01);
        playback.time_pos(1, 60.06);
        change(&mut playback, 2., 59.82);
        playback.time_pos(1, 60.06);
        // The desktop needs the new clock even within the same second.
        playback.time_pos(1, 60.10);
        playback.time_pos(1, 60.12);
        playback.message(json!({"event":"property-change","name":"pause","data":true}));
        change(&mut playback, 0.5, 60.32);
        change(&mut playback, 2., 59.67);
        playback.message(json!({"event":"property-change","name":"pause","data":false}));
        playback.time_pos(1, 59.86);
        playback.time_pos(1, 60.15);

        let positions: Vec<_> = std::iter::from_fn(|| playback.received.try_recv().ok())
            .filter_map(|event| match event {
                PlayerEvent::Position { seconds, .. } => Some(seconds),
                _ => None,
            })
            .collect();
        assert_eq!(positions, [60.01, 60.06, 60.10, 60.12, 60.15]);
    }

    #[test]
    fn resuming_after_speed_changes_refills_from_the_pause_unless_the_user_sought() {
        for seek in [false, true] {
            let mut playback = Playback::with_loaded_track(true);
            playback.state.seekable = true;
            playback.state.paused = true;
            playback.time_pos(1, 12.25);
            let (client, mut mpv) = IpcStream::pair().unwrap();
            mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let mut connection = MpvConnection::new(client);
            for rate in [0.5, 2.] {
                let speed = PlaybackSpeed::try_from(rate).unwrap();
                playback.state.set_speed(speed, &mut connection).unwrap();
                assert_eq!(
                    socket_message(&mut mpv)["command"],
                    json!(["set_property", "speed", rate])
                );
                playback.time_pos(1, 12.55);
            }
            if seek {
                playback.seek(2, 50.);
            }
            playback.state.set_paused(false, &mut connection).unwrap();
            if !seek {
                assert_eq!(
                    socket_message(&mut mpv)["command"],
                    json!(["seek", 12.25, "absolute+exact"])
                );
            }
            assert_eq!(
                socket_message(&mut mpv)["command"],
                json!(["set_property", "pause", false])
            );
        }
    }

    #[test]
    fn playback_speed_is_validated_before_it_can_reach_mpv() {
        assert_eq!(f64::from(PlaybackSpeed::default()), 1.);
        for invalid in [f64::NAN, f64::INFINITY, -1., 0., 0.24, 2.01] {
            assert!(PlaybackSpeed::try_from(invalid).is_err());
        }
        assert!(serde_json::from_value::<PlaybackSpeed>(json!(0.1)).is_err());
        let speed = serde_json::from_value::<PlaybackSpeed>(json!(1.5)).unwrap();
        assert_eq!(serde_json::to_value(speed).unwrap(), json!(1.5));
        let mut playback = Playback::new(PlaybackState::default());
        playback.message(json!({"event":"property-change","name":"speed","data":1.5}));
        assert!(
            matches!(playback.received.try_recv(), Ok(PlayerEvent::Speed(value)) if value == speed)
        );
        playback.message(json!({"event":"property-change","name":"speed","data":0}));
        assert!(playback.received.try_recv().is_err());
    }

    #[test]
    fn outputs_are_listed_once_from_the_audio_system_mpv_prefers() {
        let mut playback = Playback::new(PlaybackState::default());
        playback.message(
            json!({"event":"property-change","name":"audio-device-list","data":[
                {"name":"auto","description":"Autoselect device"},
                {"name":"pipewire","description":"Default (pipewire)"},
                {"name":"pipewire/usb","description":"Headset"},
                {"name":"pipewire/hdmi","description":""},
                {"name":"pulse/usb","description":"Headset"},
                {"name":"alsa/sysdefault:CARD=PCH","description":"HDA Intel PCH"},
            ]}),
        );
        let Ok(PlayerEvent::AudioDevices(devices)) = playback.received.try_recv() else {
            panic!("missing outputs")
        };
        let devices: Vec<_> = devices
            .iter()
            .map(|device| (&*device.name, &*device.description))
            .collect();
        assert_eq!(
            devices,
            [
                ("pipewire/usb", "Headset"),
                ("pipewire/hdmi", "pipewire/hdmi")
            ]
        );
    }

    #[test]
    fn subprocess_diagnostics_cannot_enter_playback_errors() {
        let mut playback = Playback::new(PlaybackState {
            desired: Some(1),
            ..Default::default()
        });
        playback.message(json!({"request_id":1,"error":"success","data":{"playlist_entry_id":10}}));
        playback.message(json!({"event":"log-message","prefix":"ytdl_hook","text":"Cookie: SAPISID=INVENTED_SECRET"}));
        playback.end_file(10, "error");
        match playback.received.try_recv().unwrap() {
            PlayerEvent::Error { message, .. } => assert!(!message.contains("INVENTED_SECRET")),
            event => panic!("unexpected event: {event:?}"),
        }
        playback.message(json!({"request_id":1,"error":"INVENTED_SECRET"}));
        match playback.received.try_recv().unwrap() {
            PlayerEvent::Error { message, .. } => assert!(!message.contains("INVENTED_SECRET")),
            event => panic!("unexpected event: {event:?}"),
        }
    }

    #[test]
    fn external_stop_reports_the_current_load_without_finishing_or_stopping_a_replacement() {
        for (desired, current, loaded) in [
            (Some(1), Some(1), true),
            (Some(2), Some(2), true),
            (Some(2), Some(1), false),
            (None, Some(1), false),
        ] {
            let mut playback = Playback::new(PlaybackState {
                desired,
                current,
                entries: HashMap::from([(10, 1)]),
                loaded,
                restarted: loaded,
                ..Default::default()
            });
            playback.end_file(10, "stop");
            if desired == Some(1) {
                assert!(matches!(
                    playback.received.try_recv(),
                    Ok(PlayerEvent::Stopped { track_id: 1 })
                ));
                assert!(
                    !playback.state.loaded
                        && !playback.state.restarted
                        && playback.state.current.is_none()
                );
                assert_eq!(playback.state.desired, None);
            } else if current == Some(2) {
                assert!(playback.state.loaded);
                assert_eq!(playback.state.current, Some(2));
                assert_eq!(playback.state.desired, Some(2));
            } else {
                assert!(!playback.state.loaded && playback.state.current.is_none());
                assert_eq!(playback.state.desired, desired);
            }
            assert!(playback.received.try_recv().is_err());
            if current != Some(2) {
                playback.time_pos(1, 30.);
                assert!(playback.received.try_recv().is_err());
            }
        }
    }

    #[test]
    fn seekability_is_published_for_the_loaded_track_and_resets_for_replacement() {
        let mut playback = Playback::new(PlaybackState {
            desired: Some(1),
            entries: HashMap::from([(10, 1), (11, 2)]),
            ..Default::default()
        });
        playback.start_file(10);
        playback.message(json!({"event":"property-change","id":0,"name":"seekable","data":true}));
        assert!(playback.received.try_recv().is_err());
        playback.message(json!({"event":"file-loaded"}));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Started { track_id: 1, .. })
        ));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Seekable {
                track_id: 1,
                seekable: true
            })
        ));
        playback.message(json!({"event":"property-change","id":0,"name":"seekable","data":false}));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Seekable {
                track_id: 1,
                seekable: false
            })
        ));
        playback.state.desired = Some(2);
        playback.state.loaded = false;
        playback.start_file(11);
        assert!(!playback.state.seekable);
        playback.message(json!({"event":"file-loaded"}));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Started { track_id: 2, .. })
        ));
        assert!(playback.received.try_recv().is_err());
        playback.reply(ReplyTag::LOADED_SEEKABLE, 1, true);
        assert!(playback.received.try_recv().is_err());
        playback.reply(ReplyTag::LOADED_SEEKABLE, 2, true);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Seekable {
                track_id: 2,
                seekable: true
            })
        ));
    }

    #[test]
    fn captions_load_with_their_video_only_once_shown() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        let mut socket = MpvConnection::new(socket);
        mpv.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let captions = "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=en&fmt=vtt";
        let stream = ResolvedStream {
            key: StreamKey {
                url: "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                quality: AudioQuality::Normal,
                video: Some(VideoQuality::P720),
            },
            url: "https://rr1.googlevideo.com/video".into(),
            gain_db: 0.,
            expires: SystemTime::now() + Duration::from_secs(60),
            available: None,
            live_audio: None,
            captions: crate::player::native::ResolvedCaptions::single(captions),
        };
        let mut playback = Playback::new(PlaybackState {
            desired: Some(2),
            entries: HashMap::from([(5, 2)]),
            ..Default::default()
        });
        playback.state.remember_stream(2, &stream);
        socket.pending =
            b"{\"event\":\"start-file\",\"playlist_entry_id\":5}\n{\"event\":\"file-loaded\"}\n"
                .to_vec();
        playback
            .state
            .read_messages(&mut socket, &playback.events)
            .unwrap();
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Started {
                track_id: 2,
                captions: true,
                ..
            })
        ));
        // Every command written so far; the read times out once they run out.
        let mut commands = || {
            let (mut bytes, mut chunk) = (Vec::new(), [0; 4096]);
            while let Ok(count @ 1..) = mpv.read(&mut chunk) {
                bytes.extend_from_slice(&chunk[..count]);
            }
            bytes
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .map(|line| serde_json::from_slice::<Value>(line).unwrap()["command"].clone())
                .collect::<Vec<_>>()
        };
        let sent = commands();
        // Captions are off: nothing is fetched, only hidden.
        assert!(
            !sent.iter().any(|command| command[0] == "sub-add"),
            "{sent:?}"
        );
        assert_eq!(
            sent.last(),
            Some(&json!(["set_property", "sub-visibility", false]))
        );

        playback.state.captions_enabled = true;
        playback.state.apply_captions(&mut socket).unwrap();
        playback.state.captions_enabled = false;
        playback.state.apply_captions(&mut socket).unwrap();
        playback.state.captions_enabled = true;
        playback.state.apply_captions(&mut socket).unwrap();
        assert_eq!(
            commands(),
            [
                json!(["sub-add", captions, "select"]),
                json!(["set_property", "sub-visibility", true]),
                json!(["set_property", "sub-visibility", false]),
                json!(["set_property", "sub-visibility", true]),
            ]
        );
    }

    #[test]
    fn switching_caption_language_replaces_loaded_subtitle_without_reloading_video() {
        let en = "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=en&fmt=vtt";
        let ja = "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=ja&fmt=vtt";
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut connection = MpvConnection::new(socket);
        let mut playback = Playback::with_loaded_track(true);
        playback.state.metadata_requested = true;
        playback.state.captions.insert(
            1,
            crate::player::native::ResolvedCaptions {
                tracks: vec![
                    crate::player::native::ResolvedCaption {
                        track: crate::player::CaptionTrack {
                            language: "en".into(),
                            label: "English".into(),
                            auto: false,
                        },
                        url: en.into(),
                    },
                    crate::player::native::ResolvedCaption {
                        track: crate::player::CaptionTrack {
                            language: "ja".into(),
                            label: "Japanese".into(),
                            auto: false,
                        },
                        url: ja.into(),
                    },
                ],
                default_index: Some(0),
            },
        );
        let mut drain = || {
            let (mut bytes, mut chunk) = (Vec::new(), [0; 4096]);
            while let Ok(count @ 1..) = mpv.read(&mut chunk) {
                bytes.extend_from_slice(&chunk[..count]);
            }
            bytes
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .map(|line| serde_json::from_slice::<Value>(line).unwrap()["command"].clone())
                .collect::<Vec<_>>()
        };

        // 1. Start downloading English; switch to Japanese BEFORE English finishes.
        // No premature sub-remove or concurrent sub-add may be sent while English is in flight.
        playback.state.captions_enabled = true;
        playback.state.apply_captions(&mut connection).unwrap();
        let first_req = playback.state.caption_request.as_ref().unwrap().0;
        playback.state.caption_language = Some(crate::player::CaptionPreference {
            language: "ja".into(),
            auto: false,
        });
        playback.state.apply_captions(&mut connection).unwrap();
        assert_eq!(
            drain(),
            [
                json!(["sub-add", en, "select"]),
                json!(["set_property", "sub-visibility", true]),
                json!(["set_property", "sub-visibility", true]),
            ]
        );

        // 2. Once English completes, read_messages removes it and fetches Japanese cleanly.
        connection.pending =
            format!("{{\"request_id\":{first_req},\"error\":\"success\"}}\n").into_bytes();
        playback
            .state
            .read_messages(&mut connection, &playback.events)
            .unwrap();
        let second_req = playback.state.caption_request.as_ref().unwrap().0;
        assert_ne!(first_req, second_req);
        assert_eq!(
            drain(),
            [
                json!(["sub-remove"]),
                json!(["sub-add", ja, "select"]),
                json!(["set_property", "sub-visibility", true]),
            ]
        );

        // 3. Once Japanese completes, caption_loaded settles on Japanese and toggling CC reuses it.
        connection.pending =
            format!("{{\"request_id\":{second_req},\"error\":\"success\"}}\n").into_bytes();
        playback
            .state
            .read_messages(&mut connection, &playback.events)
            .unwrap();
        assert_eq!(playback.state.caption_loaded.as_deref(), Some(ja));
        assert!(playback.state.caption_request.is_none());
        playback.state.captions_enabled = false;
        playback.state.apply_captions(&mut connection).unwrap();
        playback.state.captions_enabled = true;
        playback.state.apply_captions(&mut connection).unwrap();
        assert_eq!(
            drain(),
            [
                json!(["set_property", "sub-visibility", false]),
                json!(["set_property", "sub-visibility", true]),
            ]
        );
    }

    #[test]
    fn a_failed_caption_download_can_retry_without_reloading_the_video() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut connection = MpvConnection::new(socket);
        let mut playback = Playback::with_loaded_track(true);
        playback.state.captions.insert(
            1,
            crate::player::native::ResolvedCaptions::single("captions.vtt"),
        );
        playback.state.captions_enabled = true;
        playback.state.apply_captions(&mut connection).unwrap();
        let download = socket_message(&mut mpv);
        assert_eq!(download["async"], true);
        let id = download["request_id"].as_i64().unwrap();
        assert_eq!(socket_message(&mut mpv)["command"][1], "sub-visibility");

        let failure = json!({"request_id": id, "error": "error running command"});
        playback.message(failure.clone());
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::CaptionsFailed { track_id: 1 })
        ));
        playback.state.apply_captions(&mut connection).unwrap();
        let retry = socket_message(&mut mpv);
        assert_eq!(
            retry["command"],
            json!(["sub-add", "captions.vtt", "select"])
        );
        assert_ne!(retry["request_id"], id);
        playback.message(failure);
        assert!(playback.received.try_recv().is_err());
    }

    #[test]
    fn a_live_stream_counts_from_where_it_joined_and_reconnects_when_it_stops() {
        let mut playback = Playback::new(PlaybackState {
            desired: Some(2),
            entries: HashMap::from([(5, 2)]),
            // It played for 40 seconds before this link.
            start: 40.,
            live: HashSet::from([2]),
            ..Default::default()
        });
        let property = |name: &str, data: Value| json!({"event":"property-change","id":1,"name":name,"data":data});
        playback.message(json!({"event":"start-file","playlist_entry_id":5}));
        playback.message(property("seekable", json!(true)));
        playback.message(json!({"event":"file-loaded"}));
        playback.message(property("time-pos", json!(0.)));
        playback.message(json!({"event":"playback-restart"}));
        playback.message(property("time-pos", json!(0.)));
        playback.message(property("duration", json!(3599.9)));
        playback.message(property("time-pos", json!(3585.)));
        playback.message(property("time-pos", json!(3587.5)));
        playback.message(json!({"event":"end-file","playlist_entry_id":5,"reason":"eof"}));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Started { live: true, .. })
        ));
        for expected in [40., 42.5] {
            assert!(matches!(
                playback.received.try_recv(),
                Ok(PlayerEvent::Position { seconds, .. }) if seconds == expected
            ));
        }
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::StreamInterrupted { seconds: 42.5, .. })
        ));
    }

    #[test]
    fn adopting_a_loaded_stream_refreshes_duration_and_seekability() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        let mut socket = MpvConnection::new(socket);
        mpv.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        // mpv finished loading before the UI adopted this occurrence. Its first
        // duration/seekability notifications belonged to the old UI track.
        let mut playback = Playback::new(PlaybackState {
            current: Some(2),
            desired: Some(2),
            loaded: true,
            ..Default::default()
        });
        socket.pending = b"{\"event\":\"playback-restart\"}\n".to_vec();
        playback
            .state
            .read_messages(&mut socket, &playback.events)
            .unwrap();
        for (property, data) in [("seekable", json!(true)), ("duration", json!(281.521))] {
            let command = socket_message(&mut mpv);
            assert_eq!(command["command"], json!(["get_property", property]));
            playback
                .message(json!({"request_id":command["request_id"],"error":"success","data":data}));
        }
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Seekable {
                track_id: 2,
                seekable: true
            })
        ));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Duration {
                track_id: 2,
                seconds: 281.521
            })
        ));
        playback.state.desired = Some(3);
        playback.reply(ReplyTag::LOADED_DURATION, 2, 281.521);
        assert!(
            playback.received.is_empty(),
            "late duration must not overwrite a replacement track"
        );
    }

    #[test]
    fn replacing_track_does_not_finish_the_new_track() {
        for reason in ["eof", "error", "stop"] {
            let mut playback = Playback::new(PlaybackState {
                desired: Some(2),
                ..Default::default()
            });
            playback
                .message(json!({"request_id":1,"error":"success","data":{"playlist_entry_id":10}}));
            playback
                .message(json!({"request_id":2,"error":"success","data":{"playlist_entry_id":11}}));
            playback.start_file(11);
            playback.message(json!({"event":"file-loaded"}));
            assert!(matches!(
                playback.received.try_recv(),
                Ok(PlayerEvent::Started {
                    track_id: 2,
                    paused: false,
                    ..
                })
            ));
            playback.end_file(10, reason);
            playback.message(json!({"request_id":1,"error":"load failed"}));
            assert!(playback.received.try_recv().is_err());
            assert!(playback.state.loaded);
            playback.end_file(11, "eof");
            assert!(matches!(
                playback.received.try_recv(),
                Ok(PlayerEvent::Ended { track_id: 2 })
            ));
        }
    }

    #[test]
    fn reloading_a_prepared_occurrence_ignores_its_old_stop() {
        let mut playback = Playback::new(PlaybackState {
            current: Some(1),
            desired: Some(2),
            entries: HashMap::from([(8, 2)]),
            ..Default::default()
        });
        playback.state.replace_entry(2);

        playback.start_file(8);
        playback.end_file(8, "stop");
        assert!(playback.received.is_empty());

        playback.message(json!({"request_id":2,"error":"success","data":{"playlist_entry_id":9}}));
        playback.start_file(9);
        playback.message(json!({"event":"file-loaded"}));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Started { track_id: 2, .. })
        ));
    }

    #[test]
    fn position_and_buffered_ticks_throttle_steady_playback_and_flush_on_transitions() {
        let mut playback = Playback::with_loaded_track(true);
        let start = Instant::now();
        let time_pos_at = |playback: &mut Playback, seconds: f64, elapsed_ms: u64| {
            playback.state.message_at(
                json!({"event":"property-change","id":1,"name":"time-pos","data":seconds}),
                &playback.events,
                start + Duration::from_millis(elapsed_ms),
            );
        };
        let buffered_at = |playback: &mut Playback, seconds: f64, elapsed_ms: u64| {
            playback.state.message_at(
                json!({"event":"property-change","id":6,"name":"demuxer-cache-time","data":seconds}),
                &playback.events,
                start + Duration::from_millis(elapsed_ms),
            );
        };

        // First sample and first advancing sample both emit immediately so
        // play-to-audio latency and desktop clock startup stay unthrottled.
        time_pos_at(&mut playback, 0., 0);
        time_pos_at(&mut playback, 0.05, 50);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Position {
                track_id: 1,
                seconds
            }) if seconds == 0.
        ));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Position {
                track_id: 1,
                seconds
            }) if seconds == 0.05
        ));

        // 10 seconds of steady 20 Hz time-pos ticks (200 raw events) throttle
        // to <= 6/sec while always emitting whole-second crossings.
        let mut whole_seconds_seen = std::collections::HashSet::new();
        let mut emitted_positions = 0usize;
        for step in 2..=200 {
            let ms = step * 50;
            let seconds = ms as f64 / 1000.;
            time_pos_at(&mut playback, seconds, ms);
        }
        while let Ok(event) = playback.received.try_recv() {
            if let PlayerEvent::Position {
                track_id: 1,
                seconds,
            } = event
            {
                emitted_positions += 1;
                whole_seconds_seen.insert(seconds.floor() as u64);
            }
        }
        assert!(
            emitted_positions <= 60,
            "expected <= 60 throttled Position events across 200 raw ticks, got {emitted_positions}"
        );
        for second in 1..=10 {
            assert!(
                whole_seconds_seen.contains(&second),
                "whole-second crossing {second}s must always emit"
            );
        }

        // Duplicate values are suppressed even after the throttle interval.
        time_pos_at(&mut playback, 10., 10_500);
        assert!(playback.received.try_recv().is_err());

        // Jumps >= 0.5s emit immediately even inside the 200ms window.
        time_pos_at(&mut playback, 15., 10_520);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Position {
                track_id: 1,
                seconds
            }) if seconds == 15.
        ));

        // A suppressed tick still updates internal position and flushes on pause.
        time_pos_at(&mut playback, 15.05, 10_570);
        assert!(playback.received.try_recv().is_err());
        assert_eq!(playback.state.position, Some(15.05));
        playback.state.message_at(
            json!({"event":"property-change","name":"pause","data":true}),
            &playback.events,
            start + Duration::from_millis(10_580),
        );
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Position {
                track_id: 1,
                seconds
            }) if seconds == 15.05
        ));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Paused {
                track_id: 1,
                paused: true
            })
        ));

        // Resume clears the throttle so the next tick emits immediately.
        playback.state.message_at(
            json!({"event":"property-change","name":"pause","data":false}),
            &playback.events,
            start + Duration::from_millis(10_600),
        );
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Paused {
                track_id: 1,
                paused: false
            })
        ));
        time_pos_at(&mut playback, 15.08, 10_620);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Position {
                track_id: 1,
                seconds
            }) if seconds == 15.08
        ));

        // Buffered ticks throttle small updates to every 500ms, but jump >= 1.0s emits immediately.
        let mut emitted_buffered = 0usize;
        for step in 0..40 {
            buffered_at(&mut playback, 20. + step as f64 * 0.2, 11_000 + step * 100);
        }
        while let Ok(PlayerEvent::Buffered { track_id: 1, .. }) = playback.received.try_recv() {
            emitted_buffered += 1;
        }
        assert!(
            emitted_buffered <= 10,
            "expected <= 10 Buffered events across 40 raw ticks, got {emitted_buffered}"
        );
        buffered_at(&mut playback, 35., 15_020);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Buffered {
                track_id: 1,
                seconds
            }) if seconds == 35.
        ));
    }

    #[test]
    fn buffered_playback_samples_exact_seconds_and_resumes_precise_updates_for_lyrics() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut connection = MpvConnection::new(socket);
        let mut playback = Playback::with_loaded_track(true);
        let mut sync = |playback: &mut Playback, tick| {
            playback
                .state
                .sync_position_clock(&mut connection, tick)
                .unwrap()
        };
        playback.message(json!({"event":"property-change","name":"demuxer-cache-time","data":30.}));
        playback.time_pos(1, 4.1);
        playback.time_pos(1, 4.2);
        sync(&mut playback, true);
        assert_eq!(
            socket_message(&mut mpv)["command"],
            json!(["unobserve_property", 1])
        );
        let sample = socket_message(&mut mpv);
        assert_eq!(sample["command"], json!(["get_property", "time-pos"]));
        while playback.received.try_recv().is_ok() {}
        playback.time_pos(1, 4.9);
        playback.message(json!({"request_id":sample["request_id"],"error":"success","data":5.03}));
        assert!(matches!(playback.received.try_recv(),
            Ok(PlayerEvent::Position { track_id:1, seconds }) if seconds == 5.03
        ));

        sync(&mut playback, true);
        let late = socket_message(&mut mpv);
        playback.state.cue = Some(5.0..6.5);
        sync(&mut playback, false);
        let restored = socket_message(&mut mpv);
        let observer = restored["command"][1].as_u64().unwrap();
        assert_eq!(
            restored["command"],
            json!(["observe_property", observer, "time-pos"])
        );
        playback.time_pos(observer, 6.82);
        playback.message(json!({"request_id":late["request_id"],"error":"success","data":6.02}));
        assert!(matches!(playback.received.try_recv(),
            Ok(PlayerEvent::Position { track_id:1, seconds }) if seconds == 6.82
        ));
        assert!(playback.received.is_empty());
    }

    #[test]
    fn low_res_mode_emits_positions_at_1hz_and_coalesces_buffered_ticks() {
        let mut playback = Playback::with_loaded_track(true);
        let start = Instant::now();
        let time_pos_at = |playback: &mut Playback, seconds: f64, elapsed_ms: u64| {
            playback.state.message_at(
                json!({"event":"property-change","id":1,"name":"time-pos","data":seconds}),
                &playback.events,
                start + Duration::from_millis(elapsed_ms),
            );
        };
        let buffered_at = |playback: &mut Playback, seconds: f64, elapsed_ms: u64| {
            playback.state.message_at(
                json!({"event":"property-change","id":6,"name":"demuxer-cache-time","data":seconds}),
                &playback.events,
                start + Duration::from_millis(elapsed_ms),
            );
        };

        // Prime past EARLY_TRACK_HIGH_RES_SECONDS (3.5s).
        time_pos_at(&mut playback, 10., 0);
        time_pos_at(&mut playback, 10.05, 50);
        buffered_at(&mut playback, 30., 50);
        while playback.received.try_recv().is_ok() {}

        // 10 seconds of steady 20 Hz time-pos + 2 Hz demuxer-cache-time ticks in default low-res mode.
        let mut positions = 0usize;
        let mut standalone_buffered = 0usize;
        let mut coalesced_buffered = 0usize;
        for step in 2..=200 {
            let ms = step * 50;
            let seconds = 10. + ms as f64 / 1000.;
            if step % 10 == 5 {
                buffered_at(&mut playback, 30. + step as f64 * 0.1, ms);
                while let Ok(PlayerEvent::Buffered { .. }) = playback.received.try_recv() {
                    standalone_buffered += 1;
                }
            }
            time_pos_at(&mut playback, seconds, ms);
            while let Ok(event) = playback.received.try_recv() {
                match event {
                    PlayerEvent::Position { .. } => positions += 1,
                    PlayerEvent::Buffered { .. } => coalesced_buffered += 1,
                    other => panic!("unexpected event: {other:?}"),
                }
            }
        }
        assert_eq!(positions, 10, "low-res steady playback must emit at 1 Hz");
        assert_eq!(
            standalone_buffered, 0,
            "buffered ticks during active playback must coalesce with Position"
        );
        assert_eq!(
            coalesced_buffered, 10,
            "each 1 Hz Position tick flushes the latest buffered value in the same batch"
        );

        // A short cue can start and end between the usual 200 ms samples.
        playback.state.cue = Some(20.0..20.1);
        time_pos_at(&mut playback, 20.05, 10_050);
        assert!(playback.received.is_empty());
        time_pos_at(&mut playback, 20.1, 10_100);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Position { seconds: 20.1, .. })
        ));
        playback.state.cue = Some(20.1..20.25);
        time_pos_at(&mut playback, 20.25, 10_250);
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Position { seconds: 20.25, .. })
        ));
        playback.state.cue = Some(20.25..23.0);
        time_pos_at(&mut playback, 20.65, 10_650);
        assert!(playback.received.is_empty(), "no change within the cue");

        // Paused playback still emits Buffered at 1 Hz without Position ticks.
        playback.state.cue = None;
        playback.state.paused = true;
        let mut paused_buffered = 0usize;
        for step in 1..=25 {
            let ms = 16_000 + step * 200;
            buffered_at(&mut playback, 60. + step as f64 * 0.2, ms);
            while let Ok(PlayerEvent::Buffered { .. }) = playback.received.try_recv() {
                paused_buffered += 1;
            }
        }
        assert!(
            (4..=6).contains(&paused_buffered),
            "expected ~5 paused Buffered events over 5s (1 Hz), got {paused_buffered}"
        );
    }

    #[test]
    fn file_loaded_during_synchronous_request_completes_post_load_sync() {
        let (socket, mut mpv) = IpcStream::pair().unwrap();
        let mut connection = MpvConnection::new(socket);
        mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let captions = "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=en&fmt=vtt";
        let mut playback = Playback::new(PlaybackState {
            desired: Some(1),
            entries: HashMap::from([(10, 1)]),
            paused: true,
            pause_sync: PauseSync::AfterLoad { target: true },
            captions: HashMap::from([(
                1,
                crate::player::native::ResolvedCaptions::single(captions),
            )]),
            captions_enabled: true,
            ..Default::default()
        });
        playback.start_file(10);

        // Keep `mpv` on the worker thread for every read: exiting a thread on Windows cancels
        // any pending overlapped `ReadFile` that thread started on the named pipe.
        let (synced_tx, synced_rx) = std::sync::mpsc::channel();
        let (again_tx, again_rx) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let request = socket_message(&mut mpv);
            assert_eq!(request["command"], json!(["set_property", "vid", "auto"]));
            // file-loaded arrives before the synchronous request's reply, then mpv goes silent.
            let messages = format!(
                "{}\n{}\n",
                json!({"event": "file-loaded"}),
                json!({"request_id": request["request_id"], "error": "success", "data": null}),
            );
            mpv.write_all(messages.as_bytes()).unwrap();
            synced_rx.recv().unwrap();
            mpv.set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            let mut drain_commands = || {
                let (mut bytes, mut chunk) = (Vec::new(), [0; 4096]);
                while let Ok(count @ 1..) = mpv.read(&mut chunk) {
                    bytes.extend_from_slice(&chunk[..count]);
                }
                bytes
                    .split(|byte| *byte == b'\n')
                    .filter(|line| !line.is_empty())
                    .map(|line| serde_json::from_slice::<Value>(line).unwrap())
                    .collect::<Vec<_>>()
            };
            let first = drain_commands();
            again_rx.recv().unwrap();
            let second = drain_commands();
            (first, second, mpv)
        });
        connection
            .request(json!(["set_property", "vid", "auto"]), |value| {
                playback.message(value);
            })
            .unwrap();
        assert!(!connection.has_message());
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Started {
                track_id: 1,
                paused: true,
                captions: true,
                live: false,
            })
        ));

        // Unconditional sync step sends seekable, duration, pause ack, and captions.
        playback.state.sync_loaded_file(&mut connection).unwrap();
        assert_eq!(
            playback.state.pause_sync,
            PauseSync::AwaitingAck {
                target: true,
                revision: 1,
            }
        );
        synced_tx.send(()).unwrap();

        // Subsequent sync iterations are idempotent and send nothing.
        playback.state.sync_loaded_file(&mut connection).unwrap();
        again_tx.send(()).unwrap();

        let (sent, repeated, _mpv) = worker.join().unwrap();
        // mpv echoes an integer. These requests are all outstanding at once,
        // even though the track and the pause revision are both 1.
        let id = |index: usize| sent[index]["request_id"].as_i64().unwrap();
        assert_eq!(
            sent,
            [
                json!({"command": ["get_property", "seekable"], "request_id": id(0)}),
                json!({"command": ["get_property", "duration"], "request_id": id(1)}),
                json!({"command": ["set_property", "pause", true]}),
                json!({"command": ["get_property", "pause"], "request_id": id(3)}),
                json!({"command": ["sub-add", captions, "select"], "async": true, "request_id": playback.state.caption_request.as_ref().unwrap().0}),
                json!({"command": ["set_property", "sub-visibility", true]}),
            ]
        );
        assert!(repeated.is_empty());
        for (index, data) in [(3, json!(true)), (1, json!(72.)), (0, json!(false))] {
            playback.message(json!({"request_id": id(index), "error": "success", "data": data}));
        }
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Paused {
                track_id: 1,
                paused: true
            })
        ));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Duration {
                track_id: 1,
                seconds: 72.
            })
        ));
        assert!(matches!(
            playback.received.try_recv(),
            Ok(PlayerEvent::Seekable {
                track_id: 1,
                seekable: false
            })
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn tracks_video_source_size_across_rotation_and_track_changes() {
        let mut playback = Playback::with_loaded_track(true);
        playback.message(json!({
            "event": "property-change",
            "id": 8,
            "name": "video-params",
            "data": { "w": 1920, "h": 1080, "dw": 1920, "dh": 1080, "rotate": 0 }
        }));
        assert_eq!(playback.state.video_source_size, Some((1920, 1080)));

        playback.message(json!({
            "event": "property-change",
            "id": 8,
            "name": "video-params",
            "data": { "w": 1920, "h": 1080, "dw": 1920, "dh": 1080, "rotate": 90 }
        }));
        assert_eq!(playback.state.video_source_size, Some((1080, 1920)));

        playback.message(json!({ "event": "start-file", "playlist_entry_id": 2 }));
        assert_eq!(playback.state.video_source_size, None);

        playback.message(json!({
            "event": "property-change",
            "id": 8,
            "name": "video-params",
            "data": { "w": 1280, "h": 720 }
        }));
        assert_eq!(playback.state.video_source_size, Some((1280, 720)));

        playback.message(json!({ "event": "end-file", "reason": "stop" }));
        assert_eq!(playback.state.video_source_size, None);
    }

    #[test]
    fn desired_error_or_interruption_clears_upcoming_and_stops_mpv_synchronously() {
        for (reason, loaded) in [("error", false), ("error", true), ("eof", true)] {
            let (socket, mut mpv) = IpcStream::pair().unwrap();
            let mut connection = MpvConnection::new(socket);
            mpv.set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            let mut playback = Playback::new(PlaybackState {
                desired: Some(1),
                current: Some(1),
                upcoming: Some(2),
                upcoming_start: 15.,
                loaded,
                duration: loaded.then_some(240.),
                position: loaded.then_some(30.),
                entries: HashMap::from([(10, 1), (11, 2)]),
                ..Default::default()
            });

            // Simulate mpv delivering Track 1's failure immediately followed by
            // Track 2's queued start-file + file-loaded in the same socket read.
            connection.pending = format!(
                "{}\n{}\n{}\n",
                json!({"event": "end-file", "playlist_entry_id": 10, "reason": reason}),
                json!({"event": "start-file", "playlist_entry_id": 11}),
                json!({"event": "file-loaded"}),
            )
            .into_bytes();

            assert!(
                playback
                    .state
                    .read_messages(&mut connection, &playback.events)
                    .unwrap()
            );
            assert!(playback.state.upcoming.is_none());
            assert!(!playback.state.entries.contains_key(&11));
            assert_eq!(playback.state.desired, Some(1));
            assert_eq!(playback.state.current, None);

            let mut commands = Vec::new();
            let (mut bytes, mut chunk) = (Vec::new(), [0; 4096]);
            while let Ok(count @ 1..) = mpv.read(&mut chunk) {
                bytes.extend_from_slice(&chunk[..count]);
            }
            for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                commands.push(serde_json::from_slice::<Value>(line).unwrap()["command"].clone());
            }
            assert_eq!(
                commands,
                vec![json!(["playlist-clear"]), json!(["stop"])],
                "reason={reason}, loaded={loaded}"
            );

            let events: Vec<_> = std::iter::from_fn(|| playback.received.try_recv().ok()).collect();
            assert_eq!(
                events.len(),
                1,
                "Track 2 must never emit Started: {events:?}"
            );
            if loaded {
                assert!(matches!(
                    events[0],
                    PlayerEvent::StreamInterrupted {
                        track_id: 1,
                        seconds,
                        ..
                    } if seconds == 30.
                ));
            } else {
                assert!(matches!(
                    events[0],
                    PlayerEvent::Error {
                        track_id: Some(1),
                        ..
                    }
                ));
            }
        }
    }

    #[test]
    fn interrupted_at_falls_back_to_initial_start_before_first_time_pos() {
        for (start, reason, expected) in [
            (42.5, "error", Some(42.5)),
            (42.5, "eof", Some(42.5)),
            (0., "eof", Some(0.)),
            (238., "eof", None),
        ] {
            let mut playback = Playback::new(PlaybackState {
                desired: Some(1),
                start,
                entries: HashMap::from([(10, 1)]),
                ..Default::default()
            });
            playback.start_file(10);
            playback.message(json!({"event": "file-loaded"}));
            playback.message(
                json!({"request_id": ReplyTag::LOADED_DURATION.id(1).unwrap(), "error": "success", "data": 240.}),
            );
            assert!(playback.state.position.is_none());
            while playback.received.try_recv().is_ok() {}

            playback.end_file(10, reason);
            match (expected, playback.received.try_recv().unwrap()) {
                (
                    Some(expected_seconds),
                    PlayerEvent::StreamInterrupted {
                        track_id: 1,
                        seconds,
                        no_audio_output: false,
                    },
                ) => assert_eq!(seconds, expected_seconds),
                (None, PlayerEvent::Ended { track_id: 1 }) => {}
                (exp, event) => panic!("start={start} reason={reason} expected={exp:?}: {event:?}"),
            }
        }
    }

    #[test]
    fn resync_opening_seek_guards_active_seek_restarted_and_null_time_pos() {
        // Only the file's opening seek needs a resync when enabling video.
        let mut playback = Playback::with_loaded_track(false);
        assert!(playback.state.should_resync_opening_seek());
        playback.message(json!({"event": "playback-restart"}));
        assert!(!playback.state.should_resync_opening_seek());

        // Active user seek resets restarted=false on the "seek" event, but must still suppress resync.
        playback.state.seek = Some(ActiveSeek {
            request: seek_request(2, 50.),
            phase: SeekPhase::Start,
        });
        playback.message(json!({"event": "seek"}));
        assert!(!playback.state.restarted);
        assert!(!playback.state.should_resync_opening_seek());

        // 2. resync_opening_seek ignores null / non-finite / negative time-pos and seeks on valid f64.
        for (time_pos, should_seek) in [
            (Value::Null, false),
            (json!("unavailable"), false),
            (json!(-1.), false),
            (json!(12.5), true),
        ] {
            let (client, mut mpv) = IpcStream::pair().unwrap();
            let mut connection = MpvConnection::new(client);
            mpv.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let worker = thread::spawn(move || {
                let seeking = socket_message(&mut mpv);
                assert_eq!(seeking["command"], json!(["get_property", "seeking"]));
                writeln!(
                    mpv,
                    "{}",
                    json!({"request_id": seeking["request_id"], "error": "success", "data": true})
                )
                .unwrap();
                let pos = socket_message(&mut mpv);
                assert_eq!(pos["command"], json!(["get_property", "time-pos"]));
                writeln!(
                    mpv,
                    "{}",
                    json!({"request_id": pos["request_id"], "error": "success", "data": time_pos})
                )
                .unwrap();
                mpv.set_read_timeout(Some(Duration::from_millis(50)))
                    .unwrap();
                let mut sent = Vec::new();
                let (mut bytes, mut chunk) = (Vec::new(), [0; 1024]);
                while let Ok(count @ 1..) = mpv.read(&mut chunk) {
                    bytes.extend_from_slice(&chunk[..count]);
                }
                for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                    sent.push(serde_json::from_slice::<Value>(line).unwrap()["command"].clone());
                }
                (sent, mpv)
            });
            connection.resync_opening_seek(|_| {}).unwrap();
            let (sent, _mpv) = worker.join().unwrap();
            let expected = should_seek.then(|| json!(["seek", 12.5, "absolute+exact"]));
            assert_eq!(sent, expected.as_slice());
        }
    }

    #[test]
    fn buffering_state_is_tracked_across_file_load_and_cleared_on_next_track() {
        let mut playback = Playback::new(PlaybackState {
            desired: Some(1),
            upcoming: Some(2),
            entries: HashMap::from([(10, 1), (11, 2)]),
            ..Default::default()
        });
        playback.start_file(11);
        playback.message(json!({"event":"property-change","name":"paused-for-cache","data":true}));
        assert!(playback.state.buffering);
        playback.message(json!({"event":"file-loaded"}));
        let mut events = Vec::new();
        while let Ok(event) = playback.received.try_recv() {
            events.push(event);
        }
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PlayerEvent::Started { track_id: 2, .. }))
        );
        assert!(events.iter().any(|e| matches!(
            e,
            PlayerEvent::Buffering {
                track_id: 2,
                buffering: true
            }
        )));
        playback.end_file(11, "eof");
        assert!(!playback.state.buffering);
    }
}
