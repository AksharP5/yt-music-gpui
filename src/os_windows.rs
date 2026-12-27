//! Windows versions of the primitives in os.rs, with the same interface.

use anyhow::{Context, Result};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, ErrorKind, Read, Write},
    ops::{Deref, DerefMut},
    os::windows::{
        ffi::OsStrExt,
        io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command},
    ptr::{null, null_mut},
    sync::{
        Arc,
        mpsc::{self, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, FALSE,
        GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, INVALID_HANDLE_VALUE, RECT, TRUE, WAIT_FAILED,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_TYPE_UNKNOWN, GetFileType, OPEN_EXISTING, ReadFile,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
    },
    System::{
        Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetConsoleWindow, GetStdHandle, STD_ERROR_HANDLE,
            STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
        },
        ErrorReporting::{WER_FAULT_REPORTING_FLAG_NOHEAP, WerSetFlags},
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CreateEventW, CreateMutexW, INFINITE, ResetEvent, SetEvent,
            WaitForMultipleObjects, WaitForSingleObject,
        },
    },
    UI::{
        HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
        WindowsAndMessaging::{
            FindWindowExW, GetPropW, GetWindowPlacement, HWND_TOPMOST, IsIconic, MB_ICONERROR,
            MB_OK, MessageBoxW, RemovePropW, SW_RESTORE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SetForegroundWindow, SetPropW, SetWindowPlacement, SetWindowPos, ShowWindow,
            WINDOWPLACEMENT, WS_OVERLAPPEDWINDOW,
        },
    },
};

/// Windows Error Reporting must not copy credentials from the heap into a
/// crash report. Reports still carry stacks; nothing here keeps account data
/// on a stack for long.
pub fn disable_core_dumps() -> io::Result<()> {
    let result = unsafe { WerSetFlags(WER_FAULT_REPORTING_FLAG_NOHEAP) };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    Ok(())
}

/// The app is built without a console, so a launch from Start or Explorer opens no
/// console window beside it. Launched from a terminal, it joins that terminal's
/// console, so `--help`, `--version`, errors and Ctrl+C work as before.
///
/// Joining a console points every standard handle at it, so `--version > file` in
/// cmd would write nothing. Streams the shell redirected stay where they were.
pub fn attach_parent_console() {
    let streams = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
        .map(|stream| (stream, unsafe { GetStdHandle(stream) }));
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == FALSE {
        return;
    }
    for (stream, handle) in streams.into_iter().filter(|&(_, handle)| usable(handle)) {
        unsafe { SetStdHandle(stream, handle) };
    }
}

fn usable(handle: HANDLE) -> bool {
    !handle.is_null()
        && handle != INVALID_HANDLE_VALUE
        && unsafe { GetFileType(handle) } != FILE_TYPE_UNKNOWN
}

/// Launched from Start or Explorer, the app has no console or redirected stderr, so
/// an error that stops it before its window opens would leave nothing on screen.
/// Show it in a dialog only then; terminal and piped runs already read stderr.
pub fn show_startup_error(message: &str) {
    if !unsafe { GetConsoleWindow() }.is_null() || usable(unsafe { GetStdHandle(STD_ERROR_HANDLE) })
    {
        return;
    }
    let message = wide(OsStr::new(message));
    unsafe {
        MessageBoxW(
            null_mut(),
            message.as_ptr(),
            windows_sys::w!("YouTube Music"),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// The running executable, which the app's own files are found from. Windows gives
/// the path the app was started by, which is a link when an older WinGet installed it.
pub fn app_exe() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    if exe.is_symlink() {
        dunce::canonicalize(exe)
    } else {
        Ok(exe)
    }
}

/// Windows names an unpackaged app in the media flyout from a Start menu shortcut to its
/// exe; without one the flyout says "Unknown app". The portable archive has no installer
/// to make it, so the app keeps one pointing at itself, and repoints it when the exe moves.
pub fn keep_start_menu_shortcut() {
    thread::spawn(|| {
        if let Err(error) = start_menu_shortcut() {
            eprintln!("Could not update the Start menu shortcut: {error:#}");
        }
    });
}

fn start_menu_shortcut() -> Result<()> {
    use windows::Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
        UI::Shell::{FOLDERID_Programs, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
    };

    let exe = app_exe().context("Could not find the app's executable")?;
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .context("Could not initialize COM")?;
    let result = (|| {
        let programs = unsafe { SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None) }
            .context("Could not find the Start menu")?;
        let directory = PathBuf::from(String::from_utf16_lossy(unsafe { programs.as_wide() }));
        unsafe { CoTaskMemFree(Some(programs.0.cast())) };
        point_shortcut(&directory, &exe)
    })();
    unsafe { CoUninitialize() };
    result.map(|_| ())
}

/// Windows uses the filename as the display name. A separate folder lets the browser
/// and the native player both keep a shortcut named YouTube Music.
fn point_shortcut(programs: &Path, target: &Path) -> Result<bool> {
    use windows::{
        Win32::{
            System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ},
            UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink},
        },
        core::{HSTRING, Interface},
    };

    const NAME: &str = "YouTube Music.lnk";
    let fallback = programs.join("YouTube Music GPUI");
    let mut folders = [programs, fallback.as_path()];
    // Reuse our existing shortcut even if the browser app was later removed.
    if fallback.join(NAME).try_exists()? {
        folders.reverse();
    }
    for folder in folders {
        let shortcut: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
                .context("Could not create a shortcut")?;
        let file: IPersistFile = shortcut.cast().context("Could not open a shortcut file")?;
        let path = folder.join(NAME);
        let link = HSTRING::from(path.as_path());
        if path.try_exists()? {
            if unsafe { file.Load(&link, STGM_READ) }.is_err() {
                continue;
            }
            let mut current = vec![0; 32_768];
            unsafe { shortcut.GetPath(&mut current, null_mut(), SLGP_RAWPATH.0 as u32) }
                .context("Could not read the shortcut's target")?;
            let length = current
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(current.len());
            let current = PathBuf::from(String::from_utf16_lossy(&current[..length]));
            if current == target {
                return Ok(false);
            }
            if current.file_name() != target.file_name() {
                continue;
            }
        } else {
            std::fs::create_dir_all(folder).context("Could not create the Start menu folder")?;
        }
        unsafe { shortcut.SetPath(&HSTRING::from(target)) }
            .context("Could not set the shortcut")?;
        unsafe { file.Save(&link, true) }.context("Could not save the shortcut")?;
        return Ok(true);
    }
    anyhow::bail!("Both YouTube Music shortcut names are already in use")
}

/// Windows has no anonymous RAM files. This one lives in the per-user temp
/// folder, which only the user and administrators can open. tempfile opens
/// it unshared, marked temporary so it stays in the cache, and deleted when
/// the last handle closes.
pub fn private_file() -> Result<File> {
    Ok(tempfile::tempfile()?)
}

/// A helper in a job object of its own, so it can be killed together with
/// everything it started. The job is closed with the app, which kills it, so
/// helpers never outlive the app.
///
/// The helper joins the job just after it starts. Anything it starts before
/// that would escape, but Python and yt-dlp take far longer to start anything.
pub struct Group {
    child: Child,
    job: OwnedHandle,
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let job = unsafe { CreateJobObjectW(null(), null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                ..Default::default()
            },
            ..Default::default()
        };
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // yt-dlp is a console program. Without this, an app launched without a
        // console would open a console window for every helper it starts.
        command.creation_flags(CREATE_NO_WINDOW);
        let mut child = command.spawn()?;
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self { child, job })
    }

    /// Terminate the helper and everything it started.
    pub fn kill(&self) {
        unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
    }
}

impl Deref for Group {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.child
    }
}

impl DerefMut for Group {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

/// What `wait_readable` waits on: an event or a process.
pub type Waitable<'a> = BorrowedHandle<'a>;

pub trait AsWaitable {
    fn as_waitable(&self) -> Waitable<'_>;
}

/// What `exit_notice` returns.
pub type ExitNotice = OwnedHandle;

impl AsWaitable for ExitNotice {
    fn as_waitable(&self) -> Waitable<'_> {
        self.as_handle()
    }
}

/// A process handle is signalled once the process exits.
pub fn exit_notice(child: &Child) -> io::Result<ExitNotice> {
    child.as_handle().try_clone_to_owned()
}

fn event() -> io::Result<OwnedHandle> {
    // Manual reset: waiting never clears it, so `wait_readable` can check
    // every handle after the wait returns.
    let event = unsafe { CreateEventW(null(), TRUE, FALSE, null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(event) })
}

/// An event other threads set to interrupt `wait_readable`.
/// Wakeups coalesce: any number of `wake` calls before a `drain` count as one.
pub struct Waker(OwnedHandle);

impl Waker {
    pub fn new() -> io::Result<Self> {
        event().map(Self)
    }

    /// Another handle to the same event, for a thread that can outlive a borrow.
    pub fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Self)
    }

    #[expect(
        clippy::unreachable,
        reason = "setting an owned event cannot fail, and silently losing a wakeup would hang the player"
    )]
    pub fn wake(&self) {
        if unsafe { SetEvent(self.0.as_raw_handle()) } == 0 {
            unreachable!(
                "The owned wakeup must remain settable: {}",
                io::Error::last_os_error()
            );
        }
    }

    /// Clear pending wakeups so the next wait blocks again.
    pub fn drain(&self) -> io::Result<()> {
        if unsafe { ResetEvent(self.0.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl AsWaitable for Waker {
    fn as_waitable(&self) -> Waitable<'_> {
        self.0.as_handle()
    }
}

/// A child's stdout, which `read` returns `WouldBlock` from instead of
/// waiting. Windows cannot poll a pipe, so a thread reads it and sets an
/// event whenever output arrives. The thread ends when the child closes its
/// end, which killing its group does.
pub struct ChildOutput {
    chunks: mpsc::Receiver<io::Result<Vec<u8>>>,
    ready: Arc<Waker>,
    pending: Vec<u8>,
}

pub fn child_output(mut stdout: ChildStdout) -> io::Result<ChildOutput> {
    let ready = Arc::new(Waker::new()?);
    let (sender, chunks) = mpsc::channel();
    let notify = ready.clone();
    thread::Builder::new()
        .name("helper-output".into())
        .spawn(move || {
            let mut buffer = [0; 8192];
            loop {
                let chunk = match stdout.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => Ok(buffer[..count].to_vec()),
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) => Err(error),
                };
                let failed = chunk.is_err();
                if sender.send(chunk).is_err() || failed {
                    break;
                }
                notify.wake();
            }
            // The reader sees the end only after the sender is gone.
            drop(sender);
            notify.wake();
        })?;
    Ok(ChildOutput {
        chunks,
        ready,
        pending: Vec::new(),
    })
}

impl Read for ChildOutput {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pending.is_empty() {
            let chunk = match self.chunks.try_recv() {
                Ok(chunk) => chunk,
                Err(TryRecvError::Disconnected) => return Ok(0),
                Err(TryRecvError::Empty) => {
                    // Clear the event before looking again, so output that
                    // arrives in between sets it again.
                    self.ready.drain()?;
                    match self.chunks.try_recv() {
                        Ok(chunk) => chunk,
                        Err(TryRecvError::Disconnected) => return Ok(0),
                        Err(TryRecvError::Empty) => return Err(ErrorKind::WouldBlock.into()),
                    }
                }
            };
            self.pending = chunk?;
        }
        let count = buf.len().min(self.pending.len());
        buf[..count].copy_from_slice(&self.pending[..count]);
        self.pending.drain(..count);
        if !self.pending.is_empty() {
            self.ready.wake();
        }
        Ok(count)
    }
}

impl AsWaitable for ChildOutput {
    fn as_waitable(&self) -> Waitable<'_> {
        self.ready.0.as_handle()
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Round up fractional milliseconds before passing a timeout to Win32.
fn milliseconds(timeout: Option<Duration>) -> u32 {
    timeout.map_or(INFINITE, |timeout| {
        timeout
            .as_nanos()
            .div_ceil(1_000_000)
            .try_into()
            .unwrap_or(u32::MAX)
            .min(INFINITE - 1)
    })
}

/// Block until one of `handles` is signalled, or until `deadline`.
/// Each result is true when that handle is signalled.
pub fn wait_readable<const N: usize>(
    handles: [Option<Waitable>; N],
    deadline: Option<Instant>,
) -> io::Result<[bool; N]> {
    let raw: Vec<HANDLE> = handles
        .iter()
        .flatten()
        .map(|handle| handle.as_raw_handle())
        .collect();
    loop {
        let timeout = milliseconds(
            deadline.map(|deadline| deadline.saturating_duration_since(Instant::now())),
        );
        let result =
            unsafe { WaitForMultipleObjects(raw.len() as u32, raw.as_ptr(), FALSE, timeout) };
        if result == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        // Win32 timeout accuracy follows clock ticks and can expire early.
        if result != WAIT_TIMEOUT || !deadline.is_some_and(|deadline| Instant::now() < deadline) {
            break;
        }
    }
    // The wait names only the first signalled handle, so check each one.
    Ok(handles.map(|handle| {
        handle.is_some_and(|handle| unsafe {
            WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_OBJECT_0
        })
    }))
}

/// mpv's IPC pipe. Pipe names are global, so the name is unguessable: no
/// other program can create it first. mpv then creates it as the first
/// instance and admits only this user, at this integrity level or higher.
pub fn ipc_path(_: &Path) -> Result<PathBuf> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).context("Could not name the private playback pipe")?;
    let name: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(PathBuf::from(format!(r"\\.\pipe\yt-music-gpui-{name}")))
}

/// A session-wide named mutex, held until the handle closes. None when
/// another process already holds it.
pub fn instance_mutex(name: &str) -> io::Result<Option<OwnedHandle>> {
    let name = wide(OsStr::new(&format!(r"Local\{name}")));
    let mutex = unsafe { CreateMutexW(null(), FALSE, name.as_ptr()) };
    if mutex.is_null() {
        return Err(io::Error::last_os_error());
    }
    let existed = io::Error::last_os_error().raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32);
    let mutex = unsafe { OwnedHandle::from_raw_handle(mutex) };
    Ok((!existed).then_some(mutex))
}

/// Names this app's windows. GPUI gives every app the same window class, and the
/// title changes with the song, so a second launch finds the window by this instead.
const APP_WINDOW: windows_sys::core::PCWSTR = windows_sys::w!("yt-music-gpui");
/// GPUI registers every window it opens under this class.
const GPUI_WINDOW: windows_sys::core::PCWSTR = windows_sys::w!("Zed::Window");

/// Marks a window this app opened, until `unmark_app_window` before it closes.
pub fn mark_app_window(window: &impl HasWindowHandle) {
    if let Some(window) = hwnd(window) {
        mark(window, APP_WINDOW);
    }
}

pub fn unmark_app_window(window: &impl HasWindowHandle) {
    if let Some(window) = hwnd(window) {
        unmark(window, APP_WINDOW);
    }
}

/// Keeps a window above the ones that take focus after it.
pub fn keep_on_top(window: &impl HasWindowHandle) {
    let Some(window) = hwnd(window) else {
        return;
    };
    unsafe {
        SetWindowPos(
            window,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
}

/// The app is always dark, but GPUI follows the system's app mode for the title bar,
/// which in Light mode puts a white bar above the dark window. GPUI sets it again
/// after the system's mode changes, so call this then too.
pub fn dark_title_bar(window: &impl HasWindowHandle) {
    let Some(window) = hwnd(window) else {
        return;
    };
    let dark = TRUE;
    unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark).cast(),
            size_of_val(&dark) as u32,
        )
    };
}

/// The height, in logical pixels, of the title bar and borders Windows adds to a
/// window's bounds.
pub fn frame_height() -> f32 {
    let mut frame = RECT::default();
    unsafe { AdjustWindowRectExForDpi(&mut frame, WS_OVERLAPPEDWINDOW, FALSE, 0, 96) };
    (frame.bottom - frame.top) as f32
}

/// Sizes the window's content, in logical pixels, for whenever it isn't maximized.
pub fn set_content_size(
    window: RawWindowHandle,
    width: f32,
    height: f32,
    title_bar: bool,
) -> io::Result<()> {
    let RawWindowHandle::Win32(window) = window else {
        return Ok(());
    };
    let window = window.hwnd.get() as HWND;
    let dpi = unsafe { GetDpiForWindow(window) };
    let pixels = |logical: f32| (logical * dpi as f32 / 96.).round() as i32;
    let mut frame = RECT::default();
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    if unsafe { AdjustWindowRectExForDpi(&mut frame, WS_OVERLAPPEDWINDOW, FALSE, 0, dpi) } == 0
        || unsafe { GetWindowPlacement(window, &mut placement) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if !title_bar {
        // GPUI draws the content up to the window's top edge.
        frame.top = 0;
    }
    let restored = &mut placement.rcNormalPosition;
    let right = restored.left + pixels(width) + frame.right - frame.left;
    let bottom = restored.top + pixels(height) + frame.bottom - frame.top;
    if (restored.right, restored.bottom) == (right, bottom) {
        return Ok(());
    }
    (restored.right, restored.bottom) = (right, bottom);
    if unsafe { SetWindowPlacement(window, &placement) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn is_minimized(window: &impl HasWindowHandle) -> bool {
    hwnd(window).is_some_and(|window| unsafe { IsIconic(window) } != FALSE)
}

fn hwnd(window: &impl HasWindowHandle) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
        _ => None,
    }
}

// A property named by a string holds a reference to its global atom until removed.
fn mark(window: HWND, property: windows_sys::core::PCWSTR) {
    unsafe { SetPropW(window, property, std::ptr::dangling_mut()) };
}

fn unmark(window: HWND, property: windows_sys::core::PCWSTR) {
    unsafe { RemovePropW(window, property) };
}

/// The first top-level window of `class` that carries `property`, open or minimized.
fn marked_window(
    class: windows_sys::core::PCWSTR,
    property: windows_sys::core::PCWSTR,
) -> Option<HWND> {
    let mut window = null_mut();
    loop {
        window = unsafe { FindWindowExW(null_mut(), window, class, null()) };
        if window.is_null() {
            return None;
        }
        if !unsafe { GetPropW(window, property) }.is_null() {
            return Some(window);
        }
    }
}

/// Bring the running app's window to the front, restoring it if minimized.
pub fn raise_window() -> bool {
    let Some(window) = marked_window(GPUI_WINDOW, APP_WINDOW) else {
        return false;
    };
    unsafe {
        if IsIconic(window) != FALSE {
            ShowWindow(window, SW_RESTORE);
        }
        SetForegroundWindow(window) != FALSE
    }
}

/// A connection to mpv's IPC pipe, with a Unix socket's read and write
/// timeouts. Windows cannot poll a pipe, so one overlapped read is always
/// outstanding and its event tells `wait_readable` when mpv has written.
pub struct IpcStream {
    pipe: OwnedHandle,
    // The kernel writes into this while a read is pending, so it stays at a
    // fixed address and only `&mut self` methods touch it.
    read: Box<PendingRead>,
    write_event: OwnedHandle,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
}

struct PendingRead {
    overlapped: OVERLAPPED,
    event: OwnedHandle,
    buffer: [u8; 16384],
    state: ReadState,
}

enum ReadState {
    Pending,
    Ready { start: usize, end: usize },
    Ended(Option<io::Error>),
}

// The raw pointers in OVERLAPPED are only used through `&mut self`.
unsafe impl Send for IpcStream {}
unsafe impl Sync for IpcStream {}

impl IpcStream {
    pub fn connect(path: impl AsRef<Path>) -> io::Result<Self> {
        let name = wide(path.as_ref().as_os_str());
        let pipe = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                // mpv may identify this client but never act as it.
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Self::new(unsafe { OwnedHandle::from_raw_handle(pipe) })
    }

    fn new(pipe: OwnedHandle) -> io::Result<Self> {
        let mut stream = Self {
            pipe,
            read: Box::new(PendingRead {
                overlapped: OVERLAPPED::default(),
                event: event()?,
                buffer: [0; 16384],
                state: ReadState::Ended(None),
            }),
            write_event: event()?,
            read_timeout: None,
            write_timeout: None,
        };
        stream.start_read();
        Ok(stream)
    }

    /// Two connected ends, as with `UnixStream::pair`.
    #[cfg(test)]
    pub fn pair() -> io::Result<(Self, Self)> {
        use windows_sys::Win32::{
            Foundation::ERROR_PIPE_CONNECTED,
            Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
            System::Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PIPE_WAIT,
            },
        };
        let path = ipc_path(Path::new("")).map_err(io::Error::other)?;
        let server = unsafe {
            CreateNamedPipeW(
                wide(path.as_os_str()).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                65536,
                65536,
                0,
                null(),
            )
        };
        if server == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let server = unsafe { OwnedHandle::from_raw_handle(server) };
        let client = Self::connect(&path)?;
        let connected = event()?;
        let mut overlapped = OVERLAPPED {
            hEvent: connected.as_raw_handle(),
            ..Default::default()
        };
        if unsafe { ConnectNamedPipe(server.as_raw_handle(), &mut overlapped) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_IO_PENDING as i32) {
                let mut count = 0;
                let pipe = server.as_raw_handle();
                if unsafe { GetOverlappedResult(pipe, &overlapped, &mut count, TRUE) } == 0 {
                    return Err(io::Error::last_os_error());
                }
            } else if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                return Err(error);
            }
        }
        Ok((client, Self::new(server)?))
    }

    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.read_timeout = timeout;
        Ok(())
    }

    pub fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.write_timeout = timeout;
        Ok(())
    }

    fn start_read(&mut self) {
        let read = &mut *self.read;
        read.overlapped = OVERLAPPED {
            hEvent: read.event.as_raw_handle(),
            ..Default::default()
        };
        let started = unsafe {
            ReadFile(
                self.pipe.as_raw_handle(),
                read.buffer.as_mut_ptr(),
                read.buffer.len() as u32,
                null_mut(),
                &mut read.overlapped,
            )
        };
        if started == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                // Nothing is pending, so signal the end ourselves.
                read.state = ReadState::Ended(
                    (error.raw_os_error() != Some(ERROR_BROKEN_PIPE as i32)).then_some(error),
                );
                unsafe { SetEvent(read.event.as_raw_handle()) };
                return;
            }
        }
        // A read that finished at once has set the event too.
        read.state = ReadState::Pending;
    }
}

impl Read for IpcStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match &mut self.read.state {
                ReadState::Ready { start, end } => {
                    let (start, end) = (*start, *end);
                    let count = buf.len().min(end - start);
                    buf[..count].copy_from_slice(&self.read.buffer[start..start + count]);
                    if start + count == end {
                        self.start_read();
                    } else {
                        self.read.state = ReadState::Ready {
                            start: start + count,
                            end,
                        };
                    }
                    // An empty completion is not the end of the stream.
                    if count > 0 || buf.is_empty() {
                        return Ok(count);
                    }
                    continue;
                }
                ReadState::Ended(error) => return error.take().map_or(Ok(0), Err),
                ReadState::Pending => {}
            }
            let event = self.read.event.as_raw_handle();
            match unsafe { WaitForSingleObject(event, milliseconds(self.read_timeout)) } {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => return Err(ErrorKind::TimedOut.into()),
                _ => return Err(io::Error::last_os_error()),
            }
            let mut count = 0;
            let done = unsafe {
                GetOverlappedResult(
                    self.pipe.as_raw_handle(),
                    &self.read.overlapped,
                    &mut count,
                    FALSE,
                )
            };
            self.read.state = if done != 0 {
                ReadState::Ready {
                    start: 0,
                    end: count as usize,
                }
            } else {
                let error = io::Error::last_os_error();
                ReadState::Ended(
                    (error.raw_os_error() != Some(ERROR_BROKEN_PIPE as i32)).then_some(error),
                )
            };
        }
    }
}

impl Write for IpcStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let pipe = self.pipe.as_raw_handle();
        let mut overlapped = OVERLAPPED {
            hEvent: self.write_event.as_raw_handle(),
            ..Default::default()
        };
        let length = buf.len().min(u32::MAX as usize) as u32;
        if unsafe { WriteFile(pipe, buf.as_ptr(), length, null_mut(), &mut overlapped) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
        }
        let event = self.write_event.as_raw_handle();
        if unsafe { WaitForSingleObject(event, milliseconds(self.write_timeout)) } == WAIT_TIMEOUT {
            unsafe { CancelIoEx(pipe, &overlapped) };
        }
        // Wait even after cancelling: the kernel uses `overlapped` until then.
        let mut count = 0;
        if unsafe { GetOverlappedResult(pipe, &overlapped, &mut count, TRUE) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) {
                return Err(ErrorKind::TimedOut.into());
            }
            return Err(error);
        }
        Ok(count as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl AsWaitable for IpcStream {
    fn as_waitable(&self) -> Waitable<'_> {
        self.read.event.as_handle()
    }
}

impl Drop for IpcStream {
    fn drop(&mut self) {
        if matches!(self.read.state, ReadState::Pending) {
            let pipe = self.pipe.as_raw_handle();
            let mut count = 0;
            unsafe {
                CancelIoEx(pipe, &self.read.overlapped);
                GetOverlappedResult(pipe, &self.read.overlapped, &mut count, TRUE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufRead, process::Stdio};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

    #[test]
    fn readable_wait_timeouts_reach_the_absolute_deadline() {
        let wake = Waker::new().unwrap();
        for milliseconds in [1, 2, 7, 25, 31] {
            let deadline = Instant::now() + Duration::from_millis(milliseconds);
            assert_eq!(
                wait_readable([Some(wake.as_waitable())], Some(deadline)).unwrap(),
                [false]
            );
            assert!(
                Instant::now() >= deadline,
                "The {milliseconds} ms wait ended early"
            );
        }
    }

    /// A helper that starts a grandchild, prints its process ID and waits.
    fn helper_with_grandchild() -> (Group, u32) {
        let mut command = Command::new("powershell");
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "(Start-Process -PassThru -WindowStyle Hidden ping '-n','60','127.0.0.1').Id; Start-Sleep 60",
            ])
            .stdout(Stdio::piped());
        let mut group = Group::spawn(&mut command).unwrap();
        let mut line = String::new();
        io::BufReader::new(group.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        (group, line.trim().parse().unwrap())
    }

    fn exits_within(pid: u32, milliseconds: u32) -> bool {
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, FALSE, pid) };
        if process.is_null() {
            return true;
        }
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        unsafe { WaitForSingleObject(process.as_raw_handle(), milliseconds) == WAIT_OBJECT_0 }
    }

    #[test]
    fn helpers_die_with_their_group_and_with_the_app() {
        let (mut group, grandchild) = helper_with_grandchild();
        assert!(!exits_within(grandchild, 0));
        group.kill();
        group.wait().unwrap();
        assert!(
            exits_within(grandchild, 5000),
            "kill left a grandchild running"
        );

        // Closing the job, as the app's exit does, kills everything in it.
        let (group, grandchild) = helper_with_grandchild();
        let child = group.id();
        drop(group);
        assert!(exits_within(child, 5000) && exits_within(grandchild, 5000));
    }

    /// Launched from Start, the app has no console, so a helper that inherited
    /// one would show a console window of its own.
    #[test]
    fn helpers_run_without_a_console_window() {
        use windows_sys::Win32::System::Console::GetConsoleWindow;

        const CHILD: &str = "YT_MUSIC_HELPER_CONSOLE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            std::process::exit(i32::from(!unsafe { GetConsoleWindow() }.is_null()));
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "os::tests::helpers_run_without_a_console_window"])
            .env(CHILD, "1")
            .stdout(Stdio::null());
        let mut group = Group::spawn(&mut command).unwrap();
        assert!(
            group.wait().unwrap().success(),
            "the helper had a console window"
        );
    }

    #[test]
    fn a_link_to_the_app_finds_its_real_folder() {
        const CHILD: &str = "YT_MUSIC_LINKED_START_TEST_CHILD";
        if let Some(real) = std::env::var_os(CHILD) {
            assert_eq!(app_exe().unwrap(), PathBuf::from(real));
            return;
        }
        let real = std::env::current_exe().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let link = folder.path().join("yt-music-gpui.exe");
        std::os::windows::fs::symlink_file(&real, &link).unwrap();
        let output = Command::new(&link)
            .args([
                "--exact",
                "os::tests::a_link_to_the_app_finds_its_real_folder",
            ])
            .env(CHILD, &real)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    /// `yt-music-gpui --version > file` in cmd starts the app with stdout on the file
    /// but not in its startup info, which AttachConsole then replaced with the console.
    #[test]
    fn joining_the_parent_console_keeps_redirected_output() {
        use windows_sys::Win32::System::Console::FreeConsole;

        const TEST: &str = "os::tests::joining_the_parent_console_keeps_redirected_output";
        const CHILD: &str = "YT_MUSIC_ATTACH_CONSOLE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            // Leave cmd's console to start like the app, which has none of its own.
            unsafe { FreeConsole() };
            attach_parent_console();
            io::stdout().write_all(b"redirected").unwrap();
            std::process::exit(0);
        }
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("version.txt");
        let exe = std::env::current_exe().unwrap();
        let status = Command::new("cmd")
            .raw_arg(format!(
                r#"/d /c ""{}" --exact --nocapture {TEST} > "{}"""#,
                exe.display(),
                file.display()
            ))
            .env(CHILD, "1")
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .ends_with("redirected")
        );
    }

    /// GPUI gives every window the icon with ID 1; without it the taskbar,
    /// Alt+Tab and Explorer show a blank program icon.
    #[test]
    fn the_executable_carries_the_window_icon() {
        use windows_sys::Win32::{
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::{DestroyIcon, IMAGE_ICON, LR_DEFAULTSIZE, LoadImageW},
        };

        let icon = unsafe {
            LoadImageW(
                GetModuleHandleW(null()),
                std::ptr::without_provenance(1),
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE,
            )
        };
        assert!(!icon.is_null(), "{}", io::Error::last_os_error());
        unsafe { DestroyIcon(icon) };
    }

    /// Task Manager and Properties read the app's name and version from its version
    /// resource; without one they show blank fields.
    #[test]
    fn the_executable_names_itself() {
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
        };

        let exe = wide(std::env::current_exe().unwrap().as_os_str());
        let size = unsafe { GetFileVersionInfoSizeW(exe.as_ptr(), null_mut()) };
        assert_ne!(size, 0, "{}", io::Error::last_os_error());
        let mut info = vec![0u8; size as usize];
        assert_ne!(
            unsafe { GetFileVersionInfoW(exe.as_ptr(), 0, size, info.as_mut_ptr().cast()) },
            FALSE
        );
        let value = |name: &str| {
            let key = wide(OsStr::new(&format!(r"\StringFileInfo\040904B0\{name}")));
            let mut text = null_mut();
            let mut length = 0;
            let found = unsafe {
                VerQueryValueW(info.as_ptr().cast(), key.as_ptr(), &mut text, &mut length)
            };
            assert_ne!(found, FALSE, "no {name}");
            let text = unsafe { std::slice::from_raw_parts(text.cast::<u16>(), length as usize) };
            String::from_utf16_lossy(text)
                .trim_end_matches('\0')
                .to_owned()
        };
        assert_eq!(value("FileDescription"), "YouTube Music");
        assert_eq!(value("ProductName"), "YouTube Music");
        assert_eq!(value("ProductVersion"), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn child_output_wakes_a_wait_and_reports_the_end() {
        let mut child = Command::new("cmd")
            .args(["/c", "echo ready"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = child_output(child.stdout.take().unwrap()).unwrap();
        let mut bytes = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut buffer = [0; 4];
            match output.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "output never arrived");
                    let [ready] =
                        wait_readable([Some(output.as_waitable())], Some(deadline)).unwrap();
                    assert!(ready || Instant::now() >= deadline);
                }
                Err(error) => panic!("{error}"),
            }
        }
        assert_eq!(bytes, b"ready\r\n");
        child.wait().unwrap();
    }

    /// Windows ships without the Visual C++ runtime, so importing VCRUNTIME140.dll stops
    /// the app on PCs that never installed the redistributable.
    #[test]
    fn the_executable_needs_no_visual_cpp_runtime() {
        use std::ffi::CStr;
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

        let base = unsafe { GetModuleHandleW(null()) }
            .cast::<u8>()
            .cast_const();
        let read = |offset: usize| unsafe { base.add(offset).cast::<u32>().read_unaligned() };
        let headers = read(0x3c) as usize;
        // The import directory is the second entry of the PE32+ data directories,
        // which start 112 bytes into the optional header after the 24-byte file header.
        let imports = read(headers + 24 + 112 + 8) as usize;
        let libraries: Vec<_> = (imports..)
            .step_by(20)
            .map(|descriptor| read(descriptor + 12) as usize)
            .take_while(|&name| name != 0)
            .map(|name| {
                unsafe { CStr::from_ptr(base.add(name).cast()) }
                    .to_string_lossy()
                    .to_ascii_lowercase()
            })
            .collect();
        assert!(libraries.contains(&"kernel32.dll".into()), "{libraries:?}");
        assert!(
            !libraries.iter().any(|name| name.starts_with("vcruntime")),
            "{libraries:?}"
        );
    }

    #[test]
    fn only_one_holder_of_an_instance_mutex() {
        let name = format!("yt-music-gpui-test-{}", std::process::id());
        let first = instance_mutex(&name).unwrap().unwrap();
        assert!(instance_mutex(&name).unwrap().is_none());
        drop(first);
        assert!(instance_mutex(&name).unwrap().is_some());
    }

    /// Uses its own window class and property name, so a running app is never found,
    /// raised or changed, and its windows can't affect the result.
    #[test]
    fn a_second_launch_finds_this_apps_window_whatever_its_title() {
        use windows_sys::Win32::{
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WNDCLASSW,
            },
        };

        let mut id = [0_u8; 8];
        getrandom::fill(&mut id).unwrap();
        let id: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
        let class = wide(OsStr::new(&format!("yt-music-gpui-test-window-{id}")));
        let property = wide(OsStr::new(&format!("yt-music-gpui-test-{id}")));
        let (class, property) = (class.as_ptr(), property.as_ptr());
        let find = || marked_window(class, property);

        let module = unsafe { GetModuleHandleW(null()) };
        let registration = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: module,
            lpszClassName: class,
            ..Default::default()
        };
        assert_ne!(unsafe { RegisterClassW(&registration) }, 0);
        let open = |title: &str| {
            let title = wide(OsStr::new(title));
            let window = unsafe {
                CreateWindowExW(
                    0,
                    class,
                    title.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    module,
                    null(),
                )
            };
            assert!(!window.is_null());
            window
        };

        // Another GPUI app, titled as this one is when nothing plays.
        let other = open("YouTube Music");
        assert_eq!(find(), None);

        // Each tray restore opens a window, and each close removes its mark. The atom behind
        // the property's name is in a table every process in the window station shares, so
        // its lifetime isn't this app's to observe; the checks stay on these windows.
        for _ in 0..100 {
            let app = open("Song | YouTube Music");
            mark(app, property);
            assert_eq!(find(), Some(app));
            unmark(app, property);
            assert_eq!(find(), None);
            unsafe { DestroyWindow(app) };
        }

        // Quitting with the window open destroys it marked; the lookup must not find it.
        let app = open("YouTube Music");
        mark(app, property);
        assert_eq!(find(), Some(app));
        unsafe { DestroyWindow(app) };
        assert_eq!(find(), None);

        unsafe { DestroyWindow(other) };
    }

    /// A Start menu shortcut to the exe is what gives the media flyout the app's name.
    /// It must follow a portable copy that moved, not be rewritten on every launch, and
    /// leave another program's shortcut alone.
    #[test]
    fn the_start_menu_shortcut_follows_the_exe() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.unwrap();
        let folder = tempfile::tempdir().unwrap();
        let programs = folder.path();
        let first = programs.join("é first").join("yt-music-gpui.exe");
        let moved = programs.join("moved").join("yt-music-gpui.exe");

        assert!(point_shortcut(programs, &first).unwrap());
        assert!(!point_shortcut(programs, &first).unwrap());
        assert!(point_shortcut(programs, &moved).unwrap());
        assert!(!point_shortcut(programs, &moved).unwrap());
    }

    #[test]
    fn the_media_flyout_keeps_its_name_alongside_a_browser_shortcut() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.unwrap();
        let folder = tempfile::tempdir().unwrap();
        let programs = folder.path();
        let browser = programs.join("YouTube Music.lnk");
        let player = programs
            .join("YouTube Music GPUI")
            .join("YouTube Music.lnk");
        let exe = programs.join("yt-music-gpui.exe");
        point_shortcut(programs, &programs.join("msedge_proxy.exe")).unwrap();
        let original = std::fs::read(&browser).unwrap();

        assert!(point_shortcut(programs, &exe).unwrap());
        assert!(player.is_file());
        assert_eq!(std::fs::read(&browser).unwrap(), original);

        std::fs::remove_file(&browser).unwrap();
        assert!(!point_shortcut(programs, &exe).unwrap());
        assert!(!browser.exists());
    }
}
