# Live tab overview cards

Real output from `tests/native/tab-overview-e2e.py`, built from the same
commit in a clean macOS 26 virtual machine and in a Debian container under
Xvfb. The Space has a `ticker` tab that prints a line every 50 ms and stays
hidden while the overview is open. The drive watches the overview for 3
seconds.

| Frame | What it shows |
| --- | --- |
| `macos-release-live.png` | Release build. The ticker card follows its tab. |
| `linux-live.png` | The same on Linux (debug build). |
| `macos-reduced-motion-snapshot.png` | `reduced_motion = true`. The ticker card is the snapshot taken when the overview opened. |

What each run measured in 3 s of ticker output (from the `*-result.json`
files):

| Run | Refreshes | Frames | Ticker card draws | Last frame |
| --- | --- | --- | --- | --- |
| macOS, release | 24 | 23 | 23 | 45 ms |
| macOS, debug | 2 | 2 | 2 | 595 ms |
| Linux, debug | 4 | 4 | 4 | 338 ms |
| macOS, debug, reduced motion | 0 | 1 | 0 | |
| Linux, debug, reduced motion | 0 | 0 | 0 | |

- Refreshes never exceed one per 100 ms. The release run made about eight a
  second; debug runs are limited by their own frame time.
- The window repaints only on a refresh: frames match refreshes, so pane
  output under the overview no longer repaints the window by itself.
- Cards whose tabs did not change are not drawn again (the `build` card's
  draw count stays the same).
- With reduced motion nothing refreshes. Moving the selection takes a new
  snapshot of every card, once.
- Card text stays current: a letter sent to the hidden ticker session while
  the overview is open shows as mail on its card, in both modes.

Every run also passes the slice A checks: one card per tab, name cards for
other Spaces, no pane resized on open, a theme reload renders the selected card
again, arrows, filter, Enter, Escape and the toggle key.
