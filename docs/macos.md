# macOS port

Linux remains the supported claim ([fidelity-matrix](fidelity-matrix-v1.md)).
This page is the inventory for a compile-and-dogfood macOS path. It is **not**
a product-support claim and not a §5.6 gate.

## Child terminfo

The app bundles its terminal database in `Contents/Resources/terminfo` before
signing. New child shells receive `TERMINFO` pointing at that database and
`TERMINFO_DIRS` with the database prepended, retaining inherited search paths
and the ncurses default search marker. No `~/.terminfo` installation is needed.
Standalone executables materialize the same entries under
`${XDG_DATA_HOME:-$HOME/.local/share}/prismattyc/terminfo`.
`PRISMATTYC_TERMINFO` remains an explicit override.

| Layout | Format | Reader |
|--------|--------|--------|
| `p/` | Full entries, including extended capabilities | Linux and Homebrew ncurses |
| `70/` | 16-bit entries, below 4,096 bytes | macOS system ncurses |

The portable source caps `colors` and `pairs` at 32,767 and omits extended
capabilities; truecolor entries retain standard RGB `setaf`/`setab` sequences.
The database includes the three `prismattyc-*` color profiles and their legacy
aliases. Regenerate portable source and compiled entries with
`python3 scripts/generate-portable-terminfo.py` after changing the full database;
review the capability diff before packaging.

On a fresh Mac with no user terminfo, open a new shell in the installed app and
run `/usr/bin/infocmp "$TERM"`, `/usr/bin/tput colors`, and `/usr/bin/tput clear`.
Repeat with Homebrew ncurses if installed. This native check is required in
addition to the Linux container regression; newer Linux ncurses cannot prove
Apple's older reader compatibility. Installation must bundle resources before
code signing and notarization. Do not modify a signed app after installation.
For remote sessions, see [SSH terminal setup](ssh.md#terminal-database-on-the-remote).

## What already works (unix, not Linux-specific)

- PTY spawn via `portable-pty`
- Unix-domain control socket + `chmod 0600`
- rustix termios / poll / signals
- winit window with alpha-capable Core Animation presentation (Cocoa)
- Nested `prismattyc` VT host
- Mux `stop`/`up` argv match via `procinfo` (`KERN_PROCARGS2` on Darwin). Inode proof stays Linux-only; 0600 socket remains the gate
- Mux attach scan (`ls`/`doctor`/`kick`) via `procinfo::pids` + `cmdline`
- InjectMail agent detect via `procinfo::cmdline` / `children_of`
- Host split cwd via `procinfo::cwd_of` (`proc_pidinfo` on Darwin). OSC 7 still preferred
- Host child-exit wait via `kill(pid, 0)` on non-Linux
- Host clipboard via default `arboard` (Cocoa pasteboard)

## Window transparency and blur

The default macOS presenter keeps per-pixel alpha. `window_opacity` controls
the window ground and default cell backgrounds. Text and explicit cell
backgrounds remain opaque. `chrome_opacity` controls the tab strip and footer.
It defaults to `window_opacity`.

The native title bar uses AppKit's system chrome behind its title and traffic
lights. On recent macOS that chrome is the system glass material when the window
is opaque. When `window_opacity` is below `1.0` or `window_blur` is enabled, an
opaque system-colored fill is kept behind the title bar so the desktop does not
show through (#22 / #23). These opacity settings apply to the content and host
chrome; they do not make the native title bar transparent. Switching between
opaque and translucent settings by hot reload preserves the tile presenter.

Set `window_opacity` below `1.0` to see the desktop through the window.
Set `window_blur = true` to blur that backdrop with AppKit. An opaque ground
covers the blur. These settings apply through config hot reload, including
when the window starts fully opaque. They do not use `NSWindow.alphaValue`
to fade text or window decorations.

```toml
window_opacity = 0.75
chrome_opacity = 0.9
window_blur = true
```

The optional GPU presenter does not carry per-pixel alpha. Use the default
presenter for these settings.

### Check transparency changes

Run these checks in a logged-in macOS desktop session.

1. Build the host and mux binaries.

   ```bash
   cargo build --locked -p prismattyc-host -p prismattyc-mux
   ```

2. Check tile positions, retained images, window opacity, blur, and resize.

   ```bash
   cargo run -p prismattyc-host --example macos_present_probe --locked
   ```

   The probe maps each tile back into view coordinates. It checks that a
   partial update replaces only the damaged tile image. To check that the
   probe detects the old coordinate error, run this negative control. It
   must fail a tile position assertion.

   ```bash
   PRISMATTYC_PROBE_OLD_TILE_FRAMES=1 cargo run -p prismattyc-host --example macos_present_probe --locked
   ```

3. Check config hot reload and terminal colors in a private session.
   Use a new output directory for each run.

   ```bash
   python3 tests/native/macos-alpha-e2e.py --bins target/debug --out build/macos-alpha-check
   ```

The private-session fixture saves CPU framebuffer captures. It checks that
text and explicit backgrounds retain their colors as opacity changes.
These captures do not show the composited desktop blur. Check the backdrop
in the native window, or use a desktop capture with Screen Recording access.
Also check a cold start with a saved Space in a large window. The complete
"Restore last space?" dialog must appear in order. Check ordinary terminal
output and resize for displaced bands or clipped rows.

## Linux-only today

| Area | Mechanism | macOS plan |
|------|-----------|------------|
| Mux socket inode proof | `/proc/net/unix` + `/proc/<pid>/fd` | skipped; 0600 socket remains the gate |
| Control peer uid | `SO_PEERCRED` | already skipped; 0600 + private runtime dir |
| Desktop icon | `install-prismattyc-host-desktop.sh` | Linux: full-bleed dark squircle [`assets/brand/prismattyc-icon-tile.svg`](../assets/brand/prismattyc-icon-tile.svg). macOS: SVG master [`assets/brand/macos/prismattyc.svg`](../assets/brand/macos/prismattyc.svg); Dock tile from `png/prismattyc-tile-1024.png` at runtime; `scripts/install-prismattyc-host-macos.sh` builds `.icns` for `Prismattyc.app` |
| Hive supervisor environ | hived reads `/proc/pid/environ` | Hive-side; not a Prismattyc blocker |

## Out of this first slice

- GitHub Actions `macos-latest` job (billing + Apple SDK)
- App bundle, notarization, Sparkle
- Windows
- Claiming `prismattyc-classic/*` on Darwin

## Keybindings that macOS steals

macOS binds **Control-F2…F8** to “move focus to menu bar / Dock / window / …”.
Those events often never reach `prismattyc-host`, so **Ctrl+Shift+F2…F8** even-layout
chords look dead.

Use one of these instead (same layouts as Linux Ctrl+Shift+Fn):

| Layout | Linux / Windows | macOS |
|--------|-----------------|-------|
| 2 columns | Ctrl+Shift+F2 | **Cmd+Shift+F2** or **Ctrl+Alt+2** |
| 3 columns | Ctrl+Shift+F3 | **Cmd+Shift+F3** or **Ctrl+Alt+3** |
| 2×2 quadrants | Ctrl+Shift+F4 | **Cmd+Shift+F4** or **Ctrl+Alt+4** |
| n columns | Ctrl+Shift+F5…F9 | **Cmd+Shift+F5…F9** or **Ctrl+Alt+5…9** |

**Ctrl+Shift+1…9** still select tabs. Do not reuse those digits for layout.

To keep the Linux chords, turn off the system shortcuts in
**System Settings → Keyboard → Keyboard Shortcuts → Keyboard**.

## App bundle and notarization

A local ad-hoc `Prismattyc.app` is the macOS dogfood host. `prismattyc update --host`
runs [`scripts/install-prismattyc-host-macos.sh`](../scripts/install-prismattyc-host-macos.sh),
which writes `~/Applications/Prismattyc.app`. The bundle contains
`prismattyc-host`, `pmux`, `pmuxd`, and `pmux-attach` under `Contents/MacOS`,
so Finder and Dock launches do not depend on the shell `PATH`. The terminal
installer and its database live under `Contents/Resources`. The installer
builds the mux helpers from the same checkout as the app release. It refreshes
all four executables in other existing copies (`/Applications`,
`target/Prismattyc.app`, Spotlight). `cargo install` updates the separate
executables under `~/.cargo/bin` only.
Quit Prismattyc.app (Cmd+Q) and reopen it from the Dock after an update, or the
old image stays in memory.

A published build updates from the app menu or with `pmux update` and
`prismattyc update`. The updater checks the universal zip against
`SHA256SUMS-macos`, verifies Developer ID Team ID `S24C53PD3Y`, and checks
Gatekeeper notarization before replacing `Prismattyc.app`. It keeps the
previous verified bundle for `pmux update --rollback`. The app menu updates
the host through the safe restart path and reconnects saved pmux views. A
daemon with live sessions stays up; its restart waits until it is safe.
When the app folder is not writable, the updater stops and explains how to
move the app to `~/Applications` or retry with the required rights. A first
install uses `/Applications` when writable, and `~/Applications` otherwise.
Automatic checks are enabled by default. Turn them off in the app menu or set
`automatic_update_checks = false` in `config.toml` to opt out.

On first launch and after an app update, Prismattyc links the bundled
`Contents/MacOS/pmux` into `/usr/local/bin` when it can add the link there.
Otherwise it tries `~/.local/bin`. Prismattyc does not edit shell profiles. If
another `pmux` earlier on `PATH` shadows the app link, the host prints the
path and recovery steps. For an older Cargo install, run
`cargo uninstall pmux`, then open a new terminal.
`pmux uninstall` removes only the link that Prismattyc created; it leaves
manual links and separate Cargo installs in place.

To create the link yourself, use the app path and bin directory that apply to
your install. This example uses `/Applications` and `~/.local/bin`:

```bash
mkdir -p ~/.local/bin
ln -s /Applications/Prismattyc.app/Contents/MacOS/pmux ~/.local/bin/pmux
```

The app menu checks for a release on launch and daily when automatic checks
are enabled. Manual checks remain available when automatic checks are off.

### Signing vs. notarization

- **Code signing** proves author identity. It uses a Developer ID Application
  certificate from the Apple Developer Program.
- **Notarization** is Apple's automated malware scan of a signed app. Apple
  returns a ticket. Gatekeeper trusts that ticket.

The two are separate steps. Signing alone still triggers a Gatekeeper warning
on other Macs. Notarization removes that warning.

### Local dogfood (no membership, no notarization)

An unsigned or ad-hoc-signed `.app` runs on the build machine. On another Mac
it needs one manual approval:

```bash
# ad-hoc sign (no certificate)
codesign --force --deep --sign - Prismattyc.app
# clear the quarantine flag on a downloaded copy
xattr -dr com.apple.quarantine Prismattyc.app
```

Right-click > Open also bypasses the first-launch block once.

### Distribution pipeline (when required)

Prerequisites:

1. Apple Developer Program membership ($99/year).
2. A **Developer ID Application** certificate installed in the login keychain.
3. An app-specific password or App Store Connect API key for `notarytool`.

Per-release steps:

```bash
# 1. Universal binary
lipo -create -output prismattyc-host \
  target/aarch64-apple-darwin/release/prismattyc-host \
  target/x86_64-apple-darwin/release/prismattyc-host

# 2. Assemble Prismattyc.app (Info.plist, Resources/prismattyc.icns, MacOS/prismattyc-host)

# 3. Sign with hardened runtime + secure timestamp
codesign --force --deep --options runtime --timestamp \
  --sign "Developer ID Application: <NAME> (<TEAMID>)" Prismattyc.app

# 4. Notarize (zip first; notarytool wants an archive)
ditto -c -k --keepParent Prismattyc.app Prismattyc.zip
xcrun notarytool submit Prismattyc.zip \
  --apple-id <APPLE_ID> --team-id <TEAMID> --password <APP_PASSWORD> --wait

# 5. Staple the ticket for offline validation
xcrun stapler staple Prismattyc.app

# 6. Verify Gatekeeper acceptance
spctl -a -vvv Prismattyc.app
```

Entitlements: the hardened runtime does not block `fork`/`exec` or PTY use, so
Prismattyc needs no special entitlement for child processes. Add entitlements only
for JIT or unsigned executable memory, which Prismattyc does not use.

## Validate a source build

On a Mac with Rust 1.90 or newer, run:

```bash
cargo test --workspace --locked -- --test-threads=1
cargo run -p prismattyc-host --locked
```

Use the native checks in [the native test guide](../tests/native/README.md) to verify
window rendering and restart behavior.

## Keystroke-to-paint latency

`scripts/mac-key-latency.sh [SAMPLES] [PROGRAM...]` measures a typed key on a
real display. It opens a real window with a private `HOME`, posts real key
events to it (the terminal running the script needs Accessibility permission),
and prints p50, p95 and max per stage. The host prints one line per key when
`PRISMATTYC_KEY_TRACE=1`; the variable is off by default.

| Stage | From | To |
|-------|------|----|
| `input_to_write_us` | key event reaches the host | bytes handed to the child writer |
| `write_to_echo_us` | bytes handed over | the echo is drained from the child |
| `echo_to_frame_us` | echo drained | the frame that carries it starts |
| `frame_to_commit_us` | frame starts | the frame is committed to the window |

`frame_to_commit_us` splits further into `raster_us` and `present_us`;
`present_us` is `write_us` (copy and premultiply the dirty tiles, build the
images) plus `commit_us` (the Core Animation transaction). `total_us` ends when
the commit returns. A second line, `key-visible`, follows it with
`commit_to_visible_us` and `input_to_visible_us`: the host arms a display link
at commit and stamps the target time of the first refresh after it. That is
the earliest refresh that can show the frame, so the figure is a lower bound:
a commit close to the refresh deadline can land one refresh later (8.3 ms at
120 Hz). Panel scan-out adds a little after it. The display link needs macOS 14;
on older systems the stamp is skipped and the `key-trace` line still prints.
The summary prints how many samples had a `key-visible` line.

The script measures the main display's refresh rate with a display link and
prints it first. Treat 120 Hz numbers as valid only when it reports 120.

## Frame pacing and republished tiles

The tile presenter keeps a copy of what the layers show and republishes only
the damaged tiles whose pixels changed. The pane border ring is repainted on
every frame, so one typed character used to damage about twenty tiles; it now
republishes one or two. `changed_tiles` in the key trace is the republished
count and `dirty_tiles` is what the rasterizer damaged.

On macOS the host paints at most once per refresh interval while output keeps
arriving: 8.3 ms on a 120 Hz display, 16.7 ms on 60 Hz, read from the display
the window is on. A frame that follows idle time, including an animation frame
a moment earlier, paints at once, so a typed key never waits for a frame
boundary. The throttle starts only when the last two paints were less than two
intervals apart.
