# GPUI renderer

The manifest, license, source and benchmark come from
[gpui-pre-wgpu 0.3.13](https://crates.io/crates/gpui-pre-wgpu/0.3.13).
The published crate's SHA-256 is
`7d1505797c4019f72e65ad5a23c585a3acbe6a574531794e5690d083ee19d3c8`.

[The color sprite shader](src/shaders.wgsl) clamps samples to the centers
of the outermost pixels of each tile. Without this, an enlarged cover can
pick up a dark edge or a strip of a neighboring image.

[The renderer](src/wgpu_renderer.rs) shares bind group layouts and render
pipelines across windows on the same [GPU context](src/wgpu_context.rs).
Switching to the mini player and back can reuse them without keeping the
old window's surface, buffers or artwork atlas alive. A different surface
format or alpha blending mode gets its own pipelines. A replacement
device starts with an empty cache.

After a graphics device is lost, the new one shares the old Vulkan
instance. Upstream makes a new instance and then destroys the old one.
NVIDIA's driver then crashes the app on Wayland.

On GPUs with dual-source blending, the subpixel shader module already
includes the standard drawing functions. All pipelines on those devices
share that module so opening a window only parses the common code once.

[The text system](src/cosmic_text_system.rs) scans installed fonts at the
first lookup. The app registers its bundled fonts first, so the
[font warmup](../../src/assets.rs) can do this work while the graphics
driver opens the window. System fonts still load before the bundled
faces, and later additions still invalidate the family cache.

On upgrade, compare the renderer with the original crate and drop any
fixes included upstream. Run the native player cover test and enlarge a
small square cover on Wayland. Its straight edges should stay the same
color as the cover. Check the first and subsequent switches to the
transparent mini player, back to the main window and out of background
playback. Make `device_lost` return true once while the app runs on
Wayland with an NVIDIA GPU, and check that it keeps drawing. Compare
startup time and check the first screen of a queue
with Latin, CJK and Arabic titles. Once all changes are upstream,
remove the patch and refresh the lockfile.
