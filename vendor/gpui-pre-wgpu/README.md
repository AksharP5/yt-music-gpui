# GPUI renderer

The manifest, license, source and benchmark come from
[gpui-pre-wgpu 0.3.13](https://crates.io/crates/gpui-pre-wgpu/0.3.13).
The published crate's SHA-256 is
`7d1505797c4019f72e65ad5a23c585a3acbe6a574531794e5690d083ee19d3c8`.

[The color sprite shader](src/shaders.wgsl) clamps samples to the centers
of the outermost pixels of each tile. Without this, an enlarged cover can
pick up a dark edge or a strip of a neighboring image.

On upgrade, compare the renderer with the original crate. Once upstream
handles the edges, remove this patch and refresh the lockfile. Run the
native player cover test and enlarge a small square cover on Wayland.
Its straight edges should stay the same color as the cover.
