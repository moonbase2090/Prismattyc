# Recoverable untitled work for New Window

Status: **plan, not shipped behavior.** This note changes no code. It builds on
[New Window entry points and the shared daemon](new-window-entry-points.md)
and says what New Window should open, how that work is kept and recovered,
and how to build it in small slices.

Base: `origin/main` `b030bc94`. References name the file and function.

## Problem

File > New Window, the Dock menu, Cmd+N / Super+N and the command palette all
call `App::open_window` in the running app. A window opened this way after the
first one gets `StartupWindowPlan { attach: Bare, cache_writer: false }`
(`startup_window_plan`), so its first pane is a **local PTY owned by the app
process**, outside every Space (`mux.space_id` is `None`).

That work is not recoverable:

- **Quit, crash or update loses it.** The shell is a child of the app, not of
  `pmuxd`. Daemon sessions survive all three (handoff, pane-log persistence,
  workspace snapshots); this shell does not.
- **Its layout is not saved either.** `local_views::persist_and_restore`
  returns early unless `host.cache_writer` is set, and only the first window
  is a cache writer. The recipe file name is a hash of the window's layout
  path, which contains the process id and window id, so it would not match
  after a relaunch anyway.
- **It blocks a host restart.** `restart::perform` refuses while any window
  owns blank terminals ("close those terminals before restarting the host").
- **Work started there belongs to no Space.** New Session in that window runs
  `pmux new` with no owner (`session_prompt::spawn_standalone`). Unowned
  sessions survive in the daemon workspace, but no Space lists them, so after
  a relaunch they are found only through the attach picker, and
  `pmux space save` never includes them.
- **`panes` repeats** on every such window (`self.cli.panes`), although the
  config message says it applies at startup only.

A user who presses Cmd+N expects another place to do independent work. Today
that place is the least durable one in the app.

## Goal

New Window opens one fresh daemon session in an untitled, recoverable
container that belongs to that window. Acceptance:

1. Two New Window windows have distinct sessions. Typing, commands, Space
   selection, tabs and focus in one never change the other.
2. Quitting the app, a crash, or an app or server update keeps the work. It can
   be found again from any window after a relaunch, with its scrollback.
3. Saving gives the work a name and keeps the same Space identity and the same
   running sessions. Nothing restarts.
4. Untitled work that is no longer wanted can be discarded, and untitled work
   with nothing left running cleans itself up.
5. There is still exactly one `pmuxd`.

Out of scope here: reusing a window that already shows a Space, explicit
shared views, moving a tab to a new window, and restoring every window on
launch. Those are separate plans.

## Options considered

| Option | Why not |
|---|---|
| **Keep the local shell and save its recipe** for later windows too | The recipe holds only layout and working directories. The running program, its output and its scrollback still die with the app, and a restart is still blocked. It recovers the shape of the work, not the work. |
| **A standalone daemon session with no Space** | It survives quit, but nothing lists it after a relaunch, `space save` skips it, and there is no place to name it or clean it up. It moves the problem rather than solving it. |
| **An ordinary named Space** (`Untitled 3`) per window | Recoverable, but every Cmd+N adds a permanent Space that the user never asked for. The Space list fills with clutter, and cleanup is manual `space rm`. |
| **Open the focused window's Space** in the new window | The new window then shows the same sessions as the old one. That is a shared view, which should be an explicit action, not the default. It is not independent work. |
| **A new daemon per window** | Excluded: one shared daemon is a fixed product constraint. |

## Recommended approach: draft Spaces

A **draft Space** is an ordinary Space file with one more field:

```json
{ "id": "…", "draft": true, "sessions": [ … ], … }
```

Everything that already works for Spaces works for drafts: a stable `id`,
session ownership (`space_id` on each daemon session), daemon autosave
(`space_autosave`), the per-window view, rename, update handoff and pane-log
persistence. The `draft` flag changes only how the Space is named, listed and
cleaned up.

- **Create.** New Window asks the daemon to create a draft with one fresh
  session: `pmux space create --draft [--cwd DIR]`. The daemon picks the
  next free name, `Untitled`, `Untitled 2`, …, under the same lock that
  serializes Space saves and moves, writes the file and spawns the session,
  and prints the name, id and session id. The new window opens as a view of
  that Space with the session attached (the path `restart::reopen` already
  uses: a view file plus attach targets), and the prompt takes keyboard
  focus.
- **Inherit.** The session starts in the working directory of the pane that
  was focused when New Window ran, if that pane is local, the directory
  exists and is readable. Otherwise it starts in the home directory. It runs
  the configured shell, like any new session.
- **Save.** "Save Space…" on a draft asks for a name and runs
  `pmux space rename`, which already keeps the identity and live sessions and
  rejects an existing name. Rename of a draft also clears `draft`. Nothing
  restarts.
- **Discard.** "Discard…" on a draft ends its sessions and deletes the file,
  after a confirm that names what is still running there. It is refused for a
  Space that is not a draft. Whether a prompt looks idle is never taken as
  permission.
- **Clean up.** The daemon deletes a draft that owns no live session: at
  start, and when the last session of a draft exits. A draft with a live
  session is never deleted without the user.
- **Older apps.** An app that does not know `draft` ignores the field and
  shows the draft as a normal Space named `Untitled`. Nothing is lost.

## What the user sees

- Cmd+N (and File > New Window, the Dock menu, the palette) opens a window
  titled `Untitled` with one prompt, focused, in the directory they were
  working in. The sidebar shows it under **Untitled** with a draft mark.
- New Session, splits and new tabs in that window join the draft, so the
  work stays together.
- Closing the window keeps the work running, as it does for every Space.
  There is no prompt.
- After Quit, a crash or an update, the drafts are listed under **Untitled**
  in the sidebar and the Space picker of any window, with their scrollback.
  Opening one shows its sessions where they left off.
- **Save Space…** turns `Untitled 2` into `notes` in place. **Discard…**
  removes it after saying what will stop.
- `pmux space ls` marks drafts. `pmux space catalog` adds `"draft": true`,
  a new field in the versioned JSON that existing readers ignore.
- The first window on launch and Settings are unchanged. Blank terminals
  (Blank Split) are unchanged and remain local by choice.

## Failure cases

| Case | Behavior |
|---|---|
| `pmuxd` is down or not answering when New Window runs | Open the window with a local shell, as today, and a one-line notice that this window is not kept after Quit. No draft is created. |
| Session spawn fails (fork error, out of open files) | The daemon writes no draft file, or deletes it before replying. The app falls back as above and shows the error. |
| The Space file cannot be written (disk full, unreadable Spaces folder) | Same fallback. The error names the folder. |
| Crash after the file is written and before the session spawns | The draft has no live session, so cleanup at the next daemon start removes it. |
| The inherited directory is gone or unreadable | Start in the home directory. No error. |
| Save with a name already in use | Refused by `space rename`, as today. The draft keeps its name. |
| `space rm` or `space clear` on a draft | Same as for any Space. `space clear --keep` does not keep drafts unless named. |
| The same draft is opened in two windows | It follows whatever the explicit shared-view plan decides. This plan never does it by itself. |
| Many drafts pile up | Only drafts with nothing running are removed by themselves. The **Untitled** group shows a count, so the user can see them. |
| Windows | Sessions run in pane holders that outlive the server, so drafts behave as on macOS and Linux. The in-process window is not affected by the single-instance path in the entry-point note. |

## Test and proof plan

Every test below must fail on `main` before its slice lands.

- **Data model.** A `SavedSpace` with and without `draft` round-trips. An
  old file reads as `draft: false`. A file written with `draft` reads in the
  current parser.
- **Names.** Draft names skip names in use and fill gaps. A name never
  collides with a non-draft Space.
- **Create, with a private `PMUX_SOCKET`.** `space create --draft` writes one
  draft owning one live session. Killing the client leaves both. A daemon
  restart keeps both.
- **Save.** Rename keeps `id` and the session ids and clears `draft`.
- **Cleanup.** A draft whose last session exits is deleted, and a draft with
  a live session survives a daemon restart. Discard refuses a normal Space.
- **Window.** In the Linux real-window harness (`render_window_tests`), a New
  Window action opens a second window whose focused pane is a daemon session
  owned by a draft, with a session id different from the first window's.
  Text written to one pane does not appear in the other. There is one `pmuxd`
  pid. Today the second window's pane is local, so this fails on `main`.
- **Fallback.** With the daemon unreachable, New Window still opens a window
  with a local shell and the notice.

Clean-VM proof, on a disposable macOS VM and a clean Linux VM, with a private
`PMUX_SOCKET`:

1. Launch, press Cmd+N twice. Record the `pmuxd` pid and `pmux space ls`. Expect
   two drafts and one daemon.
2. In one draft run `sleep 600` and `echo marker-a`. Quit the app.
3. Relaunch. Open the draft from **Untitled**. Expect `marker-a` in scrollback
   and `sleep 600` still running.
4. Save it as `notes`. Expect the same id in the Space file and the same
   session id in `pmux ls`.
5. Exit the shell in the other draft. Expect that draft to be gone.
6. Discard a third draft that still runs something. Expect the confirm to name
   it, then the session gone.

Record screenshots of steps 1, 3 and 6 for the owner.

## Slices

Each is one PR for one seat, in order. Each ships on by default.

1. **Draft Spaces in the multiplexer** (trunk: data model and CLI). Add the
   `draft` field, `pmux space create --draft [--cwd DIR]` with name
   allocation, the draft mark in `space ls` and `space catalog`, and clearing
   `draft` on rename. Tests: data model, names, create, save.
2. **Draft cleanup and discard** (trunk: daemon lifecycle and CLI). Remove
   drafts with no live session at daemon start and when the last session
   exits. Add `pmux space discard NAME`, refused for non-drafts. Tests:
   cleanup and discard.
3. **New Window opens a draft** (trunk: host startup path). For later
   in-process windows, replace the bare plan with a draft: create it through
   slice 1, open the window as its view, inherit the directory, and fall back
   to a local shell with the notice when the server is unavailable. Later
   windows stop using `panes`. Tests: window and fallback.
4. **Untitled in the sidebar and Space picker** (visual, owner sees it
   first). Group drafts under **Untitled** with a count, and add **Save
   Space…** and **Discard…** to the draft's menu. Screenshots before and
   after.
5. **Proof and docs** (docs). Run the clean-VM proof above on macOS and
   Linux, record it under `docs/proof/`, and update `docs/mux-cli.md` and the
   entry-point note.

Slices 1 and 2 can run in parallel. Slice 3 needs slice 1. Slice 4 needs
slices 1 and 2.

## Open questions for the owner

1. **Names.** `Untitled`, `Untitled 2`, … (recommended), or a date such as
   `Untitled Dec 3`?
2. **Relaunch.** Drafts are listed under **Untitled** after a relaunch
   (recommended), or should their windows reopen by themselves? Reopening
   every window is a broader launch policy and is left to the window
   lifecycle plan.
3. **Close.** Closing a draft window keeps its work without asking
   (recommended, same as every Space), or should it ask Save / Discard /
   Keep?
