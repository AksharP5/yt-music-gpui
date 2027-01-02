// Started from Start or Explorer, a console program opens a console window beside
// the app, and closing it quits the app. os::attach_parent_console keeps terminals working.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod account;
mod app;
#[cfg(target_os = "macos")]
mod app_menu;
mod artwork;
mod assets;
mod auth;
mod catalog;
mod comments;
mod country_picker;
mod dirs;
mod discord;
mod history;
mod input;
mod latest_worker;
mod library;
mod listening;
mod media_controls;
#[cfg(windows)]
mod notification_area;
#[cfg_attr(windows, path = "os_windows.rs")]
mod os;
mod page_cache;
#[cfg(ytm_perf)]
mod perf;
mod player;
mod playlist_choices;
mod playlist_form;
mod queue_source;
mod screen_awake;
mod search;
mod search_box;
mod shutdown;
mod song_text;
mod theme;
mod track_state;
mod updates;
mod video;
mod watch;

use gpui::App;
use std::io::{self, Write};

fn print_cli(output: std::fmt::Arguments<'_>) {
    if let Err(error) = io::stdout().lock().write_fmt(output)
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("Could not write command output: {error}");
        std::process::exit(1);
    }
}

// Only Linux can pass a link to a running player, over D-Bus.
const FORWARD_LINKS: bool = cfg!(target_os = "linux");

/// Where sign-in is not yet supported, --guest changes nothing and --connect only says so,
/// so the help offers neither.
fn help(account_login: bool) -> String {
    let shortcuts = format!(
        "{} + K searches. Press ? in the app for all shortcuts.\n",
        input::SHORTCUT_MODIFIER
    );
    let link_help = if FORWARD_LINKS {
        "LINK             Open a YouTube Music page or play a song, in the running player if there is one\n"
    } else {
        "LINK             Open a YouTube Music page or play a song on launch. Quit the player first.\n"
    };
    if !account_login {
        return format!(
            "YouTube Music GPUI\n\nUsage: yt-music-gpui [LINK]\n\n{link_help}\nSign-in on this system is coming soon.\n{shortcuts}"
        );
    }
    let browsers = if cfg!(windows) {
        "Firefox, Zen, Chromium and Helium"
    } else if cfg!(target_os = "linux") {
        "Zen, Firefox, LibreWolf, Chromium, Google Chrome, Brave, Vivaldi, Microsoft Edge, Helium and Ardia"
    } else {
        "Zen, Firefox, Chromium, Google Chrome, Brave, Helium and Ardia"
    };
    format!(
        "YouTube Music GPUI\n\nUsage: yt-music-gpui [--guest | --connect] [LINK]\n\n{link_help}--guest          Start without reading the saved account\n--connect        Open your default browser and verify a YouTube account\n\nQuit the player before using --guest or --connect.\nBrowser connection supports {browsers}. Cookie files are unsupported.\n{shortcuts}"
    )
}

fn parse_link(arg: &str, link: &mut Option<String>) -> Result<(), String> {
    if link.is_some() || catalog::PastedLink::parse(arg).is_none() {
        return Err(format!("Unknown argument: {arg}. Use --help for usage."));
    }
    *link = Some(arg.to_owned());
    Ok(())
}

fn cookies_unsupported(account_login: bool) -> &'static str {
    if account_login {
        "Cookie files are unsupported. Use --connect to verify your browser account."
    } else {
        "Cookie files are unsupported."
    }
}

fn shutdown_on_signal(cx: &mut App) -> std::io::Result<()> {
    let signal = shutdown::listen()?;
    cx.spawn(async move |cx| {
        if signal.recv().await.is_ok() {
            // Quit on GPUI's thread so player and video destructors can clean up.
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
    Ok(())
}

/// Reports an error that stops the app before its window opens, and exits.
fn exit_on_startup_error(error: &anyhow::Error) -> ! {
    let message = format!("{error:#}");
    eprintln!("{message}");
    #[cfg(windows)]
    os::show_startup_error(&message);
    std::process::exit(1);
}

fn absolute_paths(path: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    let path = std::env::join_paths(
        std::env::split_paths(path).filter(|directory| directory.is_absolute()),
    )
    .ok()?;
    (!path.is_empty()).then_some(path)
}

/// A busy lock can mean a window is opening or the previous one is still closing.
/// Return the lock if we take over, or None if the other window handled the launch.
fn wait_for_instance(
    startup: app::Startup,
    link: Option<&str>,
) -> anyhow::Result<Option<auth::InstanceLock>> {
    use std::time::{Duration, Instant};

    const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
    let quit_reason = match startup {
        app::Startup::Guest => Some("Quit the player before using --guest"),
        app::Startup::Connect => Some("Quit the player before using --connect"),
        app::Startup::Restore if link.is_some() && !FORWARD_LINKS => {
            Some("Quit the player before launching with a link, or paste the link into Search")
        }
        app::Startup::Restore => None,
    };
    let activate = quit_reason.is_none();
    #[cfg(target_os = "linux")]
    let (bus, bus_error) = if activate {
        match zbus::blocking::connection::Builder::session()
            .and_then(|builder| builder.method_timeout(REPLY_TIMEOUT).build())
        {
            Ok(bus) => (Some(bus), None),
            Err(error) => (None, Some(error)),
        }
    } else {
        (None, None)
    };
    #[cfg(target_os = "linux")]
    let can_activate = bus.is_some();
    #[cfg(target_os = "macos")]
    let can_activate = activate && has_bundle_identifier();
    #[cfg(windows)]
    let can_activate = activate;
    let timeout = if can_activate {
        // Right after the computer starts, a player can take this long to show its window.
        Duration::from_secs(15)
    } else {
        REPLY_TIMEOUT
    };
    let deadline = Instant::now() + timeout;
    loop {
        #[cfg(target_os = "linux")]
        if let Some(bus) = &bus
            && media_controls::raise_running(bus, link)?
        {
            return Ok(None);
        }
        #[cfg(windows)]
        if activate && (os::raise_window() || notification_area::show_running()) {
            return Ok(None);
        }
        #[cfg(target_os = "macos")]
        if activate && reopen_running() {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(50));
        match auth::lock_instance() {
            Ok(lock) => return Ok(Some(lock)),
            Err(error) if auth::instance_running(&error) => {
                if Instant::now() >= deadline {
                    #[cfg(target_os = "linux")]
                    if let Some(error) = bus_error {
                        return Err(error.into());
                    }
                    anyhow::bail!(
                        quit_reason.unwrap_or("Timed out waiting for the player to respond")
                    );
                }
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(target_os = "macos")]
fn has_bundle_identifier() -> bool {
    objc2_foundation::NSBundle::mainBundle()
        .bundleIdentifier()
        .is_some()
}

/// Opens the running copy, which may live in another folder, the way Finder would, so it
/// shows its window. Returns false if no other copy of this app is running.
#[cfg(target_os = "macos")]
fn reopen_running() -> bool {
    use objc2_app_kit::{NSRunningApplication, NSWorkspace};
    use objc2_foundation::NSBundle;

    let Some(identifier) = NSBundle::mainBundle().bundleIdentifier() else {
        return false;
    };
    let own = NSRunningApplication::currentApplication().processIdentifier();
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&identifier)
        .iter()
        .filter(|app| app.processIdentifier() != own)
        .find_map(|app| app.bundleURL())
        .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
}

fn main() {
    #[cfg(windows)]
    os::attach_parent_console();
    // glibc gives busy threads their own malloc arenas, up to eight per core, and
    // freed memory stays resident in each. Two arenas cut playing PSS by about
    // 20 MiB with no measurable CPU cost. Set before any thread starts.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
    // yt-dlp, its Python shebang and Deno are found through PATH and receive the
    // account. An empty or relative entry resolves against the launch directory,
    // so a yt-dlp in an untrusted folder would run. An empty PATH means the same,
    // so drop it and let lookups use the system's default. Set before any thread starts.
    if let Some(path) = std::env::var_os("PATH") {
        match absolute_paths(&path) {
            Some(path) => unsafe { std::env::set_var("PATH", path) },
            None => unsafe { std::env::remove_var("PATH") },
        }
    }
    if os::disable_core_dumps().is_err() {
        eprintln!("Could not disable credential-bearing crash dumps.");
        std::process::exit(1);
    }
    let mut startup = app::Startup::Restore;
    let mut link = None;
    for arg in std::env::args_os().skip(1) {
        let Some(arg) = arg.to_str() else {
            eprintln!("Arguments must be valid Unicode. Use --help for usage.");
            std::process::exit(2);
        };
        match arg {
            "--connect" if startup != app::Startup::Guest => startup = app::Startup::Connect,
            "--guest" if startup != app::Startup::Connect => startup = app::Startup::Guest,
            "--connect" | "--guest" => {
                eprintln!("Choose either --guest or --connect.");
                std::process::exit(2);
            }
            "--cookies" => {
                eprintln!("{}", cookies_unsupported(auth::ACCOUNT_LOGIN_ENABLED));
                std::process::exit(2);
            }
            "--help" | "-h" => {
                print_cli(format_args!("{}", help(auth::ACCOUNT_LOGIN_ENABLED)));
                return;
            }
            "--version" | "-V" => {
                // Which helpers passed the trust checks, for bug reports and package tests.
                let ytdlp = player::find_ytdlp().map(|path| path.display().to_string());
                let deno = player::find_deno().map(|path| path.display().to_string());
                print_cli(format_args!(
                    "yt-music-gpui {}\nyt-dlp: {}\ndeno: {}\n",
                    env!("CARGO_PKG_VERSION"),
                    ytdlp.as_deref().unwrap_or("not found"),
                    deno.as_deref().unwrap_or("not found"),
                ));
                return;
            }
            _ => {
                if let Err(error) = parse_link(arg, &mut link) {
                    eprintln!("{error}");
                    std::process::exit(2);
                }
            }
        }
    }
    if startup == app::Startup::Connect && !auth::ACCOUNT_LOGIN_ENABLED {
        eprintln!("Sign-in on this system is coming soon.");
        std::process::exit(1);
    }
    if let Err(error) = video::initialize() {
        exit_on_startup_error(&error);
    }
    let _instance = match auth::lock_instance() {
        Ok(lock) => lock,
        Err(error) if auth::instance_running(&error) => {
            match wait_for_instance(startup, link.as_deref()) {
                Ok(Some(lock)) => lock,
                Ok(None) => return,
                Err(cause) => {
                    exit_on_startup_error(&cause.context("YouTube Music is already running"))
                }
            }
        }
        Err(error) => exit_on_startup_error(&error),
    };
    #[cfg(windows)]
    {
        // An interrupted update may have moved libmpv, so this comes first.
        if let Some(exe) = updates::resume_staged_update() {
            drop(_instance);
            relaunch(&exe, startup, link.as_deref());
        }
        if let Err(error) = player::check_libmpv() {
            exit_on_startup_error(&error);
        }
        os::keep_start_menu_shortcut();
    }
    let _library_lock = dirs::data().map(|directory| match library::lock_directory(&directory) {
        Ok(lock) => lock,
        Err(error) => exit_on_startup_error(&error),
    });
    #[cfg(windows)]
    if let Err(error) = auth::remove_abandoned_snapshots() {
        eprintln!("Could not remove an interrupted sign-in's files: {error:#}");
    }
    let data = app::StartupData::start(startup)
        .unwrap_or_else(|error| exit_on_startup_error(&error.into()));
    let application = gpui_platform::application().with_assets(assets::Assets);
    #[cfg(target_os = "macos")]
    let application = application.with_restart_arguments(if startup == app::Startup::Guest {
        vec!["--guest".into()]
    } else {
        Vec::new()
    });
    #[cfg(target_os = "macos")]
    application.on_reopen(app::reopen);
    application.run(move |cx: &mut App| {
        if let Err(error) = assets::load_fonts(cx) {
            eprintln!("Could not load the interface font: {error:#}");
        }
        input::init(cx);
        // GPUI colors the edges of letters on Linux, which shows as fringes. Browsers there
        // smooth text in shades of gray.
        #[cfg(target_os = "linux")]
        cx.set_text_rendering_mode(gpui::TextRenderingMode::Grayscale);
        #[cfg(target_os = "macos")]
        app_menu::init(cx);
        if let Err(error) = shutdown_on_signal(cx) {
            eprintln!("Could not install shutdown signal handlers: {error}");
            std::process::exit(1);
        }
        if let Err(error) = app::launch(startup, link, data, cx) {
            exit_on_startup_error(&error.context("Could not open the window"));
        }
    });
    shutdown::finished();
    #[cfg(windows)]
    updates::finish_staged_update();
    drop(_library_lock);
    drop(_instance);
    #[cfg(not(target_os = "macos"))]
    if let Some(exe) = updates::take_relaunch() {
        // This session already handled --connect.
        let startup = match startup {
            app::Startup::Connect => app::Startup::Restore,
            startup => startup,
        };
        relaunch(&exe, startup, None);
    }
}

#[cfg(not(target_os = "macos"))]
fn relaunch(exe: &std::path::Path, startup: app::Startup, link: Option<&str>) -> ! {
    let mut command = std::process::Command::new(exe);
    match startup {
        app::Startup::Guest => {
            command.arg("--guest");
        }
        app::Startup::Connect => {
            command.arg("--connect");
        }
        app::Startup::Restore => {}
    }
    command.args(link);
    #[cfg(unix)]
    let error = std::os::unix::process::CommandExt::exec(&mut command);
    #[cfg(windows)]
    let error = match command.spawn() {
        Ok(_) => std::process::exit(0),
        Err(error) => error,
    };
    eprintln!(
        "Could not restart into updated binary {}: {error}",
        exe.display()
    );
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    #[test]
    fn help_offers_sign_in_only_where_it_is_supported() {
        let signed_in = super::help(true);
        assert!(signed_in.contains("--connect"));
        assert!(signed_in.contains("Firefox"));
        assert!(signed_in.contains("Helium"));
        assert_eq!(signed_in.contains("Google Chrome"), !cfg!(windows));
        let coming_soon = super::help(false);
        assert!(!coming_soon.contains("--connect"));
        assert!(!coming_soon.contains("--guest"));
        assert!(!coming_soon.contains("Firefox"));
        assert!(coming_soon.contains("Sign-in on this system is coming soon."));
        assert!(coming_soon.contains("Press ? in the app for all shortcuts."));
    }

    #[test]
    fn help_describes_when_a_link_can_open_in_the_running_player() {
        for login in [true, false] {
            let help = super::help(login);
            assert!(help.contains(" [LINK]"));
            assert_eq!(
                help.contains("in the running player"),
                cfg!(target_os = "linux")
            );
            assert_eq!(
                help.contains("on launch. Quit the player first."),
                !cfg!(target_os = "linux")
            );
        }
    }

    #[test]
    fn accepts_one_page_or_song_link_and_keeps_the_start_time() {
        let page = "https://music.youtube.com/explore";
        let song = "https://music.youtube.com/watch?v=abcdefghijk&t=1m30s";
        for url in [page, song] {
            let mut link = None;
            assert!(super::parse_link("https://example.org/explore", &mut link).is_err());
            super::parse_link(url, &mut link).unwrap();
            assert!(super::parse_link(page, &mut link).is_err());
            assert_eq!(link.as_deref(), Some(url));
        }
    }

    #[test]
    fn cookies_error_points_to_sign_in_only_where_it_is_supported() {
        assert!(super::cookies_unsupported(true).contains("--connect"));
        assert!(!super::cookies_unsupported(false).contains("--connect"));
    }

    #[cfg(unix)]
    #[test]
    fn path_lookups_ignore_the_launch_directory() {
        assert_eq!(
            super::absolute_paths("/usr/bin::.:bin:/bin:".as_ref()).as_deref(),
            Some("/usr/bin:/bin".as_ref())
        );
        assert_eq!(super::absolute_paths(".:bin:".as_ref()), None);
    }
}
