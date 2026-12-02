# Spaces sidebar hover follow

Headless presented frames from the production sidebar painter at 3395a7e6afff36eb673c6a82ec99bab0db51ffd7.

Sequence:

1. `01-hover-row-a.png` — pointer over row A (work): hover fill is on work. The selected session (default) is unchanged.
2. `02-hover-row-b.png` — pointer moves to row B (lab): hover fill follows to lab; work is no longer filled.
3. `03-hover-cleared.png` — pointer leaves the column: hover fill is cleared; the selected session is unchanged.

Host damage from `compose_frame_damage` on the hover boxes is not a full-window repaint:

- move A to B: two 256×24 row boxes (the previous and current hover rows)
- leave B: the last 256×24 row box

Pixel diffs stay inside those rows. See `status.txt`.
