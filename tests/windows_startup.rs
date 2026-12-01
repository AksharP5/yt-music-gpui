#![cfg(windows)]

use std::{
    fs,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn run(command: &mut Command) -> Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("The app did not exit within ten seconds");
        }
        thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn missing_libmpv_has_an_install_message() {
    let directory = tempfile::Builder::new()
        .prefix("YouTube Music é-")
        .tempdir()
        .unwrap();
    let exe = directory.path().join("yt-music-gpui.exe");
    fs::copy(env!("CARGO_BIN_EXE_yt-music-gpui"), &exe).unwrap();
    let mut command = Command::new(exe);
    command
        .current_dir(directory.path())
        .env("LOCALAPPDATA", directory.path())
        .env_remove("PATH");

    let output = run(command.arg("--guest"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("libmpv-2.dll"), "{stderr}");
    assert!(stderr.contains("next to yt-music-gpui.exe"), "{stderr}");
}
