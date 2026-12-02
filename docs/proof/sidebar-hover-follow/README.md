# Spaces sidebar hover follow

Headless presented frames from the production sidebar painter at 535a9d264bd80552ade6a04add94bc4f335e4fee.

This exact revision was built and exercised in a clean Linux environment: Debian bookworm, rustc 1.90.0 (the CI toolchain), aarch64-unknown-linux-gnu, with pkg-config, libfontconfig1-dev, and libfreetype6-dev. The command and its output are in `commands.txt`. The test `sidebar_hover_highlight_follows_and_clears_in_presented_frames` is in the reviewed source. A plain `cargo test` run asserts the highlight and damage without writing files. See `status.txt` for host status and damage rects.

Sequence:

1. `01-hover-row-a.png` — pointer over row A (work): hover fill is on work. The selected session (default) is unchanged.
2. `02-hover-row-b.png` — pointer moves to row B (lab): hover fill follows to lab; work is no longer filled.
3. `03-hover-cleared.png` — pointer leaves the column: hover fill is cleared; the selected session is unchanged.

Host damage from `compose_frame_damage` on the hover boxes is not a full-window repaint:

- move A to B: two 256×24 row boxes (the previous and current hover rows)
- leave B: the last 256×24 row box

Pixel diffs stay inside those rows.
