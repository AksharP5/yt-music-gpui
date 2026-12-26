#[cfg(unix)]
use std::{fs::File, io::Read, os::fd::AsRawFd};
use std::{
    io,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

static FINISHED: AtomicBool = AtomicBool::new(false);

// Keep the descriptor alive until process exit, including during stalled cleanup.
#[cfg(unix)]
static WAKE: OnceLock<File> = OnceLock::new();

#[cfg(unix)]
extern "C" fn terminate(_: libc::c_int) {
    #[cfg(target_os = "linux")]
    let errno = unsafe { libc::__errno_location() };
    #[cfg(target_os = "macos")]
    let errno = unsafe { libc::__error() };
    // listen() sets WAKE before installing this handler.
    let Some(wake) = WAKE.get() else {
        return;
    };
    let saved_errno = unsafe { *errno };
    let increment = 1_u64.to_ne_bytes();
    loop {
        let result =
            unsafe { libc::write(wake.as_raw_fd(), increment.as_ptr().cast(), increment.len()) };
        if result >= 0 || unsafe { *errno } != libc::EINTR {
            break;
        }
    }
    unsafe { *errno = saved_errno };
}

/// The ends the signal handler writes to and the shutdown thread reads from.
/// Each handler runs once, so its write can never block.
#[cfg(target_os = "linux")]
fn signal_channel() -> io::Result<(File, File)> {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let wake = unsafe { File::from_raw_fd(fd) };
    Ok((wake.try_clone()?, wake))
}

#[cfg(target_os = "macos")]
fn signal_channel() -> io::Result<(File, File)> {
    let (read, write) = io::pipe()?;
    Ok((
        std::os::fd::OwnedFd::from(read).into(),
        std::os::fd::OwnedFd::from(write).into(),
    ))
}

#[cfg(unix)]
pub fn listen() -> io::Result<async_channel::Receiver<()>> {
    let (mut wakeups, wake) = signal_channel()?;
    WAKE.set(wake)
        .map_err(|_| io::Error::other("Shutdown signal handlers are already installed"))?;
    let (sender, receiver) = async_channel::bounded(1);
    thread::Builder::new()
        .name("shutdown-signal".into())
        .spawn(move || match wakeups.read_exact(&mut [0; 8]) {
            Ok(()) => {
                let _ = sender.send_blocking(());
            }
            Err(error) => eprintln!("Could not receive shutdown signal: {error}"),
        })?;
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = terminate as *const () as usize;
        // A repeated signal must still terminate if GPUI or a destructor hangs.
        action.sa_flags = libc::SA_RESETHAND | libc::SA_RESTART;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(receiver)
}

/// Ends the process unless it finishes quitting within `limit`. Teardown waits for the player,
/// which hangs for as long as the system's audio does: a frozen sound server, or on macOS
/// another app's unanswered microphone prompt when the output also has a microphone.
/// Call it once everything worth keeping is saved.
pub fn limit_quitting(limit: Duration) {
    thread::spawn(move || {
        thread::sleep(limit);
        if !FINISHED.load(Ordering::Relaxed) {
            eprintln!("Quit without waiting for the player, which stopped responding.");
            // Exit handlers could wait for the threads that hang.
            #[cfg(unix)]
            unsafe {
                libc::_exit(1)
            }
            #[cfg(windows)]
            unsafe {
                TerminateProcess(GetCurrentProcess(), 1);
            }
        }
    });
}

/// Teardown is over. What follows, such as installing an update, may take its time.
pub fn finished() {
    FINISHED.store(true, Ordering::Relaxed);
}

#[cfg(windows)]
pub use console::listen;

#[cfg(windows)]
mod console {
    use super::{AtomicBool, GetCurrentProcess, OnceLock, Ordering, io};
    use windows_sys::{
        Win32::{
            Foundation::{FALSE, TRUE},
            System::{
                Console::{
                    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT,
                    CTRL_SHUTDOWN_EVENT, SetConsoleCtrlHandler,
                },
                Threading::{INFINITE, WaitForSingleObject},
            },
        },
        core::BOOL,
    };

    static SENDER: OnceLock<async_channel::Sender<()>> = OnceLock::new();
    static NOTIFIED: AtomicBool = AtomicBool::new(false);

    /// Windows runs console handlers on a separate thread.
    pub(super) unsafe extern "system" fn handle(event: u32) -> BOOL {
        let terminating = match event {
            CTRL_C_EVENT | CTRL_BREAK_EVENT => false,
            CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => true,
            _ => return FALSE,
        };
        if !NOTIFIED.swap(true, Ordering::SeqCst) {
            // listen() sets SENDER before installing this handler.
            if let Some(sender) = SENDER.get() {
                let _ = sender.try_send(());
            }
        } else if !terminating {
            // A repeated Ctrl+C or Ctrl+Break can end stalled cleanup.
            return FALSE;
        }
        if terminating {
            // Windows can terminate the process as soon as this callback returns.
            // Let GPUI quit and flush the library while Windows enforces its timeout.
            unsafe { WaitForSingleObject(GetCurrentProcess(), INFINITE) };
        }
        TRUE
    }

    pub fn listen() -> io::Result<async_channel::Receiver<()>> {
        let (sender, receiver) = async_channel::bounded(1);
        SENDER
            .set(sender)
            .map_err(|_| io::Error::other("Shutdown handlers are already installed"))?;
        if unsafe { SetConsoleCtrlHandler(Some(handle), TRUE) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(receiver)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
    };
    #[cfg(windows)]
    use windows_sys::Win32::{
        Foundation::STATUS_CONTROL_C_EXIT,
        System::{Console::CTRL_BREAK_EVENT, Threading::CREATE_NEW_PROCESS_GROUP},
    };

    struct SignalProcess(Child);

    impl Drop for SignalProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(unix)]
    const EVENTS: [libc::c_int; 2] = [libc::SIGTERM, libc::SIGINT];
    // Ctrl+C cannot target one process; Ctrl+Break reaches its process group.
    #[cfg(windows)]
    const EVENTS: [u32; 1] = [CTRL_BREAK_EVENT];

    #[cfg(unix)]
    fn send(child: &Child, signal: libc::c_int) {
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
    }

    #[cfg(windows)]
    fn send(child: &Child, event: u32) {
        use windows_sys::Win32::System::Console::GenerateConsoleCtrlEvent;
        assert_ne!(unsafe { GenerateConsoleCtrlEvent(event, child.id()) }, 0);
    }

    #[test]
    fn a_stuck_player_cannot_keep_the_app_from_quitting() {
        const CHILD: &str = "YT_MUSIC_STUCK_QUIT_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            limit_quitting(Duration::from_millis(100));
            thread::sleep(Duration::from_secs(30));
            return;
        }

        let mut child = SignalProcess(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "shutdown::tests::a_stuck_player_cannot_keep_the_app_from_quitting",
                ])
                .env(CHILD, "1")
                .spawn()
                .unwrap(),
        );
        assert_eq!(child.0.wait().unwrap().code(), Some(1));
    }

    #[cfg(windows)]
    #[test]
    fn closing_the_console_leaves_time_for_cleanup() {
        use windows_sys::Win32::System::Console::CTRL_CLOSE_EVENT;

        const CHILD: &str = "YT_MUSIC_CONSOLE_CLOSE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            thread::spawn(|| {
                thread::sleep(Duration::from_secs(10));
                std::process::exit(1);
            });
            let signal = listen().unwrap();
            thread::spawn(|| {
                unsafe { console::handle(CTRL_CLOSE_EVENT) };
                // Simulate Windows terminating the process when the handler returns.
                std::process::exit(2);
            });
            signal.recv_blocking().unwrap();
            thread::sleep(Duration::from_millis(250));
            return;
        }

        let mut child = SignalProcess(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "shutdown::tests::closing_the_console_leaves_time_for_cleanup",
                ])
                .env(CHILD, "1")
                .spawn()
                .unwrap(),
        );
        assert!(child.0.wait().unwrap().success());
    }

    #[test]
    fn signals_notify_then_terminate_stalled_shutdown() {
        const CHILD: &str = "YT_MUSIC_SIGNAL_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            // Bound subprocess failures so a broken handler cannot hang the suite.
            thread::spawn(|| {
                thread::sleep(Duration::from_secs(10));
                std::process::exit(1);
            });
            let signal = listen().unwrap();
            // With one test thread, libtest prints the test name without a newline.
            println!("\nREADY");
            signal.recv_blocking().unwrap();
            println!("QUITTING");
            loop {
                thread::park();
            }
        }

        for event in EVENTS {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "shutdown::tests::signals_notify_then_terminate_stalled_shutdown",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .stdout(Stdio::piped());
            #[cfg(windows)]
            std::os::windows::process::CommandExt::creation_flags(
                &mut command,
                CREATE_NEW_PROCESS_GROUP,
            );
            let mut child = SignalProcess(command.spawn().unwrap());
            let mut output = BufReader::new(child.0.stdout.take().unwrap()).lines();
            assert!(output.by_ref().any(|line| line.unwrap() == "READY"));
            send(&child.0, event);
            assert!(output.by_ref().any(|line| line.unwrap() == "QUITTING"));
            send(&child.0, event);
            let status = child.0.wait().unwrap();
            #[cfg(unix)]
            assert_eq!(
                std::os::unix::process::ExitStatusExt::signal(&status),
                Some(event)
            );
            #[cfg(windows)]
            assert_eq!(status.code(), Some(STATUS_CONTROL_C_EXIT));
        }
    }
}
