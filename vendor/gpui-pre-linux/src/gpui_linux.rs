#![cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux;

pub use linux::{current_platform, interface_scale, linux_platform, set_interface_zoom};
