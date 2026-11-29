# Terminal input and text

## Select and copy text

The host owns selection and clipboard controls. These controls do not modify
the terminal grid. Selection uses absolute history rows so that scrolling
does not change the selected text. A new selection replaces the previous one.
A click without a drag does not leave a one-cell selection.

Double-click to select a word. Triple-click to select a row. Copy removes
trailing spaces from each selected row. The host clears a finished selection
when new child output would make it stale.

Keyboard selection works on the primary screen: Ctrl+Space or Ctrl+2 starts
a selection at the caret, Shift+arrow (and Home/End/PageUp/PageDown)
extends it, and plain arrows keep extending while select mode is on.
Escape cancels.

Full-screen apps (vim, less) own the alternate screen, so ordinary
Shift+arrow and Ctrl+Space keep going to the app. Hold Command (Super) with
those keys to select host-visible text instead: Command+Shift+arrow starts
from the caret and extends, Ctrl+Command+Space marks. Every step needs
Command held; without it keys return to the app. Command+C copies the
selection. On macOS, Ctrl+Command+Space may open the system emoji picker
instead; Command+Shift+arrow always works.

Use the [configuration reference](config.md) for shortcuts and overrides.
Use the [compatibility matrix](fidelity-matrix-v1.md) for supported behaviors
and their regression tests.

## Open hyperlinks

Move the pointer over an HTTP or HTTPS link to show the hand cursor.
The host recognizes URLs in terminal text and named OSC 8 hyperlinks. By
default, click a link to open it. Set `link_click = "modifier"` in
`config.toml` to require Ctrl-click on Linux or Command-click on macOS. Either
way, a click only opens when press and release stay on the same link and move
less than half a cell. A drag selects text, and double- or triple-click selects
a word or line. When an application uses mouse reporting, unmodified clicks
still go to the application; the platform's Ctrl/Command-click opens the link.

## Route mouse input

When application mouse tracking is off, the host handles selection. When
tracking is on, the host sends mouse reports to the application. Hold Shift
to select text through the host while application tracking is on.

Tracking modes 1000, 1002, and 1003 control which events are reported.
Mode 1006 selects SGR coordinates. Unsupported mouse encodings are listed
in the compatibility matrix.

## Represent wide text

A width-two character occupies a leading cell and a continuation cell.
The renderer paints the leading cell once. Copy extracts the character once.
Combining marks belong to the preceding character. Supported emoji clusters
include ZWJ, skin-tone, and regional-indicator sequences. This is not a full
implementation of Unicode grapheme segmentation.

The primary screen reflows when its width changes. Alternate-screen grids
retain grid semantics. Reflow preserves authored spaces, cursor placement,
wide characters, and combining marks within the configured history budget.

## Encode keyboard input

Host shortcuts take priority over application keyboard encoding. Applications
can set, push, pop and query Kitty CSI-u progressive keyboard flags. The
primary and alternate screens keep separate flag stacks. Each stack holds at
most 16 entries. A full terminal reset clears both stacks.

What the flags change depends on the program:

- The terminal (`prismattyc`) encodes keys by all five flags: disambiguate,
  event types (repeat and release), report alternate keys, report all keys,
  and report associated text.
- The desktop app (`prismattyc-host`) keeps the same flag stacks but applies
  only two flags today. With report all keys, Enter is sent as `ESC [ 13 u`
  (`ESC [ 13 ; mod u` with modifiers). With disambiguate, Enter stays legacy,
  and unmodified Home, End and arrow keys keep the CSI form even in
  application cursor mode. Every other key, including Escape and Ctrl+letter,
  uses the legacy xterm encoding. A held key repeats as ordinary presses, and
  the desktop app does not report Kitty repeat or release event types.

The compatibility matrix lists the supported flags and remaining limits.
