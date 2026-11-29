# Tab overview

Real output from `tests/native/tab-overview-e2e.py`. A private pmux server
runs a Space named `work` with four tabs: a build log, a log stream, a split
with code and notes, and a shell. A second Space, `other`, is not open in the
window. Each frame is the app's own presented frame, saved once the scrim
behind the overview has finished fading in.

| Frame | What it shows |
| --- | --- |
| `macos-1-before.png` | The `work` Space before the overview opens. |
| `macos-2-overview.png`, `linux-2-overview.png` | Ctrl+Shift+G. Every tab is a card. The current tab is selected and drawn as a scaled-down render. The other tabs are cell minimaps, and the split shows both panes. Spaces without a live view are name cards. |
| `macos-2b-theme-reloaded.png` | The config switched to the light theme while the overview was open. The selected card is rendered again in the new theme, not reused from the cache. |
| `macos-3-moved.png` | Right arrow. The selection and the scaled-down render move to `build`. |
| `macos-4-filtered.png`, `linux-4-filtered.png` | Typing `lo` leaves one card, which fills the panel. |
| `macos-5-opened-logs.png` | Enter opened `logs`, and the overview closed. |

Checks run in each drive (see `*-result.json`):

- The overview has one card per tab and a name card for each other Space.
- The current tab is selected. Only the selected card is a true render.
- Opening the overview resized no pane: the pane content rectangles match
  the ones before it opened.
- A theme reload while it is open renders the selected card again, and so
  does switching back (`true_renders` in render status goes up each time).
- Arrows move the selection, typing filters, and Enter opens the chosen tab.
- Escape and Ctrl+Shift+G both close it and leave the tab in front unchanged.

macOS ran in a clean macOS 26 virtual machine and Linux under Xvfb, both
debug builds. In a release build in the same virtual machine, a frame that
renders the selected card from scratch took about 28 ms, against about 20 ms
for a full frame with the command palette open. Frames with nothing new reuse
the cached render.
