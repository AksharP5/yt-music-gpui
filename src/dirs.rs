//! Where the app keeps its files on each platform.

use std::ffi::OsString;
use std::path::PathBuf;

const APP: &str = "yt-music-gpui";

/// Saved music, preferences and the account marker.
pub(crate) fn data() -> Option<PathBuf> {
    data_in(&|variable| std::env::var_os(variable))
}

/// Files the app can download again, such as artwork.
pub(crate) fn cache() -> Option<PathBuf> {
    if cfg!(windows) {
        return data().map(|app| app.join("cache"));
    }
    let env = |variable: &str| std::env::var_os(variable);
    let base = if cfg!(target_os = "macos") {
        home(&env, "Library/Caches")
    } else {
        xdg(&env, "XDG_CACHE_HOME", ".cache")
    };
    base.map(|base| base.join(APP))
}

type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

fn data_in(env: Env) -> Option<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        home(env, "Library/Application Support")
    } else if cfg!(windows) {
        absolute(env, "LOCALAPPDATA")
    } else {
        xdg(env, "XDG_DATA_HOME", ".local/share")
    };
    base.map(|base| base.join(APP))
}

fn xdg(env: Env, variable: &str, fallback: &str) -> Option<PathBuf> {
    absolute(env, variable).or_else(|| home(env, fallback))
}

fn home(env: Env, relative: &str) -> Option<PathBuf> {
    absolute(env, "HOME").map(|home| home.join(relative))
}

/// The XDG spec says to ignore empty or relative values, which would
/// otherwise put user data under the launch directory. The same holds for HOME.
fn absolute(env: Env, variable: &str) -> Option<PathBuf> {
    env(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn empty_or_relative_home_never_puts_data_under_the_launch_directory() {
        let data = |home: &str| data_in(&|variable| (variable == "HOME").then(|| home.into()));
        assert_eq!(data(""), None);
        assert_eq!(data("relative/home"), None);
        assert!(data("/home/listener").is_some_and(|path| path.starts_with("/home/listener")));
    }
}
