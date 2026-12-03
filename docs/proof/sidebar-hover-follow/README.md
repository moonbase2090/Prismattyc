# Spaces sidebar hover follow

Headless presented frames from the production sidebar painter in the reviewed pull request source.

This revision was built and exercised from a source snapshot of this branch in a fresh Debian bookworm container (Linux aarch64) running inside a Linux virtual machine, with rustc 1.90.0 (the CI toolchain), aarch64-unknown-linux-gnu, and pkg-config, libfontconfig1-dev, and libfreetype6-dev. No earlier build of this revision was present. The command sets `PRISMATTYC_PROOF_REVISION` to `git rev-parse HEAD` of the tree under test, so the generated status records that SHA. A commit cannot contain its own SHA, so the checked-in `status.txt` shows the variable; the pull request comment for each head shows the generated value. Without the variable it records `unknown`. The command and its output are in `commands.txt`. The test `sidebar_hover_highlight_follows_and_clears_in_presented_frames` is in the reviewed source. A plain `cargo test` run asserts the highlight and damage without writing files. See `status.txt` for host status and damage rects.

Sequence:

1. `01-hover-row-a.png` — pointer over row A (work): hover fill is on work. The selected session (default) is unchanged.
2. `02-hover-row-b.png` — pointer moves to row B (lab): hover fill follows to lab; work is no longer filled.
3. `03-hover-cleared.png` — pointer leaves the column: hover fill is cleared; the selected session is unchanged.

Host damage from `compose_frame_damage` on the hover boxes is not a full-window repaint:

- move A to B: two 256×24 row boxes (the previous and current hover rows)
- leave B: the last 256×24 row box

Pixel diffs stay inside those rows.
