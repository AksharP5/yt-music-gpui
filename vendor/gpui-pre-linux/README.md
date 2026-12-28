# GPUI on Linux

This is the manifest, license and source from [gpui-pre-linux 0.3.13](https://crates.io/crates/gpui-pre-linux/0.3.13).
The crate archive's SHA-256 is `61235d40538557c44d3dff166b9984cd1d94824f71e6695f19bcc55b5dee7fa0`.

Only [the Wayland client](src/linux/wayland/client.rs) differs. It adapts
[GPUI's keyboard fix](https://github.com/zed-industries/gpui/commit/13834dd463e3230d06e3cccbdd85d4ef6f0c7e49)
so opening the player with a missing or late keymap no longer aborts.

When upgrading to a GPUI version with the fix, remove this directory and
the Cargo patch, refresh the lockfile and run `bin/test-wayland` on the new build.
