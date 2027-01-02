# GPUI on Windows

The manifest, license, build script and source come from
[gpui-pre-windows 0.3.13](https://crates.io/crates/gpui-pre-windows/0.3.13).
The published crate's SHA-256 is
`1831c6841cd0928c5a7e6ac8c7610cb3eed6e0a2257f62bffab9a12184b8f4f3`.

[The text system](src/direct_write.rs) places each run where DirectWrite
puts it and draws right-to-left runs from their right edge. Upstream draws
every run left to right, which spells Hebrew and Arabic words backwards.
A line whose first letter is Hebrew or Arabic also reads from the right,
as it does on Linux and macOS.

On upgrade, search for "2024 שלום" and "فيروز" on Windows and compare them
with a browser. Remove the patch and refresh the lockfile once upstream
draws both correctly.
