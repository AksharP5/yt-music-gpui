#![expect(
    clippy::expect_used,
    reason = "a build script reports failure by panicking"
)]

/// Windows ships the Universal CRT but not the Visual C++ runtime, so a dynamically
/// linked VCRUNTIME140.dll stops the app from starting on a PC without the
/// redistributable. Link that part statically and keep the system's UCRT.
fn link_vcruntime_statically() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    for library in [
        "vcruntime.lib",
        "vcruntimed.lib",
        "libvcruntimed.lib",
        "msvcrt.lib",
        "msvcrtd.lib",
        "libcmtd.lib",
        "libucrt.lib",
        "libucrtd.lib",
    ] {
        println!("cargo:rustc-link-arg=/NODEFAULTLIB:{library}");
    }
    for library in ["libcmt.lib", "libvcruntime.lib", "ucrt.lib"] {
        println!("cargo:rustc-link-arg=/DEFAULTLIB:{library}");
    }
}

fn main() {
    link_vcruntime_statically();
    let source = std::fs::read_to_string("src/ytdlp_account.py").expect("read yt-dlp pin");
    let version = source
        .lines()
        .find_map(|line| {
            line.strip_prefix("REVIEWED_VERSION = \"")?
                .strip_suffix('"')
        })
        .expect("reviewed yt-dlp version");
    println!("cargo:rustc-env=REVIEWED_YTDLP={version}");
    println!("cargo:rerun-if-changed=src/ytdlp_account.py");
    let target = std::env::var("CARGO_CFG_TARGET_OS");
    // On Windows the video renderer is Rust, and libmpv-2.dll loads at runtime.
    if target.as_deref() == Ok("windows") {
        #[cfg(windows)]
        embed_resources();
        return;
    }
    if target.as_deref() == Ok("macos") {
        // Apple Silicon Homebrew keeps libmpv outside the compiler's and
        // linker's default search paths. Release builds link the LGPL libmpv
        // that packaging/macos-libmpv.sh builds instead.
        let prefix = std::env::var("LIBMPV_PREFIX")
            .or_else(|_| std::env::var("HOMEBREW_PREFIX"))
            .unwrap_or("/opt/homebrew".into());
        cc::Build::new()
            .file("native/video_macos.m")
            .include(format!("{prefix}/include"))
            .flag("-fno-objc-arc")
            .warnings(true)
            .compile("native_video");
        println!("cargo:rustc-link-search=native={prefix}/lib");
        println!("cargo:rustc-link-lib=mpv");
        for framework in ["AppKit", "QuartzCore", "IOSurface", "OpenGL"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        println!("cargo:rerun-if-env-changed=HOMEBREW_PREFIX");
        println!("cargo:rerun-if-env-changed=LIBMPV_PREFIX");
        println!("cargo:rerun-if-changed=native/video_macos.m");
        return;
    }
    cc::Build::new()
        .file("native/video.c")
        .file("native/viewporter-protocol.c")
        .include("native")
        .warnings(true)
        .compile("native_video");
    // Linux loads libmpv.so.2 at runtime via dlopen on the player thread so its
    // transitive FFmpeg/audio/video libraries do not delay process startup or
    // CLI/raise invocations.
    for library in [
        "EGL",
        "X11",
        "Xext",
        "GLESv2",
        "wayland-client",
        "wayland-egl",
        "pthread",
    ] {
        println!("cargo:rustc-link-lib={library}");
    }
    println!("cargo:rerun-if-changed=native/video.c");
    println!("cargo:rerun-if-changed=native/viewporter-protocol.c");
    println!("cargo:rerun-if-changed=native/viewporter-client-protocol.h");
}

/// The window, taskbar and Explorer icon, and the name and version that Task Manager
/// and Properties show. Windows builds are built on Windows.
#[cfg(windows)]
fn embed_resources() {
    let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    let version = |part| std::env::var(part).expect("cargo sets the package version");
    std::fs::write(
        std::path::Path::new(&out).join("version.h"),
        format!(
            "#define VERSION_NUMBER {},{},{},0\n#define VERSION_TEXT \"{}\"\n",
            version("CARGO_PKG_VERSION_MAJOR"),
            version("CARGO_PKG_VERSION_MINOR"),
            version("CARGO_PKG_VERSION_PATCH"),
            version("CARGO_PKG_VERSION"),
        ),
    )
    .expect("write the version header");
    embed_resource::compile(
        "packaging/yt-music-gpui.rc",
        embed_resource::ParamsIncludeDirs(["packaging", out.as_str()]),
    )
    .manifest_optional()
    .expect("embed the icon and version");
    println!("cargo:rerun-if-changed=packaging/yt-music-gpui.rc");
    println!("cargo:rerun-if-changed=packaging/yt-music-gpui.ico");
}
