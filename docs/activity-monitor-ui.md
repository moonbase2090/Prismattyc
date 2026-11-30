# Activity monitor UI

![The monitor reading two private daemons: overview, timeline, filter, an outage on windows, live resizes through every tier, keys, and the light theme](media/activity-monitor/activity-monitor.gif)

The activity monitor is a terminal app for a person watching agent seats on more than one machine. Its job is to answer three questions in a glance from a narrow side pane: who needs me, who is stuck or failing, and what has this seat been doing. It reads the experimental activity feed in [agent-activity-feed.md](agent-activity-feed.md) and shows host, seat, event kind, source, sequence and timing, plus bounded hook summaries: tool name, relative file label, redacted command, duration and exit status. It does not show prompts, file contents, terminal output, tool responses or mail bodies. Run and event hashes are hidden by default and can be toggled with `i`.

## Direction

The monitor speaks the same status language as Prismattyc's own chrome. In the Graphite pane chips, green means working, amber means waiting on you and coral means attention. The monitor uses those three colors for the same meanings, so a seat looks the same here as its pane does in the sidebar. Everything else stays quiet: the default terminal background (so pane transparency still shows through), one hairline color, muted secondary text and no boxes around rows.

The monitor puts its visual weight in one place: a lane for each seat. A lane is a strip of time bins that runs from the left edge of its column to now, with each bin colored by the seat's state and as tall as the activity in that bin. A run of tool calls rises as a ridge. A seat waiting on you leaves a flat amber line, and a stopped seat leaves nothing. Lanes give the overview. The timeline groups events by a known task or ticket, then shows available tool, file, command, duration and status details.

| Role | Dark | Light | Source |
| --- | --- | --- | --- |
| Working | `#4cc98a` | `#1f8a55` | Graphite working dot |
| Waiting | `#f2b84b` | `#b87a0a` | Graphite unseen/needs-you |
| Failed | `#ff7a6b` | `#c2392b` | Graphite attention |
| Stopped | `#7d8594` | `#8a929e` | Between muted text and hairline |
| Text / muted | `#e6e9ee` / `#a3abb8` | `#1f2329` / `#5b6472` | Graphite text |
| Selection / focus | `#1c2330` / `#5aa2ff` | `#eaf1fc` / `#2f6fd0` | Focused title row / focus color |
| Hairline | `#262a32` | `#d5d9df` | Graphite hairline |

Shape carries state as well as color, so the states stay distinct without color: `●` working, `◆` waiting, `○` idle, `!` stuck, `✕` failed, `■` down, `–` no agent and `·` no state yet. `–` no agent means the pmux session is alive but no agent process runs under its shell (the agent exited); it is counted in the header only when a row has it. `○` idle means an agent is running and waiting for input, including one that finished its turn and waits for mail. `!` stuck means a turn started (a tool, command or edit began) and neither an event nor pane output has followed for five minutes. A seat that never reported a turn is idle, not stuck. The row for events that name no seat (`unknown`) disappears five minutes after its last event. The theme follows the terminal background reported by the probe and falls back to dark. `--theme light|dark` overrides it.

## State

One rule turns a seat's evidence into its state, whatever the seat's source. The row mark, the header counts, the filters and the end of the seat's lane all read that one state, so they cannot disagree. The evidence is:

- **Presence**: what the source says about the seat's process. pmuxd's session snapshot says whether the session is live, whether its shell owns the terminal (no agent), or whether it is gone. A seat named only by events has no presence evidence.
- **The last report**: the newest state-bearing event. Mail never sets a state. Once a session snapshot vouches for the seat, pmuxd's own runtime events give way to it.
- **Progress**: the newer of the last event and the last pane output pmuxd saw.

pmuxd's snapshot also carries its own coarse verdict, which calls an agent stuck after five minutes without pane output. The monitor uses that verdict only as presence evidence. A seat whose hooks keep reporting while its pane stays quiet is working, not stuck.

| State | Rule |
| --- | --- |
| Down | The session is gone, or a seat named only by events last reported `stopped` or `session_finished` |
| No agent | The session is live and its shell owns the terminal |
| Failed | The last report is `tool_failed`, `command_failed`, `edit_failed` or `test_failed` |
| Working | The last report is `working`, `turn_started`, any `*_started`, `*_finished` or `test_passed`, and there was progress within five minutes |
| Stuck | The same turn in flight, with no progress for five minutes |
| Waiting | The last report is `waiting`, `turn_finished` or `session_started` (a new session waits for its first prompt), and there was progress within five minutes |
| Idle | The same finished turn after five minutes without progress: the agent waits for mail |

A live session with no usable report (no hooks, or a hook session that ended while the session lives on) is judged by its pane output alone. It is working while output is under a minute old, waiting for the next four minutes, then idle. A session that never printed is idle. A seat named only by events, with nothing but mail, has no state yet.

Time moves the state as well as events do. On every poll the monitor re-applies the rule at the source's clock: the newest snapshot or event time that host reported, plus the viewer's time since the monitor learned it. A poll that brings nothing new still moves that clock on, and a later report never moves it back. So a turn left open becomes stuck even when nothing else about the seat changes, and ages from a host with a different clock stay consistent. A state that time brings dates from the moment its quiet period ran out, not from when the monitor noticed, so the lane and the details header (`stuck for 1m`) show when it happened.

Failed stays until the seat reports something else. `*_finished` means an operation ended, so the timeline never shows it as a success. Only `test_passed` gets a check mark.

The event column shows the report the state comes from: the last report described above. A seat with none says `no events`. The column never echoes pmuxd's snapshot verdict or its runtime events for a seat the snapshot vouches for, so it cannot contradict the row's mark. The age is the time since the seat's last progress.

Stale means the seat's source has gone quiet about it. It never means the seat is quiet: a seat waiting for input is not stale. A row is stale when its host is disconnected, or when the host's session snapshot that vouches for the seat is 30 seconds old. A seat named only by events has no snapshot, so it is stale only while its host is disconnected; a turn it leaves open becomes stuck instead. A stale row shows its age in amber, and in wider layouts it also says `stale`. Staleness never changes a seat's state.

### Sources

Every row says where its facts come from. In the medium and wide layouts, a source column after the seat name shows the source label: today that is the pmuxd host label, such as `mac` or `windows`. Narrower layouts drop the column, and the host heading above the rows names the source.

Seats reached through the pod hub use the same rule and the same columns. The hub keeps no per-seat state. For each pod it stores a `status` check-in that the pod agent sends every 30 seconds when its session list changes, and at least every 300 seconds otherwise. The check-in lists the pod's session names and its self-reported ticket. For a hub seat:

- the source label is the pod, under a hub heading;
- presence comes from the newest check-in: a listed session is live, and a session that leaves the list is down. The hub's activity feed does not say that a pod ended, so a pod whose check-ins stop goes stale rather than down;
- progress is unknown until pod activity events reach the hub, so a hub seat shows no state yet rather than a guess;
- the seat is stale when no check-in has arrived for ten minutes, which is two missed 300-second check-ins and the same line the hub dashboard uses for an idle pod. A quiet seat in a pod that keeps checking in is never stale.

The monitor shows only session names, the ticket and check-in times from the hub. It never shows the check-in's free-text summary or branch. Check-ins will reach the monitor through `--hub-cmd LABEL JSON_ARGV`: a vetted command, like `--host-cmd`, that prints the hub's existing `GET /v1/activity` JSON. Credentials stay with that command and never reach the monitor. That transport is a separate change, built and tested against a fixture producer.

Select a seat and press `d` to open its details. The top lines say who the seat
is: its harness, model, quota and project, its ticket, and how long ago it last
made progress. They come from pmux's session snapshot, and each shows `unknown`
until pmux reports it without ambiguity. The harness and project (a repository
name, never a path) appear only when every active agent pane in the session
agrees. The model comes only from explicit hook metadata for the current run.
No harness reports quota yet. The monitor never infers these values from
terminal output, agent transcripts, prompts or paths. The ticket is the most recent task
or ticket key an event carried, or `none reported`.

Below that, the seat's retained activity is grouped by task, with the most
recently active task first. Each group heading counts its activities and
failures. Each operation is one line: an operation's start and its result are
paired by run and operation id, so an edit, command, test or tool call reads as
one action. The line shows its age, a result mark, the action, the tool, the
file edited or the command run, and on the right how long it took. A failure
also shows its exit status. `✓` means it succeeded and `✗` that it failed. `…`
means it is still running. `?` means its turn or session ended without a
result. Session starts and ends, waiting for input, stops and mail appear as
short notes. Turn starts and plain working pings add no lines. Activity without
a task key is grouped under `no ticket`, and a result inherits the last task
named in its run. Commands and file names arrive already shortened and
redacted by pmux, and the view shortens them further to fit. Run and operation
ids stay hidden unless you press `i`. `↑`/`↓`, `PgUp`/`PgDn` and `g`/`G` move the
selected line, and the list scrolls to keep it on screen.

A long command or file name is cut at the window edge. Press `Enter` or `Space` on
the selected line, or click it, to expand it in place: the full text wraps onto the
rows below, the age, result and timing columns stay where they were on the first
row, and the other lines move down. Press the key or click again to collapse it.
Press `e` to expand every line, or to collapse them all when every line is already
open. Expansion is on by default and works the same for any seat the monitor can
read, local or remote. The expanded text is the same string the collapsed line
shortens, which pmux has already redacted, so expanding never reveals more than the
collapsed line carried; the monitor still shows no terminal output.
Press `Esc` to return to the list.

## Hosts

Each host has its own pmuxd, sequence and epoch, so the monitor keeps one cursor, connection state and seat table for each host. It never merges sequences across hosts.

```sh
pmux-activity-monitor --socket /run/pmux.sock                          # this machine, labelled mac/linux/windows
pmux-activity-monitor --host mac=/run/a.sock --host windows=/run/b.sock
pmux-activity-monitor --socket /run/pmux.sock \
  --host-cmd windows '["ssh","windows-host","pmux","activity","tail","--from-oldest"]'
```

`--host-cmd` runs a vetted JSON argv and reads `tail` JSON lines from its stdout. The argument is a JSON array, not a shell string, so nothing gets split or expanded. This reaches a remote machine through the user's own SSH, with no new listener. The monitor drops records it has already applied (same epoch, sequence not newer), so a restarted command replays safely. A command that exits is restarted with backoff. Host clocks can differ: ages from a remote host use that host's receive time, and a negative age shows as 0.

## Layout

The layout is recomputed from the pane size on every frame, so splitting or resizing the pane changes the tier immediately.

```
Wide (>= 110 cols, >= 14 rows): list and timeline side by side
 Activity monitor   ● 5 working  ◆ 2 waiting  ○ 1 idle  ! 1 stuck  ✕ 1 failed  ■ 1 down
 mac  connected  7 seats  ▁▂▅▇▅▂▁▂▃          │ worker-a  mac  ● working for 41s
▌● worker-a      mac      command_started   4s ▁▂▅▇▆▃│ ▁▁▂▅▇▆▃▂▅▇▇▆▅▃▁▂▃▅▆▇▅▃
 ◆ reviewer-2    mac      turn_finished    41s ▅▃▁▁▁▁│   4s  +0.4s ▸ command_started hooks  run 3fa2c1e0
 ✕ builder       mac      test_failed       2m ▇▇▅   │  12s  +8.1s · edit_finished   hooks  run 3fa2c1e0
 windows  retrying for 12s  3 seats cached          │ ── run 77ab01c2
 ● win-agent-1   windows  tool_started     19s stale │ ...
 ↑↓ move  ⏎ timeline  ⇥ host  f filter  s sort  p pixels  ? keys  q quit

Medium (72 to 109 cols): list with source, kind, age and lane; Enter opens the timeline full screen
Narrow (40 to 71 cols): glyph, seat, kind and age; no source column or lane
Small (< 40 cols): glyph, seat and age; header shows counts only (●5 ◆2 ✕1 ■2)
Tiny (< 24 cols or < 4 rows): one line of counts
```

Text is left-aligned, ages are right-aligned in a fixed column, and lanes grow toward the right edge so "now" is always at the same place. Host rows have no box: a host label, its connection state and, in wide layouts, a lane of all its seats' activity.

## Timeline

Enter opens the timeline for the selected seat, and in the wide tier the timeline panel follows the selection. It shows the seat's retained events newest first, up to 256 per seat: age, gap since the previous event, a kind glyph (`○` session started, `▸` started, `·` finished, `✕` failed, `✓` test passed, `◆` waiting, `■` stopped, `»`/`«` mail), the kind, source, short run and event identifiers, and the daemon sequence. A hairline marks each change of run. Above the list, a ten-minute lane and a count summary (events, runs, failures) give the shape of the seat's recent work. Columns drop from the right as the width shrinks: sequence, event identifier, run, source and then gap.

## Keys

| Key | Action name | Action |
| --- | --- | --- |
| `↑` `↓` / `k` `j` | `up`, `down` | Move the selection; in the timeline, scroll; in the details, move the line cursor |
| `PgUp` `PgDn` | `page_up`, `page_down` | Move by a page |
| `Home` `End` / `g` `G` | `first`, `last` | Go to the first or last row or line |
| `Tab` / `Shift-Tab` | `next_host`, `previous_host` | Jump to the next or previous host |
| `Enter` | `select` | Open the timeline; in the details, expand or collapse the line; in a removal prompt, confirm |
| `→` / `l` | `open` | Open the timeline |
| `Esc` / `←` / `h` / `Backspace` | `back` | Back to the list; in a prompt or the command picker, cancel |
| `d` | `details` | Open the selected seat's details |
| `Space` / `e` | `toggle_line`, `toggle_all` | In the details, expand or collapse the line, or every line |
| `f` | `filter` | Filter: all, needs attention (waiting, stuck, failed, stale), working |
| `s` | `sort` | Sort: by name, by most recent, by state |
| `x` | `remove` | Remove the selected row. A stopped session is cleaned up after confirmation if pmuxd still tracks it; a no-agent row is only hidden and its session keeps running (it returns if an agent starts there) |
| `R` | `rescan` | Rescan: poll the live panes now and report how many rows have no agent, are idle or are stuck |
| `X` | `clear_stopped` | Clear all stopped sessions with the same confirmation and live-session refusal |
| `:` | `palette` | Open the monitor command picker for either removal action |
| `1` / `2` | `palette_remove`, `palette_clear` | In the command picker, run the first or second action |
| `y` / `n` | `confirm`, `deny` | Confirm or cancel a removal |
| `p` | `pixels` | Toggle pixel lanes when the terminal supports them |
| `i` | `ids` | Show or hide run and operation ids |
| `?` | `help` | Show the keys |
| `q` | `quit` | Quit; in a prompt or the command picker, cancel |
| `Ctrl-C` | `interrupt` | Quit, unless a prompt or the command picker is open |

Every key is a key action of the monitor's package, and the host's keymap
says which action a key means. Rebind them in the config under
`[key_contexts."plugin.org.moonbase.activity-monitor.<view>"]`, where the
view is `main`, `block` or `ascii`; see
[keys that act in one part of the app](config.md#keys-that-act-in-one-part-of-the-app).
The footer, the keys panel, the command picker and the removal prompt show
the keys you bound: move `quit` to `z` and the footer reads `z quit`. A key
you did not rebind keeps its usual label, and an action you unbind (`[]`)
drops out of the footer and reads `none` in the keys panel. A config the
host cannot read binds nothing, so the hints for the monitor's own keys go
with it.

Sorting by name is the default, so rows don't jump while you read them.
Removal hides stale rows across refreshes. If pmuxd still tracks a stopped
agent session, confirmation removes that dead session too. If pmuxd no longer
tracks it, only the monitor row is hidden. Live sessions remain visible and
are never stopped by these actions.

## Motion and pixels

When a seat changes state in a live update, its row fades from a tint of the new state color to the normal background over 900 milliseconds. History replayed on connect, after a feed reset or while catching up does not fade, so the first frame is not covered in tints. This is the only animation the monitor starts on its own, and `--no-motion` turns it off.

Cell lanes use braille by default. Each character has two time samples and four
vertical dots in the U+2800 block. State colors are unchanged; when two samples
share a character, the later sample supplies its color.

Choose `braille`, `block`, or `ascii` when launching the monitor:

```sh
pmux-activity-monitor --graph-style braille
pmux-activity-monitor --graph-style block --no-pixels
pmux-activity-monitor --graph-style ascii
```

The persistent default lives in the Prismattyc configuration:

```toml
[mux]
activity_graph_style = "braille"
```

The complete Settings panel exposes the same choice under **Multiplexer >
Activity graph style**. The flag overrides this setting. Relaunch the monitor after changing it;
the daemon needs no restart. Omitted settings select braille. `TERM=dumb`
selects ASCII because that terminal declares text-only support. An unknown
terminal or unavailable pixel protocol keeps the chosen cell style. Terminal
probes cannot reliably determine a font's braille coverage; use the explicit
`ascii` or `block` choice if the font does not contain those glyphs.

The contained package declares `main`, `block`, and `ascii` views. Direct
`pmux plugin run org.moonbase.activity-monitor block` selects the block view;
the normal launcher applies the configuration and terminal fallback.

On a terminal that accepts raw RGBA Kitty graphics uploads, lanes render through
Lunatui's pixel sparkline as one raster per lane. The selected cell style stays
available when pixels are unsupported or disabled. `--no-pixels` selects cells;
`p` switches pixel lanes on or off at runtime without changing the cell style.

Default braille lanes with synthetic sample history on macOS, Linux, and Windows:

![Braille activity lanes in macOS Terminal](media/activity-monitor/braille-macos.png)

![Braille activity lanes in Linux xterm](media/activity-monitor/braille-linux.png)

![Braille activity lanes in a Windows console](media/activity-monitor/braille-windows.png)

The Windows capture also includes a live worker pane. The same console's
[block capture](media/activity-monitor/block-windows.png) shows missing glyphs
in its font; the [ASCII capture](media/activity-monitor/ascii-windows.png) is
legible. Choose ASCII when the terminal font lacks the selected graph glyphs.

Prismattyc releases before raw-upload support decode Kitty graphics but drop raw RGBA uploads (`f=32`), which Lunatui 0.1.18 sends, and they answer every graphics query with OK. A query cannot tell the two apart, so inside Prismattyc the monitor makes one real 1x1 raw upload with an image number, followed by a device-attributes request. A Prismattyc that keeps the image answers OK first and gets pixel lanes; an older one answers only the attributes and keeps cell lanes. The probe image is deleted again, and keys typed during the probe are kept.

## Launch

With no `--socket` or `--host`, the monitor reads the pmuxd that `pmux` would use: `PMUX_INSTANCE` and `PMUX_SOCKET` (every pmux pane exports it), then the `[mux]` config, then pmux's default path. In the Prismattyc app, choose Activity Monitor in the command palette (or run `pmux space monitor`): it opens or focuses a Space named Activity Monitor and runs the monitor there. It enables local activity reading for the monitor and connector, and grants the monitor stopped-session cleanup. Cleanup is limited to agent sessions and pmuxd refuses any session with a live pane child. Choosing it again while the monitor runs changes nothing, and after `q` it starts the monitor again. In a blank Prismattyc pane, `pmux-activity-monitor` is the whole command. The `pmux activity` commands, added separately, include `pmux activity monitor [ARGS]`, which does the same with pmux's resolved socket. `--snapshot --size COLSxROWS` renders one frame as text for scripts and tests.

When the only host has nothing to show, the pane explains why instead of showing an empty list:

| Situation | What the pane says |
| --- | --- |
| The feed is turned off | Activity feed is disabled for this daemon. It is on by default; `experimental_activity = false` under `[mux]` turns it off. Set it to `true` (or remove it) in the Prismattyc config or the settings panel; the running pmuxd picks it up within a second, and the view connects by itself. |
| The pmuxd predates the feed | This pmuxd has no activity feed. Update Prismattyc and restart pmuxd; the feed is on by default. |
| No pmuxd answers | Can't reach pmuxd; start Prismattyc or run `pmux up`. |

The monitor never offers to enable the feed or restart pmuxd, because the app-managed daemon cannot be started with the feed on yet. It keeps polling, so the view fills in as soon as a feed answers.

## Runtime

Lunatui 0.1.18's `run` uses a fixed grid size, so the monitor drives the Lunatui session, encoder and pixel layer from its own small loop. That loop reads the pane size on every frame, clears and repaints in full after a resize, waits for input with a short timeout, and draws at 30 frames per second only while a fade is running. Otherwise it draws only when something changed or once per second for ages. It uses `TIOCGWINSZ` on Unix and the console buffer size on Windows. Windows runtime behavior has not been verified yet. On quit, the monitor stops each host command with its process group, then gives the feed readers one shared one-second deadline to finish before it exits without them.

## Recordings

[activity-monitor.gif](media/activity-monitor/activity-monitor.gif) is real monitor output. Two private daemons labelled `mac` and `windows` ran on one Mac with the scripted demo feed, and `windows` was read through `--host-cmd`. The monitor ran unmodified in a pseudo-terminal, `record-demo.py` sent the keys and resizes, and `agg` rendered the cast. The scenes are the wide overview, moving the selection, the full timeline, the needs-attention filter, Tab to `windows`, a stopped and restarted `windows` daemon, resizes to 100x30, 64x20, 34x14 and 22x3, the keys panel, and the light theme. The shrinking scenes keep the 150x36 canvas, so a small pane appears in the top-left corner.

[prismattyc-window.gif](media/activity-monitor/prismattyc-window.gif) shows the monitor in a real Prismattyc pane, taken from the host's own presented frames (`PRISMATTYC_DUMP_PRESENT`, timed as presented) in a clean macOS 26.6.2 VM. `record-prismattyc.py` drove it: a drill-in, then a split of the monitor's pane through the control protocol, where the monitor drops to the narrow tier beside the new shell, then the split moving back out. That Prismattyc build predates raw-upload support, so its lanes are cells.

[prismattyc-launch.gif](media/activity-monitor/prismattyc-launch.gif) is the one-command launch, also from a clean VM's Prismattyc host frames. It opens a blank pane with a `$` prompt and types `pmux-activity-monitor`. On a pmuxd with the feed off (the default when this was recorded), the pane explains that the feed is disabled. On a pmuxd started with `--experimental-activity`, with the demo feed publishing into it, the monitor fills the pane, drills in, and follows a live split. That pmuxd and host were built from this branch merged with the raw-upload support in Prismattyc #404, before #404 landed, and they draw the lanes as pixels. [prismattyc-lanes-cells-and-pixels.png](media/activity-monitor/prismattyc-lanes-cells-and-pixels.png) crops the lanes and footer from both builds: without raw-upload support the probe falls back to cells and the footer has no `p pixels`; with it the lanes are rasters.

[pixel-lane-rasters.png](media/activity-monitor/pixel-lane-rasters.png) stacks nine lane rasters exactly as the monitor uploaded them when the probe reported Kitty graphics (`record-demo.py --kitty`, then `extract-rasters.py`), padded and scaled 2x. It shows the pixel path's output, not a terminal displaying it.
