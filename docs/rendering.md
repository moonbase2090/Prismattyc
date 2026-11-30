# Rendering and transparency

The desktop application draws terminal cells and window controls into a
CPU framebuffer. A platform backend presents that image to the desktop.

| Platform or option | Presentation backend |
| --- | --- |
| X11 and XWayland | softbuffer. Transparency requires a depth-32 visual and a compositor. |
| Native Wayland with transparency | Shared-memory ARGB buffers. |
| macOS | Core Animation with premultiplied per-pixel alpha. |
| Default | GPU pane renderer (Vulkan, Metal, or DX12, then GL). Softbuffer if no adapter is available. `renderer = "cpu"` keeps the CPU rasterizer. |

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

Terminal cells are drawn on the GPU by default. Glyphs are rasterized once
into an atlas; backgrounds, glyphs, underlines, the cursor, and images are
instanced quads. Only dirty rows upload new instance data. Window chrome
(tabs, sidebar, menus, palette, focus borders) is still drawn by the CPU and
composited over the pane layer. A window background image keeps the CPU cell
rasterizer for that frame.

The host tries a Vulkan, Metal, or DX12 adapter, then GL, then the softbuffer
CPU path when no adapter or device can be created. Set `renderer = "cpu"` to
keep the CPU rasterizer. `PRISMATTYC_RENDERER=cpu` does the same for one launch.

```bash
cargo run -p prismattyc-host --locked
```

## Native-window tests

The native fixtures under `tests/native/` exercise desktop rendering. Termwright
tests the nested terminal executable; it does not drive desktop windows.
A CPU framebuffer capture does not show the desktop compositor's backdrop.
