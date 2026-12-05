# Rendering and transparency

The desktop application draws terminal cells and window controls into a
CPU framebuffer. A platform backend presents that image to the desktop.

| Platform or option | Presentation backend |
| --- | --- |
| X11 and XWayland | softbuffer. Transparency requires a depth-32 visual and a compositor. |
| Native Wayland | Shared-memory ARGB buffers. |
| macOS | Core Animation with premultiplied per-pixel alpha. |
| Opaque window with `renderer = "gpu"` | GPU glyph atlas and window surface. Initialization or presentation failure selects the platform CPU presenter. |

`window_opacity` controls the default window background. Text and explicit terminal
background colors stay opaque on the alpha-capable presentation paths.
`chrome_opacity` controls window controls such as the tab strip and footer.

`window_blur` requests a desktop backdrop effect. It depends on the
platform and compositor. An opaque window background hides the backdrop.
See [configuration](config.md),
[macOS](macos.md#window-transparency-and-blur), and [Hyprland](hyprland.md).

On macOS, the default backend keeps the framebuffer between updates. It
copies and converts only the damaged 512 by 128 pixel tiles for Core
Animation. Resize, config changes, and other full repaint requests still
refresh the whole window. This path works with blur enabled or disabled.

## GPU pane renderer

The platform CPU presenter is the default. Set `renderer = "gpu"` to draw opaque terminal windows with a GPU glyph atlas. Glyphs are rasterized once
into an atlas; backgrounds, glyphs, underlines, the cursor, and images are
instanced quads. Only dirty rows upload new instance data. Window chrome
(tabs, sidebar, menus, palette, focus borders) is still drawn by the CPU and
composited over the pane layer. A terminal-only change reuses the chrome
texture without painting or uploading it. Layout changes and overlays can
repaint chrome. Only the changed area of each damage rectangle is uploaded.
A window background image keeps the CPU cell
rasterizer for that frame.

The host tries hardware Vulkan, Metal or DX12, then hardware GL. The device
asks for no optional features, no subgroups, and no memory-budget extension.
Atlas glyphs are uploaded with `write_texture` into an optimal-tiled image.
The surface format and present mode come from what the surface reports.
Pipelines are created at startup. A frame uploads dirty rows only and does
not read the image back. A software adapter can run the GPU pipeline when one
exists. The platform CPU presenter handles fallback, transparency and blur.
On native Wayland the shared-memory path updates damaged regions. Softbuffer
on Wayland copies the previous frame into the back buffer, then posts the
dirty rectangles. For one launch, set `PRISMATTYC_RENDERER=gpu` or
`PRISMATTYC_RENDERER=cpu`.

```bash
cargo run -p prismattyc-host --locked
```

## Native-window tests

The native fixtures under `tests/native/` exercise desktop rendering. Termwright
tests the nested terminal executable; it does not drive desktop windows.
A CPU framebuffer capture does not show the desktop compositor's backdrop.
