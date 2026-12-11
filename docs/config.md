# Prismattyc host config file

Optional TOML config for the **windowed host** (`prismattyc-host`), hot-reloaded
while the host is running. The classic nested host (`prismattyc`) does not read it.

## Location

1. `$PRISMATTYC_CONFIG` (explicit path override)
2. `$XDG_CONFIG_HOME/prismattyc/config.toml`
3. `~/.config/prismattyc/config.toml`

On first run, `prismattyc-host` writes the full commented template when the
file does not exist. After that, the file is the source you edit. An invalid
file is ignored with a stderr message — at startup and on every reload —
so a half-saved or broken config can never take down a running host.

`prismattyc-host --write-config [PATH]` prints the template (`PATH` omitted
or `-`) or writes it. `--write-config --merge` keeps user values and
comments and appends missing keys. `pmux config init [--merge]` writes or
updates the `[mux]` section.

## Precedence

CLI flags and `PRISMATTYC_*` env vars always win over the file — at startup **and**
across hot reloads. A value pinned on the command line (`--focus-border`,
`--panes`, `--no-splash`) or by env (`PRISMATTYC_FOCUS_BORDER`,
`PRISMATTYC_HOST_FONT`, `PRISMATTYC_HOST_FONT_FALLBACK`, `PRISMATTYC_NO_SPLASH`)
never gets overwritten by a config edit. `splash = false` is the durable
host opt-out; the flag and env still hide the splash when `splash = true`.
The top-level `install_agent_skills = false` opts out of the macOS app's once-per-version
pmux Agent Skill install and the Linux archive installer's automatic skill
install; `PRISMATTYC_NO_AGENT_SKILLS=1` also opts out and wins over the config
value. Automatic signed-release checks run on app launch and daily by default.
Set the top-level `automatic_update_checks = false` or turn them off in the app
menu to opt out. The app menu's manual check works regardless of this setting.
On Linux and Windows the same setting controls a notice-only check: it never
installs or stops sessions.
`async_file_writes` writes render status and attach-cache files on the host's
file-writer thread. It defaults to `true` and takes effect at startup, so
restart the host after changing it.
`async_paste` hands pastes to the pane writer thread so back-pressure does not
pause the window. It defaults to `true`.
`snapshot_client` is on by default; set it to false to turn the snapshot connection off. The host reads
that key at startup only; a later edit does not start or stop the cache.
With it off, each periodic poll asks pmuxd for a snapshot on the window's main
thread, so a busy or stopped daemon can pause the window for up to the 2 s
control timeout. Turn it off only to diagnose the connection.
The host connects each pmuxd pane, and promotes it to a log replica, on a
worker thread, so a slow or busy daemon does not pause the window. Set
`PRISMATTYC_ASYNC_PANE_CONNECT=0` in the host's environment to connect on the
main thread instead.
`macos_present` selects the macOS window presenter at startup. It defaults to
`"tiles"`; `"iosurface"` enables the three-buffer IOSurface path. Unknown
values warn and use `"tiles"`. Other platforms ignore this key.
The classic `prismattyc` binary does not
read this file. `chrome_style` defaults to `graphite`. Leave that key
commented, or omit it, to follow the app default. `chrome_style = "classic"`
keeps the previous chrome and applies live. `theme` defaults to
`prismattyc-dark`. Set `theme = "prismattyc"` to follow the system appearance.
Leave that key commented, or omit it, to follow the app default.

## Keys

When `render_timer` is `osd`, `log`, or `both`, the macOS host compares dirty
tiles with the previous frame and reports how many changed. With the timer off,
it does not allocate the comparison buffer.
The `osd` and `both` modes force full CPU repaints to redraw the timing panel.
The panel reports `repaint=osd` for those frames, and `blit_sum` remains zero
because scroll blits require partial rasterization. This does not switch the
selected presenter. Use `render_timer = "log"` to measure partial repaints
without the panel; each log entry names the actual `present_backend`.
`pty_drain_budget_ms` caps PTY parsing in each event-loop pump. It defaults to
8 ms, accepts 1–1000 ms, and hot-reloads; remaining output is drained on a later
event-loop turn.

```toml
# Prismattyc host config. Every key is at its default.
# Edit in place. CLI flags and PRISMATTYC_* env vars still win.

# -- appearance / theme --
# Open Full Settings from Spaces settings; set false for the compact menu. true|false.
settings_panel = true
# Named theme: built-in slug, display name, sibling themes/ file, or absolute TOML path. Omit this key to follow the app default (prismattyc-dark). prismattyc follows the OS appearance. theme slug or absolute path.
# theme = "prismattyc-dark"
# Render timings and counters. off|osd|log|both.
render_timer = "off"
# Terminal pane renderer. cpu uses the platform presenter (default). gpu draws opaque windows with a glyph atlas. Startup only. gpu|cpu.
renderer = "cpu"
# macOS present backend; startup only, ignored on other platforms, unknown values warn and use tiles. tiles|iosurface.
macos_present = "tiles"
# Log every render frame when render_timer includes log; use for benches only. true|false.
render_timer_log_every_frame = false
# Maximum PTY parsing time per event-loop pump; hot-reloaded. 1-1000 ms.
pty_drain_budget_ms = 8
# Show the launch splash on the first window. true|false.
splash = true
# Start at login and restore workspace; existing saved workspaces default on, new installs off. true|false.
# start_at_login = false
# Animate the launch splash word art. true|false.
splash_animation = true
# Skip motion; the focus ring and dialog backdrops appear instantly. true|false.
reduced_motion = false
# Tab strip visibility: auto and always show one tab; multi needs two tabs. auto|always|multi.
tab_strip = "auto"
# Host chrome look. Omit this key to follow the app default (graphite). classic|graphite.
# chrome_style = "graphite"
# Graphite bar background: omit to follow the theme, or graphite, harbor, moss, or plum (Sand on light themes). graphite|harbor|moss|plum.
# bar_color = "graphite"
# Chrome arrangement: bars, or the sidebar tree. Classic honors sidebar too. bars|sidebar.
# layout = "bars"
# Expanded Spaces sidebar width in pixels. Names ellipsize; the width does not follow them. 200-2000.
sidebar_width_px = 256
# Collapse the Spaces sidebar to the icon strip. true|false.
sidebar_collapsed = false
# Show agent harness glyphs on sidebar pane rows. true|false.
sidebar_harness_icons = true
# Multi-pane title row: focused pane OSC title, or handle hover only. focused|hover.
pane_titles = "focused"
# Immediate hover blend for interactive strip, rail, and scrollbar chrome. 0.0-0.3.
hover_blend = 0.1

# -- file writes --
# Write render status, attach cache, and heartbeat files on a worker thread; startup only. true|false.
async_file_writes = true

# -- input --
# Open links on plain clicks; Cmd/Ctrl-click always remains available. plain|modifier.
link_click = "plain"
# Hand pastes to the pane writer thread so large pastes never pause the window. true | false.
async_paste = true

# -- agent integration --
# Install the pmux Agent Skill for detected agents once per app version. true|false.
install_agent_skills = true

# -- updates --
# Check for signed app releases on launch and daily; enabled by default. true|false.
automatic_update_checks = true

# -- focus border --
# Focus border color. coral amber yellow green blue violet ink, or 0-6.
focus_border = "blue"
# Focus-change animation. "none" | "light-cycle".
focus_border_animation = "light-cycle"
# Light-cycle sweep duration in ms. 50-5000.
focus_border_animation_ms = 280
# Draw the bright vehicle box at the sweep head. true|false.
focus_border_animation_head = true

# -- font --
# Primary font path; falls back to the built-in chain if unset or unreadable. absolute path.
# font = "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf"
# Extra fallback faces, tried after the built-in chain. array of absolute paths.
# font_fallback = ["/usr/share/fonts/TTF/SymbolsNerdFont-Regular.ttf"]
# Cell size in px before display scaling. 6-72.
font_px = 15.0
# Host-only OpenType ligatures for eligible terminal-grid text. true|false.
font_ligatures = false
# OpenType feature tags; prefix with '-' to disable. four ASCII alphanumeric characters or spaces.
font_features = ["calt", "liga"]

# -- keys --
# Enable additional standard macOS Command-key shortcuts; Cmd+Q and Cmd+N are already available. true|false.
macos_shortcuts = false
# Plain Ctrl+C copies a selection instead of sending the interrupt; off keeps Ctrl+C a reliable interrupt. true|false.
smart_ctrl_c = false

# -- layout --
# Initial pane count; startup only. 1-8.
panes = 1
# Window edge to pane chrome, physical pixels. 0-128.
window_padding_px = 3
# Space between pane chrome rectangles; used with 2+ panes. 0-128.
pane_gap_px = 3
# Pane chrome to terminal cells and tab content, physical pixels. 0-128.
pane_padding_px = 5
# Edge that shows the saved-spaces rail; off hides it. "bottom" | "left" | "top" | "right" | "off".
space_rail = "bottom"
# Enable drag and Shift+arrow reordering for saved spaces. true | false.
space_reorder = false
# Keep one pmuxd snapshot connection for periodic polls. Startup only. true | false.
snapshot_client = true
# Restore and re-stroke only border rings that change. true | false.
selective_border_rings = false
# Save changed Space arrangements after a short idle. true | false.
space_autosave = true
# Choose naming prompts, automatic sessions, or blank terminals. "ask" | "auto" | "blank".
session_naming = "ask"
# Startup choice; restore reconnects live sessions without launching stopped ones. "ask" | "restore" | "fresh".
space_startup = "ask"
# Fixed width of left and right Space rails; drag the edge to resize. 8-60.
space_rail_width_cols = 18
# Recreate blank terminal tabs, split layouts, and directories with fresh shells. true | false.
restore_blank_terminals = false
# Keep full-screen TUI scrollback reachable in host scroll and selection. true | false.
alt_screen_scrollback = false
# Widest space chip in cells (chips fit their labels); 0 = 28. 0 or 6-40.
space_rail_chip_cols = 0
# Show live session names in saved Space chips. true|false.
space_rail_pane_names = true

# -- bells and attention --
# Flash the window on BEL (~120ms invert). true|false.
visual_bell = true
# Use a 120ms pane perimeter instead of the window flash and visible BEL toast; requires visual_bell. true|false.
pane_visual_bell = false
# Play the bundled Zen bell on BEL. true|false.
audible_bell = true
# Show a toast on the pane that rang BEL. true|false.
bell_toaster = true
# Bell toast linger in ms. 500-60000.
bell_toaster_ms = 10000
# Show 'Moving tab NAME → target' while a tab or pane is dragged. true|false.
drag_toaster = true
# Status toasts: all, errors only, or off; hidden ones stay in Recent messages. all|errors|off.
toasts = "all"
# OS notification on BEL while the window is unfocused. true|false.
os_notify_bell = false
# Play the attention cue on OSC 9 / 777 / 99. true|false.
attention_sound = true
# Draw a coral attention badge on the tab. true|false.
attention_badge = true
# OS notification when the attention pane is not selected or the window is unfocused. true|false.
os_notify_attention = true
# Play bundled walkthrough narration; missing clips stay silent. true|false.
walkthrough_audio = true
# Narration profile for regenerating clips (generation only). narration profile.
walkthrough_voice = "default"

# -- background --
# Window background PNG; absolute path, PNG only. absolute path.
# background_image = "/usr/share/backgrounds/example.png"
# How much of the image shows (0 = flat theme bg, 1 = image). 0.0-1.0.
background_opacity = 0.35
# Box-blur radius in pixels. 0-64.
background_blur_px = 0
# Focused/zoomed pane surface opacity; try 0.6-0.8. 0.0-1.0.
pane_opacity_active = 1.0
# Host overlay surface opacity; try 0.6-0.8 (remove to follow pane_opacity_active). 0.0-1.0.
overlay_opacity = 1.0
# Every other pane surface opacity; try 0.6-0.8. 0.0-1.0.
pane_opacity_inactive = 1.0
# Window ground opacity; text and explicit cell backgrounds stay opaque. Hot reload works on macOS; other platforms may need a restart below 1.0. 0.0-1.0.
window_opacity = 1.0
# Tab strip, Space rail, and footer opacity; defaults to window_opacity. 0.0-1.0.
chrome_opacity = 1.0
# Blur behind translucent window grounds; use window_opacity below 1.0. Hot reload works on macOS; no-op where unavailable. true|false.
window_blur = false

# -- theme overrides --
# Recolour the named theme without copying a theme file. Uncomment a key
# to override it; values are #RRGGBB. Shown at the prismattyc-default
# values. Hot-reloaded with the rest of this file; the theme picker keeps them.
[theme_overrides]
# Terminal text. #RRGGBB.
# default_fg = "#d9dde4"
# Terminal ground. #RRGGBB.
# default_bg = "#181b21"
# Chrome text: tabs, rails, footer. #RRGGBB.
# chrome_fg = "#e6e9ee"
# Chrome ground. #RRGGBB.
# chrome_bg = "#15181d"
# Active tab chip fill; follows the focus colour when unset. #RRGGBB.
# tab_active_bg = "#26292e"
# Frame ground behind panes; pane opacity blends toward it. #RRGGBB.
# pane_backdrop = "#101216"
# Unfocused pane border. #RRGGBB.
# pane_border = "#262a32"
# Toast and overlay ground. #RRGGBB.
# overlay_bg = "#1a1d23"
# Unseen-output tab badge. #RRGGBB.
# unseen_badge = "#f2b84b"
# Mail envelope ink. #RRGGBB.
# mail_letter = "#f2b84b"
# Working tab badge and breathing handle chip. #RRGGBB.
# active_badge = "#4cc98a"
# Agent attention tab badge. #RRGGBB.
# attention_badge = "#ff7a6b"
# Cursor text; set together with cursor_bg. #RRGGBB.
# cursor_fg = "#181b21"
# Cursor block; set together with cursor_fg. #RRGGBB.
# cursor_bg = "#e6e9ee"
# Selection text; set together with selection_bg (unset: inverse video). #RRGGBB.
# selection_fg = "#f2f4f7"
# Selection ground; set together with selection_fg (unset: inverse video). #RRGGBB.
# selection_bg = "#2a3a55"
# ANSI colours 0-15. #RRGGBB.
# ansi = ["#000000", "#cd0000", "#00cd00", "#cdcd00", "#0000ee", "#cd00cd", "#00cdcd", "#e5e5e5", "#7f7f7f", "#ff0000", "#00ff00", "#ffff00", "#5c5cff", "#ff00ff", "#00ffff", "#ffffff"]

[mux]
# A new pane uses [mux] shell when that value is set.
# Otherwise it uses COMSPEC on Windows, or cmd.exe when COMSPEC is unset.
# Elsewhere it uses SHELL, or /bin/sh when SHELL is unset.
# One PowerShell pane: pmux new NAME -- powershell.exe
# Instance name used to derive pmux.sock / pmux-<instance>.sock. non-empty name, no '/'.
instance = "default"
# Absolute socket path; overrides instance when set. absolute path.
# socket = "/run/user/1000/prismattyc/pmux.sock"
# Attach in a TTY after pmux new. true|false.
attach_on_new = true
# Re-run saved pane commands on space open. agents|all|none.
space_open_runs_commands = "agents"
# Who sets pane size when a TTY attach shares the host window. latest|host.
remote_size = "latest"
# Pane shell override. Unset on Windows preserves COMSPEC or cmd.exe. Set pwsh.exe or powershell.exe to opt in to PowerShell. Unset on Unix uses SHELL or /bin/sh. program name or path.
# shell = "pwsh.exe"
# Allow mixed-case and spaced session labels. true|false; default true.
allow_mixed_case_session_names = true
# Opt in to signed outbound activity notifications. http(s) URL.
# activity_webhook_url = "https://example.invalid/activity"
# Path to a private file containing the webhook HMAC key. file path; no inline key.
# activity_webhook_secret_file = "~/.config/prismattyc/activity-webhook.key"
# Collect activity metadata live, without a restart. Enable monitor and query access separately in Settings > Plug-ins. true|false; default true.
experimental_activity = true
# Activity monitor cell graph style. Kitty pixels remain independent. braille|block|ascii; default braille.
activity_graph_style = "braille"
# Show untrusted OSC 7501 program reports in pane status and the activity monitor. Display only; never used for automation. true|false; default true.
program_status_display = true
# Commands a program may ask the pmux server to resume after a restart (OSC 7577), by file name; "*" trusts all. list of names; default common editors, Git interfaces and native agent CLIs.
# resume_trusted = ["nvim", "lazygit"]
# Take program resume reports and resume programs while the pmux server runs as root. true|false; default false.
resume_allow_elevated = false
# Keep sessions running through a pmux server update (macOS and Linux); false restarts them. true|false; default true.
live_update = true
# Windows: run each pane's console in its own pane holder process, so a pmux server update can keep it; false keeps panes in the server. true|false; default true.
pty_holder = true

[keys]
# Host actions. An entry replaces that action's default chords.
# Value is a chord string or an array of chord strings.
# Set macos_shortcuts = true above to add more standard Command-key actions.
# split the focused pane to the right.
split_right = ['ctrl+shift+\', "ctrl+shift+e"]
# split the focused pane downward.
split_down = ["ctrl+shift+-", "ctrl+shift+d"]
# close the focused pane.
close_pane = "ctrl+shift+w"
# detach this session view (last tab exits).
detach = "ctrl+shift+x"
# focus the pane to the left.
# Commented so this file does not pin a chord. Linux uses alt+left; macOS uses ctrl+alt+left. Uncomment to pin.
# focus_left = "alt+left"
# focus the pane to the right.
# Commented so this file does not pin a chord. Linux uses alt+right; macOS uses ctrl+alt+right. Uncomment to pin.
# focus_right = "alt+right"
# focus the pane above.
focus_up = "alt+up"
# focus the pane below.
focus_down = "alt+down"
# cycle the focus border color forward.
focus_border_next = "ctrl+shift+]"
# cycle the focus border color back.
focus_border_prev = "ctrl+shift+["
# cycle the Graphite bar color forward.
bar_color_next = "ctrl+shift+b"
# cycle the Graphite bar color back.
# bar_color_prev = []
# swap the focused pane with the previous pane.
# swap_pane_prev = []
# swap the focused pane with the next pane.
# swap_pane_next = []
# rotate every pane one slot forward.
# rotate_panes = []
# rotate every pane one slot back.
# rotate_panes_back = []
# focus the previously focused pane in this tab.
# focus_last_pane = []
# new tab.
new_tab = "ctrl+shift+t"
# go to directory: open a terminal in a folder you pick.
go_to_directory = ["ctrl+shift+h", "super+shift+g"]
# new blank terminal tab.
new_blank_tab = "ctrl+alt+shift+t"
# new automatically named session tab.
new_session_tab = "ctrl+alt+shift+n"
# split right with a blank terminal.
blank_split_right = "ctrl+alt+shift+e"
# split down with a blank terminal.
blank_split_down = "ctrl+alt+shift+d"
# split right with an automatically named session.
session_split_right = "ctrl+alt+shift+r"
# split down with an automatically named session.
session_split_down = "ctrl+alt+shift+b"
# find a terminal across Spaces.
terminal_switcher = "ctrl+shift+o"
# start the pmux server and restore saved sessions.
# start_server = []
# save every session, then stop the pmux server.
# stop_server = []
# Attach running session: bring a live session into this Space.
# attach_session = []
# view pending mail and pane input queue receipts.
# agent_messages = []
# open the Activity Monitor Space.
# activity_monitor = []
# focus the next pane that needs your attention.
jump_needs_you = "ctrl+shift+u"
# show recent status messages, including hidden toasts.
# recent_messages = []
# close the active tab.
close_tab = "ctrl+shift+q"
# rename the active tab.
rename_tab = "ctrl+shift+r"
# name the focused session and mailbox (local shells: pane title).
# rename_pane = []
# previous tab.
prev_tab = "ctrl+shift+pageup"
# next tab.
next_tab = "ctrl+shift+pagedown"
# select the previously active tab.
# last_tab = []
# show every tab with a live preview.
tab_overview = "ctrl+shift+g"
# select tab 1.
select_tab_1 = "ctrl+shift+1"
# select tab 2.
select_tab_2 = "ctrl+shift+2"
# select tab 3.
select_tab_3 = "ctrl+shift+3"
# select tab 4.
select_tab_4 = "ctrl+shift+4"
# select tab 5.
select_tab_5 = "ctrl+shift+5"
# select tab 6.
select_tab_6 = "ctrl+shift+6"
# select tab 7.
select_tab_7 = "ctrl+shift+7"
# select tab 8.
select_tab_8 = "ctrl+shift+8"
# select tab 9.
select_tab_9 = "ctrl+shift+9"
# move the focused pane to the previous tab.
move_pane_prev_tab = "ctrl+shift+alt+pageup"
# move the focused pane to the next tab.
move_pane_next_tab = "ctrl+shift+alt+pagedown"
# extract the focused pane into its own tab.
# break_pane = []
# join the focused pane into the previous tab.
# join_pane = []
# move the active tab one slot left.
# move_tab_left = []
# move the active tab one slot right.
# move_tab_right = []
# layout: bars | sidebar — switch between Bars and Sidebar (graphite chrome).
# chrome_layout = []
# even 2-column layout.
layout_2 = ["ctrl+shift+f2", "ctrl+shift+alt+f2", "super+shift+f2", "ctrl+alt+2"]
# even 3-column layout.
layout_3 = ["ctrl+shift+f3", "ctrl+shift+alt+f3", "super+shift+f3", "ctrl+alt+3"]
# even 2×2 quadrant layout.
layout_4 = ["ctrl+shift+f4", "ctrl+shift+alt+f4", "super+shift+f4", "ctrl+alt+4"]
# even 5-column layout.
layout_5 = ["ctrl+shift+f5", "ctrl+shift+alt+f5", "super+shift+f5", "ctrl+alt+5"]
# even 6-column layout.
layout_6 = ["ctrl+shift+f6", "ctrl+shift+alt+f6", "super+shift+f6", "ctrl+alt+6"]
# even 7-column layout.
layout_7 = ["ctrl+shift+f7", "ctrl+shift+alt+f7", "super+shift+f7", "ctrl+alt+7"]
# even 8-column layout.
layout_8 = ["ctrl+shift+f8", "ctrl+shift+alt+f8", "super+shift+f8", "ctrl+alt+8"]
# even 9-column layout.
layout_9 = ["ctrl+shift+f9", "ctrl+shift+alt+f9", "super+shift+f9", "ctrl+alt+9"]
# retile to one pane when the tab has one pane; no-op otherwise.
# preset_single = []
# retile existing panes into even columns.
# preset_split_h = []
# retile existing panes into even rows.
# preset_split_v = []
# retile existing panes into an even two-row grid.
# preset_grid = []
# retile: focused pane on the left, others stacked on the right.
# preset_main_vertical = []
# retile: focused pane on top, others in a row below.
# preset_main_horizontal = []
# arrange the tab as one pane; extra panes zoom instead of closing.
# arrange_single = []
# arrange the tab as a side-by-side split; extra panes zoom instead of closing.
# arrange_split = []
# arrange the tab as a 2×2 grid; extra panes zoom instead of closing.
# arrange_grid = []
# zoom the focused pane to the whole tab; again restores the split.
zoom_pane = "ctrl+shift+z"
# float the focused pane over its tile; again docks it back.
float_pane = "ctrl+alt+shift+f"
# widen the focused floating pane by one cell.
resize_float_wider = "ctrl+alt+shift+right"
# narrow the focused floating pane by one cell.
resize_float_narrower = "ctrl+alt+shift+left"
# make the focused floating pane one cell taller.
resize_float_taller = "ctrl+alt+shift+down"
# make the focused floating pane one cell shorter.
resize_float_shorter = "ctrl+alt+shift+up"
# open a new OS window.
new_window = "super+n"
# quit Prismattyc.
quit = "super+q"
# open Full Settings.
# full_settings = []
# open theme settings.
theme_picker = "ctrl+shift+,"
# open transparency settings (graphite chrome only).
# transparency = []
# edit the config file.
# open_config = []
# check for plug-in updates.
# plugins_check = []
# update plug-ins; ones you turned off stay off.
# plugins_update = []
# update, restart components, and inspect versions.
# update_restart = []
# open the command palette.
command_palette = "ctrl+shift+p"
# next command-palette filter chip.
# palette_filter_next = []
# previous command-palette filter chip.
# palette_filter_prev = []
# open a saved space.
# open_space = []
# delete a saved space.
# delete_space = []
# move the focused pane to another saved space.
# move_pane_to_space = []
# focus and reorder saved spaces.
# space_rail_focus = []
# open the sidebar or vertical-rail context menu for the focused row.
# space_rail_context_menu = []
# choose rail position, autosave, and startup behavior.
# space_settings = []
# undo the last session removal or move.
# undo_space_change = []
# open the next saved space.
# space_rail_next = []
# open the previous saved space.
# space_rail_prev = []
# save the current space arrangement.
# save_space = []
# find in scrollback.
find = "ctrl+shift+f"
# clear the screen and scrollback.
# clear_scrollback = []
# increase the font size.
# increase_font_size = []
# decrease the font size.
# decrease_font_size = []
# reset the font size.
# reset_font_size = []
# open the walkthrough caption.
# walkthrough = []
# delete walkthrough progress and restart at level 0.
# walkthrough_reset = []
# copy the selection.
copy = "ctrl+shift+c"
# paste the clipboard.
paste = "ctrl+shift+v"
# select the visible viewport.
select_all = "ctrl+shift+a"
# scroll history up one line.
scroll_line_up = "ctrl+shift+up"
# scroll history down one line.
scroll_line_down = "ctrl+shift+down"
# collapse or expand the spaces sidebar.
sidebar_collapse = "ctrl+alt+shift+s"

# -- key contexts --
# [key_contexts] and [[key_sends]]: keys that act in one part of the app, and
# chords that send bytes to the program. An action takes a chord, an array,
# or a table { chord = "...", match = "character" | "position" | "either",
# when = "fact && !fact", extra_modifiers = true, confirm_reserved = true }.
# An entry replaces that action's defaults; [] unbinds it.
# [key_contexts.terminal] keys the terminal handles before the program sees them
# interrupt; copies a selection when smart_ctrl_c is on.
# copy_selection = [
#   { chord = "ctrl+c", match = "character", when = "selection && smart_ctrl_c && !guest_alt_screen" },
# ]
# clear the selection and leave keyboard select mode.
# clear_selection = [
#   { chord = "escape", when = "select_mode && !guest_alt_screen", extra_modifiers = true },
# ]
# start a keyboard selection at the cursor.
# mark = [
#   { chord = "ctrl+space", match = "character", when = "!guest_alt_screen" },
#   { chord = "ctrl+2", match = "character", when = "!guest_alt_screen" },
#   { chord = "ctrl+space", match = "character", when = "guest_alt_screen && super_held" },
#   { chord = "ctrl+2", match = "character", when = "guest_alt_screen && super_held" },
# ]
# extend the selection left.
# extend_left = [
#   { chord = "shift+left", when = "!guest_alt_screen", extra_modifiers = true },
#   { chord = "left", when = "keyboard_select && !guest_alt_screen", extra_modifiers = true },
#   { chord = "shift+left", when = "guest_alt_screen && super_held", extra_modifiers = true },
# ]
# extend the selection right.
# extend_right = [
#   { chord = "shift+right", when = "!guest_alt_screen", extra_modifiers = true },
#   { chord = "right", when = "keyboard_select && !guest_alt_screen", extra_modifiers = true },
#   { chord = "shift+right", when = "guest_alt_screen && super_held", extra_modifiers = true },
# ]
# extend the selection up.
# extend_up = [
#   { chord = "shift+up", when = "!guest_alt_screen", extra_modifiers = true },
#   { chord = "up", when = "keyboard_select && !guest_alt_screen", extra_modifiers = true },
#   { chord = "shift+up", when = "guest_alt_screen && super_held", extra_modifiers = true },
# ]
# extend the selection down.
# extend_down = [
#   { chord = "shift+down", when = "!guest_alt_screen", extra_modifiers = true },
#   { chord = "down", when = "keyboard_select && !guest_alt_screen", extra_modifiers = true },
#   { chord = "shift+down", when = "guest_alt_screen && super_held", extra_modifiers = true },
# ]
# extend the selection to the line start.
# extend_line_start = [
#   { chord = "shift+home", when = "!guest_alt_screen", extra_modifiers = true },
#   { chord = "home", when = "keyboard_select && !guest_alt_screen", extra_modifiers = true },
#   { chord = "shift+home", when = "guest_alt_screen && super_held", extra_modifiers = true },
# ]
# extend the selection to the line end.
# extend_line_end = [
#   { chord = "shift+end", when = "!guest_alt_screen", extra_modifiers = true },
#   { chord = "end", when = "keyboard_select && !guest_alt_screen", extra_modifiers = true },
#   { chord = "shift+end", when = "guest_alt_screen && super_held", extra_modifiers = true },
# ]
# extend the selection a page up.
# extend_page_up = [
#   { chord = "shift+pageup", when = "!guest_alt_screen", extra_modifiers = true },
#   { chord = "pageup", when = "keyboard_select && !guest_alt_screen", extra_modifiers = true },
#   { chord = "shift+pageup", when = "guest_alt_screen && super_held", extra_modifiers = true },
# ]
# extend the selection a page down.
# extend_page_down = [
#   { chord = "shift+pagedown", when = "!guest_alt_screen", extra_modifiers = true },
#   { chord = "pagedown", when = "keyboard_select && !guest_alt_screen", extra_modifiers = true },
#   { chord = "shift+pagedown", when = "guest_alt_screen && super_held", extra_modifiers = true },
# ]
# paste with Shift+Insert or the Paste key.
# paste_fallback = [
#   { chord = "shift+insert" },
#   { chord = "shift+paste" },
#   { chord = "ctrl+shift+paste" },
# ]
# open find from nested terminals that take Ctrl+Shift+F.
# find_fallback = [
#   { chord = "ctrl+shift+/", match = "character" },
#   { chord = "ctrl+shift+;", match = "character" },
#   { chord = "ctrl+shift+'", match = "character" },
#   { chord = "ctrl+shift+.", match = "character" },
# ]
# open find with / while scrolled back.
# find_slash = [
#   { chord = "/", match = "character", when = "scrolled_back" },
# ]
# send Ctrl+A, the shell's start of line (macOS, with macos_shortcuts).
# line_start = [
#   { chord = "super+left", match = "character", when = "!keyboard_select || guest_alt_screen", extra_modifiers = false }, # macOS, with macos_shortcuts
# ]
# send Ctrl+E, the shell's end of line (macOS, with macos_shortcuts).
# line_end = [
#   { chord = "super+right", match = "character", when = "!keyboard_select || guest_alt_screen", extra_modifiers = false }, # macOS, with macos_shortcuts
# ]
# send Ctrl+U, the shell's delete to start of line (macOS, with macos_shortcuts).
# kill_line = [
#   { chord = "super+backspace", match = "character", when = "!keyboard_select || guest_alt_screen", extra_modifiers = false }, # macOS, with macos_shortcuts
# ]
# send Esc b, the shell's word back (macOS).
# word_left = [
#   { chord = "alt+left", match = "character", when = "!keyboard_select || guest_alt_screen", extra_modifiers = false }, # macOS
# ]
# send Esc f, the shell's word forward (macOS).
# word_right = [
#   { chord = "alt+right", match = "character", when = "!keyboard_select || guest_alt_screen", extra_modifiers = false }, # macOS
# ]
# [key_contexts.macos_menu] macOS application menu items
# Edit > Undo.
# undo = [
#   { chord = "super+z" }, # macOS
# ]
# Edit > Redo.
# redo = [
#   { chord = "super+shift+z" }, # macOS
# ]
# Edit > Cut.
# cut = [
#   { chord = "super+x" }, # macOS
# ]
# Hide Prismattyc.
# hide = [
#   { chord = "super+h" }, # macOS
# ]
# Hide Others.
# hide_others = [
#   { chord = "super+alt+h" }, # macOS
# ]
# Window > Minimize.
# minimize = [
#   { chord = "super+m" }, # macOS
# ]
# [key_contexts.palette] the command palette
# select the row above.
# up = [
#   { chord = "up", extra_modifiers = ["shift"] },
# ]
# select the row below.
# down = [
#   { chord = "down", extra_modifiers = ["shift"] },
# ]
# move up a page.
# page_up = [
#   { chord = "pageup", extra_modifiers = ["shift"] },
# ]
# move down a page.
# page_down = [
#   { chord = "pagedown", extra_modifiers = ["shift"] },
# ]
# select the first row.
# first = [
#   { chord = "home", extra_modifiers = ["shift"] },
# ]
# select the last row.
# last = [
#   { chord = "end", extra_modifiers = ["shift"] },
# ]
# run the selected row.
# run = [
#   { chord = "enter", extra_modifiers = ["shift"] },
# ]
# next filter chip.
# filter_next = [
#   { chord = "right", when = "!family_collapsed", extra_modifiers = ["shift"] },
#   { chord = "ctrl+right", extra_modifiers = ["shift"] },
# ]
# previous filter chip.
# filter_prev = [
#   { chord = "left", when = "!family_collapsed", extra_modifiers = ["shift"] },
#   { chord = "ctrl+left", extra_modifiers = ["shift"] },
# ]
# close the palette.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.menu] context menus and the Space panel
# select the item above.
# up = [
#   { chord = "up", extra_modifiers = ["shift"] },
# ]
# select the item below.
# down = [
#   { chord = "down", extra_modifiers = ["shift"] },
# ]
# select the first item.
# first = [
#   { chord = "home", extra_modifiers = ["shift"] },
# ]
# select the last item.
# last = [
#   { chord = "end", extra_modifiers = ["shift"] },
# ]
# choose the selected item.
# activate = [
#   { chord = "enter", extra_modifiers = ["shift"] },
# ]
# close the menu.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.picker] the Space, terminal, attach and remote pickers
# select the row above.
# up = [
#   { chord = "up", extra_modifiers = ["shift"] },
# ]
# select the row below.
# down = [
#   { chord = "down", extra_modifiers = ["shift"] },
# ]
# open the selected row.
# activate = [
#   { chord = "enter", extra_modifiers = false },
# ]
# attach picker: open the session in a new Space.
# open_new_space = [
#   { chord = "shift+enter", extra_modifiers = false },
# ]
# close the picker, or step back from a confirm.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.theme_picker] the theme picker
# previous theme.
# up = [
#   { chord = "up", extra_modifiers = true },
# ]
# next theme.
# down = [
#   { chord = "down", extra_modifiers = true },
# ]
# move up a page.
# page_up = [
#   { chord = "pageup", extra_modifiers = true },
# ]
# move down a page.
# page_down = [
#   { chord = "pagedown", extra_modifiers = true },
# ]
# first theme.
# first = [
#   { chord = "home", extra_modifiers = true },
# ]
# last theme.
# last = [
#   { chord = "end", extra_modifiers = true },
# ]
# open the selected theme family.
# open_family = [
#   { chord = "right", extra_modifiers = true },
# ]
# back to the theme families.
# back = [
#   { chord = "left", extra_modifiers = true },
# ]
# keep the selected theme.
# activate = [
#   { chord = "enter", when = "!repeat", extra_modifiers = true },
# ]
# close and restore the previous theme.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.dir_picker] the go-to-directory picker
# select the row above.
# up = [
#   { chord = "up", extra_modifiers = true },
# ]
# select the row below.
# down = [
#   { chord = "down", extra_modifiers = true },
# ]
# move up a page.
# page_up = [
#   { chord = "pageup", extra_modifiers = true },
# ]
# move down a page.
# page_down = [
#   { chord = "pagedown", extra_modifiers = true },
# ]
# select the first row.
# first = [
#   { chord = "home", extra_modifiers = true },
# ]
# select the last row.
# last = [
#   { chord = "end", extra_modifiers = true },
# ]
# open the directory in a new tab.
# open = [
#   { chord = "enter", extra_modifiers = ["ctrl", "shift", "super"] },
# ]
# open the directory in a split.
# open_split = [
#   { chord = "alt+enter", extra_modifiers = true },
# ]
# list the selected directory.
# into = [
#   { chord = "tab", extra_modifiers = true },
#   { chord = "right", extra_modifiers = true },
# ]
# list the parent directory when the query is empty.
# parent = [
#   { chord = "left", extra_modifiers = true },
# ]
# show or hide hidden directories.
# toggle_hidden = [
#   { chord = "ctrl+.", match = "character", extra_modifiers = true },
#   { chord = "super+.", match = "character", extra_modifiers = true },
# ]
# close the picker.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.overview] the tab overview
# select the card to the left.
# left = [
#   { chord = "left", extra_modifiers = true },
# ]
# select the card to the right.
# right = [
#   { chord = "right", extra_modifiers = true },
# ]
# select the card above.
# up = [
#   { chord = "up", extra_modifiers = true },
# ]
# select the card below.
# down = [
#   { chord = "down", extra_modifiers = true },
# ]
# select the first card.
# first = [
#   { chord = "home", extra_modifiers = true },
# ]
# select the last card.
# last = [
#   { chord = "end", extra_modifiers = true },
# ]
# select the next card.
# next = [
#   { chord = "tab", extra_modifiers = true },
# ]
# go to the selected tab.
# open = [
#   { chord = "enter", extra_modifiers = true },
# ]
# close the overview.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.find] find in the terminal
# next match.
# next = [
#   { chord = "enter" },
#   { chord = "f3" },
# ]
# previous match.
# prev = [
#   { chord = "shift+enter" },
#   { chord = "shift+f3" },
# ]
# copy the selected match (smart_ctrl_c).
# copy = [
#   { chord = "ctrl+shift+c", match = "character", when = "smart_ctrl_c" },
#   { chord = "ctrl+c", match = "character", when = "smart_ctrl_c && selection" },
# ]
# close find.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.dialog] the restart dialog
# the choice above.
# up = [
#   { chord = "up", extra_modifiers = true },
# ]
# the choice below.
# down = [
#   { chord = "down", extra_modifiers = true },
#   { chord = "tab", extra_modifiers = true },
# ]
# the first choice.
# first = [
#   { chord = "home", extra_modifiers = true },
# ]
# the last choice.
# last = [
#   { chord = "end", extra_modifiers = true },
# ]
# choose.
# activate = [
#   { chord = "enter", when = "!repeat", extra_modifiers = true },
#   { chord = "space", extra_modifiers = true },
# ]
# close the dialog.
# cancel = [
#   { chord = "escape", when = "!repeat", extra_modifiers = true },
# ]
# [key_contexts.prompt] the session name prompt
# press the selected button.
# submit = [
#   { chord = "enter", extra_modifiers = true },
# ]
# the next button.
# next_button = [
#   { chord = "tab", extra_modifiers = ["ctrl", "alt", "super"] },
#   { chord = "down", extra_modifiers = true },
# ]
# the previous button.
# prev_button = [
#   { chord = "shift+tab", extra_modifiers = true },
#   { chord = "up", extra_modifiers = true },
# ]
# close the prompt.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.restore] the restore-previous-session prompt
# answer with the selected button.
# choose = [
#   { chord = "enter", extra_modifiers = true },
# ]
# switch the selected button.
# toggle = [
#   { chord = "up", extra_modifiers = true },
#   { chord = "down", extra_modifiers = true },
#   { chord = "left", extra_modifiers = true },
#   { chord = "right", extra_modifiers = true },
#   { chord = "tab", extra_modifiers = true },
# ]
# restore.
# accept = [
#   { chord = "r", match = "character", extra_modifiers = true },
#   { chord = "y", match = "character", extra_modifiers = true },
# ]
# start fresh.
# decline = [
#   { chord = "n", match = "character", extra_modifiers = true },
# ]
# start fresh and close the prompt.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.splash] the splash screen
# close the splash.
# dismiss = [
#   { chord = "enter", extra_modifiers = true },
#   { chord = "escape", extra_modifiers = true },
# ]
# quit.
# quit = [
#   { chord = "q", match = "character", extra_modifiers = true },
#   { chord = "ctrl+c", match = "character", extra_modifiers = true },
#   { chord = "ctrl+d", match = "character", extra_modifiers = true },
# ]
# show what's new.
# topic_1 = [
#   { chord = "1", match = "character", extra_modifiers = true },
# ]
# show the docs.
# topic_2 = [
#   { chord = "2", match = "character", extra_modifiers = true },
# ]
# show the changelog.
# topic_3 = [
#   { chord = "3", match = "character", extra_modifiers = true },
# ]
# start the walkthrough.
# topic_4 = [
#   { chord = "4", match = "character", extra_modifiers = true },
# ]
# [key_contexts.card] the server card on a stopped pane
# start the server.
# activate = [
#   { chord = "enter", extra_modifiers = true },
# ]
# [key_contexts.placeholder] a pane whose session has ended
# reopen the session.
# reopen = [
#   { chord = "enter" },
# ]
# [key_contexts.text] text fields in overlays: queries, names and values
# delete the character before the cursor.
# delete_back = [
#   { chord = "backspace", extra_modifiers = true },
# ]
# paste into the field.
# paste = [
#   { chord = "ctrl+v", match = "character", extra_modifiers = true },
#   { chord = "super+v", match = "character", extra_modifiers = true },
# ]
# select the whole field.
# select_all = [
#   { chord = "ctrl+a", match = "character", extra_modifiers = true },
#   { chord = "super+a", match = "character", extra_modifiers = true },
# ]
# move the caret left.
# caret_left = [
#   { chord = "left", extra_modifiers = true },
# ]
# move the caret right.
# caret_right = [
#   { chord = "right", extra_modifiers = true },
# ]
# move the caret to the start.
# line_start = [
#   { chord = "home", extra_modifiers = true },
# ]
# move the caret to the end.
# line_end = [
#   { chord = "end", extra_modifiers = true },
# ]
# delete the character after the caret.
# delete_forward = [
#   { chord = "delete", extra_modifiers = true },
# ]
# [key_contexts.transparency] the Transparency dialog
# the control above.
# up = [
#   { chord = "up", extra_modifiers = true },
# ]
# the control below.
# down = [
#   { chord = "down", extra_modifiers = true },
# ]
# decrease the value.
# left = [
#   { chord = "left", extra_modifiers = true },
# ]
# increase the value.
# right = [
#   { chord = "right", extra_modifiers = true },
# ]
# a larger step up.
# page_up = [
#   { chord = "pageup", extra_modifiers = true },
# ]
# a larger step down.
# page_down = [
#   { chord = "pagedown", extra_modifiers = true },
# ]
# the first control.
# first = [
#   { chord = "home", extra_modifiers = true },
# ]
# the last control.
# last = [
#   { chord = "end", extra_modifiers = true },
# ]
# apply.
# activate = [
#   { chord = "enter", extra_modifiers = true },
# ]
# close the dialog.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.caption] the walkthrough caption
# hide the caption.
# dismiss = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.rail] the Space rail and sidebar with keyboard focus
# the previous Space.
# prev = [
#   { chord = "left", when = "!rail_vertical", extra_modifiers = false },
#   { chord = "up", when = "rail_vertical", extra_modifiers = false },
#   { chord = "shift+tab", extra_modifiers = false },
# ]
# the next Space.
# next = [
#   { chord = "right", when = "!rail_vertical", extra_modifiers = false },
#   { chord = "down", when = "rail_vertical", extra_modifiers = false },
#   { chord = "tab", extra_modifiers = false },
# ]
# move the Space earlier (space_reorder).
# move_prev = [
#   { chord = "shift+left", when = "!rail_vertical", extra_modifiers = false },
#   { chord = "shift+up", when = "rail_vertical", extra_modifiers = false },
# ]
# move the Space later (space_reorder).
# move_next = [
#   { chord = "shift+right", when = "!rail_vertical", extra_modifiers = false },
#   { chord = "shift+down", when = "rail_vertical", extra_modifiers = false },
# ]
# the first Space.
# first = [
#   { chord = "home", extra_modifiers = ["shift"] },
# ]
# the last Space.
# last = [
#   { chord = "end", extra_modifiers = ["shift"] },
# ]
# open the Space, or commit a rename.
# open = [
#   { chord = "enter", extra_modifiers = ["shift"] },
# ]
# rename the Space.
# rename = [
#   { chord = "f2", extra_modifiers = ["shift"] },
# ]
# ask to delete the Space.
# delete = [
#   { chord = "delete", extra_modifiers = ["shift"] },
# ]
# open the Space's menu.
# menu = [
#   { chord = "shift+f10", extra_modifiers = false },
#   { chord = "contextmenu", extra_modifiers = ["shift"] },
# ]
# cancel a rename, or return to the pane.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.rename] renaming a tab in place
# keep the new name.
# commit = [
#   { chord = "enter", extra_modifiers = ["shift"] },
# ]
# keep the old name.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# [key_contexts.settings] the Settings panel
# the row above, or back to the sections.
# up = [
#   { chord = "up", extra_modifiers = true },
# ]
# the row below, or into the rows.
# down = [
#   { chord = "down", extra_modifiers = true },
# ]
# the previous section, or step the value down.
# left = [
#   { chord = "left", extra_modifiers = true },
# ]
# the next section, or step the value up.
# right = [
#   { chord = "right", extra_modifiers = true },
# ]
# change or open the row.
# activate = [
#   { chord = "enter", when = "!repeat", extra_modifiers = ["ctrl", "alt", "super"] },
# ]
# edit the row's value.
# edit = [
#   { chord = "shift+enter", when = "!repeat", extra_modifiers = true },
# ]
# back out one level, or close Settings.
# cancel = [
#   { chord = "escape", when = "!repeat", extra_modifiers = true },
# ]
# [key_contexts.space_field] a text field in the Space panel
# save the field.
# submit = [
#   { chord = "enter", extra_modifiers = true },
# ]
# close the field.
# cancel = [
#   { chord = "escape", extra_modifiers = true },
# ]
# delete the last character.
# delete_back = [
#   { chord = "backspace", extra_modifiers = true },
# ]
# select the whole field.
# select_all = [
#   { chord = "ctrl+a", match = "character", extra_modifiers = true },
# ]
# paste into the field.
# paste = [
#   { chord = "ctrl+v", match = "character", extra_modifiers = true },
# ]
# [key_contexts.pointer] mouse gestures
# the terminal takes the mouse (select, scroll) even when the program reads it; only the modifiers count.
# take_mouse = [
#   { chord = "shift+click", extra_modifiers = true },
# ]
# open the link under the pointer.
# open_link = [
#   { chord = "super+click", extra_modifiers = ["alt"] }, # macOS
#   { chord = "ctrl+click", extra_modifiers = ["alt"] }, # not macOS
# ]
# open the pane's menu.
# pane_menu = [
#   { chord = "right_click", extra_modifiers = ["ctrl", "alt", "super"] },
# ]
# [[key_sends]] sends up to 16 bytes to the program; only a person edits these.
# chord = "ctrl+alt+c"
# bytes = "\u0003"
# note = "Ctrl+C for the program"

# -- accessibility --
[a11y]
# Expose host chrome through AccessKit (VoiceOver / Orca). true|false.
os_tree = true
# Speak mail, attention, pane-title notices, and cursor-line changes. true|false.
announce = true

# -- spaces --
[spaces]
# Save the arrangement whenever it changes, after a short idle. true|false.
autosave = true

# -- remote spaces --
# SSH destinations whose running Spaces the host can list (issue #24).
# `ssh` names a Host alias from your SSH config. Authentication uses keys
# or ssh-agent only; unknown host keys are never accepted automatically.
# [[remote]]
# id = "devbox"        # a-z, 0-9 and '-'; unique
# ssh = "devbox"       # SSH config Host alias
# label = "Dev box"    # optional display name
```

All spacing values accept `0` through `128` physical pixels.

### Accessibility

`[a11y]` exposes host chrome through AccessKit (VoiceOver on macOS, Orca on
Linux). Both keys default on when the table is absent.

| Key | Default | Effect |
|---|---|---|
| `os_tree` | `true` | Register the AccessKit adapter at window create. `false` leaves the window unchanged. Startup only. |
| `announce` | `true` | Live-region speech for mail, attention, pane-title notices, cursor line, and selection. `false` keeps the tree and silences speech. Hot-reloaded. |

The tree covers the window, tab strip, pane names, command palette, splash,
find, theme picker, space rail, and the scroll chip. The focused pane's
visible lines are one Document node (plain text, caret offset, host
selection). Unfocused panes stay name and badge only. Scrollback is not
in the live node.

The tree always includes a live-region node named `announce`. A silent
frame keeps that node with an empty value. Mail depth rises, attention
prompts, and unfocused-pane title notices speak first (assertive).
Selection complete or copy speaks next (polite). Cursor-line speech
fires on pane focus or row change and coalesces to 400 ms. Two identical
utterances toggle a trailing zero-width space so the value still
changes. Audio is never the only channel.

The host republishes the tree after each dirty paint. The `RedrawRequested`
path calls `publish_a11y` after present. The adapter's `update_if_active`
does nothing until a screen reader attaches. A compositor expose that is
not dirty does not rebuild the tree.

### Transparency

The following keys control how much shows through. The layers work from back to front:

1. the desktop and whatever windows sit behind Prismattyc;
2. the **window ground** — `pane_backdrop` behind each pane, `chrome_bg` in
   the gaps and window padding — painted at alpha `window_opacity`;
3. the **background image**, if `background_image` is set, with its own
   `background_opacity` tint and `background_blur_px`;
4. each **pane surface** — padding, structural outline, spare grid pixels, and
   default-background cells — scaled by `pane_opacity_active` or
   `pane_opacity_inactive`;
5. the **glyphs**, cursor, badges, and explicit SGR backgrounds, always opaque.

`pane_opacity_active` and `pane_opacity_inactive` scale the alpha of each
pane's padding, structural outline, spare grid pixels, and default-background
cells. Cell colors still blend toward `pane_backdrop` (or toward the background
image when one is set). Values above `0.8` are hard to see; **use `0.6`–`0.8`**
for a visible difference between the focused pane and the rest. `1.0` leaves
the pane at the window alpha.

`pane_backdrop` is a theme key. Every built-in derives one: dark themes reuse
`chrome_bg`, light themes take a 6% darker `default_bg`, and a theme whose
`chrome_bg` is nearly its `default_bg` falls back to a darkened `default_bg`.
A `themes/*.toml` file may set `pane_backdrop = "#RRGGBB"` to override it. It
hot-reloads with the theme.

`overlay_opacity` controls the tint weight of the frosted command palette,
context menus, space picker, save-space prompt, and theme picker. It accepts
`0.0` through `1.0`. Remove the key to follow `pane_opacity_active`. The
in-frame blur still follows `background_blur_px` and `window_blur`. The key
hot-reloads with the rest of the config.

`tab_active_bg` is a theme key. The active tab chip fills with it.
Inactive chips keep `chrome_bg`. The default is `chrome_bg` blended toward
`chrome_fg` (8% on dark themes, 6% on light). A theme file may set
`tab_active_bg = "#RRGGBB"` to override it. It hot-reloads with the theme.
There is no `config.toml` per-colour theme-override table.

`hover_blend` controls immediate feedback on interactive chrome. It accepts
`0.0` through `0.3` and defaults to `0.10`. Dark themes blend the hovered
element toward `chrome_fg`; light themes use 80% of the value to darken it.
Hover composes over the current state, including `tab_active_bg`, and does
not animate. The key hot-reloads.

`window_opacity` below `1.0` makes the window ground and every default-
background cell translucent, so the desktop shows through — Ghostty's
`background-opacity`. Cells that carry an explicit SGR background stay opaque,
as do text, cursor, and badges. A dimmed pane is more translucent than the
focused one: its surface is painted at
`window_opacity × that pane's opacity`, so an inactive pane at `0.6` under a
`0.8` window shows more desktop than the active pane at `1.0`.

`chrome_opacity` sets the tab strip and the footer rail; it defaults to
`window_opacity`. The bars themselves become translucent; their text and
badges do not. Omit the key and the bars follow `window_opacity`.

When `chrome_style = "graphite"`, the command palette action `transparency`
opens a fixed 760×460 dialog that writes these keys. The list scrolls inside
the dialog. The right side is a live preview of the ground, the bars, and the
panes. Classic chrome does not list or open that dialog. Text, the cursor,
status dots, badges, the active tab chip, the command field, and the focus
ring stay opaque. X11 without a compositor stays opaque. Lowering
`window_opacity` from `1.0` on X11 or Wayland needs a restart.

When several windows attach to the same session, a pane is sized to the
smallest attached window. A larger window shows that pane at the top left
and fills the rest of its frame with the window ground — at
`window_opacity`, so on an alpha-capable path the frame is see-through
rather than a solid border. This is intentional; attach windows of similar
size if the look bothers you.

#### Support matrix

| Session | Present path | `window_opacity` | `window_blur` |
| --- | --- | --- | --- |
| Native Wayland (KWin, Hyprland, wlroots) | own `wl_shm` `ARGB8888` present | works | KWin 6.7+: works via `ext-background-effect-v1`. Hyprland: use a `windowrulev2 = blur` instead; see [docs/hyprland.md](hyprland.md) |
| X11 with a compositor | softbuffer, depth-32 ARGB visual | works | ignored, with a startup notice |
| XWayland (`unset WAYLAND_DISPLAY`) | softbuffer, depth-32 ARGB visual | works | ignored, with a startup notice |
| macOS | alpha-capable Core Animation present | works for the window ground; text and explicit backgrounds stay opaque | works through an AppKit backdrop; hot-reloads without recreating the window |
| Windows | softbuffer | untested, treated as unsupported | ignored, with a startup notice |
| `--gpu` | wgpu for opaque windows | transparency selects the platform CPU presenter | blur selects the platform CPU presenter |

On native Wayland the host bypasses softbuffer and presents its own
`wl_shm` `ARGB8888` buffers on the winit surface. ARGB8888 is one of the two
formats every Wayland compositor must accept, so the path is portable by
specification. softbuffer still serves X11, where its backend accepts
depth-32 visuals and a window created with an alpha visual carries
premultiplied ARGB. When no path can carry alpha the host prints one line at
startup and treats `window_opacity` as `1.0`; nothing else changes.

On macOS, the host uses an alpha-capable Core Animation surface. The
`window_opacity` value applies to the window ground. Text, the cursor, badges,
and explicit SGR backgrounds stay opaque. When `window_blur` is `true`, the
host adds an `NSVisualEffectView` behind the winit content view. It uses the
`underWindowBackground` material, `behindWindow` blending, and the active
state. Set `window_opacity` below `1.0` to make the backdrop visible. The host
adds or removes the effect view when you change the setting. The host keeps
the existing `background_image` and `background_blur_px` raster paths
unchanged.

`chrome_opacity` still needs a present path with per-pixel alpha, such as
macOS, native Wayland, or X11 with a depth-32 visual.

`window_blur` asks the compositor or AppKit to blur what is behind the
window. On KWin 6.7+ the host installs an `ext-background-effect-v1` blur for
the whole window when the key is `true`. Compositors without that protocol
(Hyprland and other wlroots compositors) apply blur compositor-side; the key
is then accepted and ignored with a startup notice.

The alpha visual is chosen once, when the window is created. On Wayland and
X11, raising or lowering `window_opacity` while the host runs applies on the
next frame only if the window already has an alpha visual; going from `1.0`
to anything lower needs a host restart, and the host says so on the next poll.
On macOS, the Core Animation present path already carries alpha. You can
change `window_opacity` while the host runs without recreating the window.

### Active tab and current space chip

The active tab chip (and the current chip in the spaces rail) is painted in a
variation of the focus colour: the focus colour blended 55 % over `chrome_bg`
on dark themes (45 % on light), toned further toward `chrome_bg` only as far
as needed for the title ink to reach WCAG AA (4.5:1). Ink is chosen for
contrast — light text on a dark chip, dark text on a light one — so the
selection reads at a glance whichever focus colour you pick. A theme file
that sets `tab_active_bg` pins the chip colour instead; the ink is still
chosen by contrast.

### Themes

Prismattyc ships 32 built-in themes:

| Config slug | Display name |
| --- | --- |
| `prismattyc-default` | Prismattyc Default |
| `prismattyc` | Prismattyc (match system) |
| `prismattyc-dark` | Prismattyc Dark |
| `prismattyc-light` | Prismattyc Light |
| `catppuccin-mocha` | Catppuccin Mocha |
| `tokyo-night` | Tokyo Night |
| `rose-pine-moon` | Rosé Pine Moon |
| `monokai` | Monokai (classic) |
| `monokai-pro` | Monokai Pro (CE) (MIT, Monokai Pro Community Edition) |
| `omarchy-tokyo-night` | Omarchy Tokyo Night |
| `omarchy-osaka-jade` | Omarchy Osaka Jade |
| `omarchy-matte-black` | Omarchy Matte Black |
| `monokai-dimmed` | Dimmed Monokai (MIT, iTerm2-Color-Schemes) |
| `monokai-remastered` | Monokai Remastered (MIT, iTerm2-Color-Schemes) |
| `monokai-soda` | Monokai Soda (MIT, iTerm2-Color-Schemes) |
| `monokai-vivid` | Monokai Vivid (MIT, iTerm2-Color-Schemes) |
| `dracula` | Dracula |
| `ghost` | Ghost |
| `japanesque` | Japanesque (MIT, iTerm2-Color-Schemes) |
| `hive-monochromatic` | Hive Monochromatic |
| `hive-two-tone` | Hive Two-Tone |
| `hive-tri-tone` | Hive Tri-Tone |
| `hive-complementary` | Hive Complementary |
| `hive-split-complementary` | Hive Split-Complementary |
| `hive-analogous` | Hive Analogous |
| `hive-triadic` | Hive Triadic |
| `hive-high-contrast-dual` | Hive High-Contrast Dual |
| `hive-muted-professional` | Hive Muted Professional |
| `hive-night-hive` | Hive Night Hive |
| `hive-monochromatic-light` | Hive Monochromatic Light |
| `hive-tri-tone-light` | Hive Tri-Tone Light |
| `hive-muted-professional-light` | Hive Muted Professional Light |

`prismattyc-dark` is the default for new installs and for a config without
`theme`. `prismattyc` follows the OS appearance (macOS, Windows, and desktops
that report one) and paints Prismattyc Dark or Prismattyc Light, so the Graphite
chrome, the terminal ground, text, cursor, and selection, and the macOS title
band all use one palette; it falls back to Dark when the system reports nothing.
`prismattyc-dark` and `prismattyc-light` pin one side. `prismattyc-default` is
the earlier palette and stays available by name. Any other theme, a theme file,
or `[theme_overrides]` keeps its own colors; overrides are re-applied after an
appearance switch.

The Graphite chrome follows the selected theme too. The three Prismattyc
themes paint the design brief's tokens exactly. Every other theme, and a
Prismattyc theme whose `chrome_bg` or `chrome_fg` is overridden, derives them:
the tabs bar, spaces bar, side rail, and sidebar from `chrome_bg` (the spaces
bar a shade off it), text from `chrome_fg`, the active chip from
`tab_active_bg`, panes, title rows, and dialogs from `default_bg`, and the
status dots from the theme's badge colors. Derived text is nudged toward
readable contrast when a theme's pair is too close. An explicit `bar_color`
still recolors both bars; without one, the bars follow the theme, and
`Ctrl+Shift+B` cycles Theme, Graphite, Harbor, Moss, and Plum. The focus-ring
spectrum and the light-cycle head stay brand chrome.

The Omarchy themes use palettes from the official Omarchy repository, with
window-control colors mapped to Prismattyc. Their [MIT notice](../crates/prismattyc-host/themes/OMARCHY-LICENSE.txt)
is included with the themes.

Monokai Spectrum has been removed. If your configuration selected it, set
`theme = "omarchy-tokyo-night"` or choose another theme from the picker.

Slugs and display names are case-insensitive. A bare name first checks a
`themes/` directory next to `config.toml`, then the embedded themes. This lets
`~/.config/prismattyc/themes/rose-pine-moon.toml` intentionally override a built-in.
Explicit paths must be absolute so theme selection does not depend on the
directory that launched Prismattyc.

Theme files are TOML data with identity/source metadata, terminal defaults,
host chrome tokens, optional cursor/selection pairs, and exactly 16 ANSI
colors. The embedded files under `crates/prismattyc-host/themes/` are complete
examples. Theme selection changes Default and ANSI 0–15; guest RGB colors and
the stock xterm 16–255 cube/grayscale pass through unchanged. The seven-color
Prismattyc focus spectrum is brand chrome and also remains independent.

Press `Ctrl+Shift+,` in `prismattyc-host` to open the keyboard-only theme settings
surface. `Up` / `Down` (or `Home` / `End`) previews the built-in themes live,
including host chrome and an ANSI 0–15 strip. Families with two or more
variants (Monokai, Hive) show a trailing `>` on the root list. `Right` opens
that family. `Left` returns to the root. `PageUp` / `PageDown` scrolls when
the current list is taller than the window. `Enter` atomically updates the
`theme` key in `config.toml` while preserving its comments and other keys;
`Escape` restores the exact pre-picker theme. Custom file themes remain valid
config choices, but the picker lists the curated built-ins.

### Complete settings editor

Open the **Settings** tab in the command palette and choose `full_settings`,
press `Cmd+,` or choose **Prismattyc → Settings…** on macOS, or run
`space_settings` / choose **Spaces settings…** from a Space chip menu.
Full Settings is on by default (`settings_panel = true`). Set
`settings_panel = false` to return to the compact Space settings menu; the
command palette's `full_settings` action always opens Full Settings directly.

The top search bar filters setting labels, TOML keys, and keybinding actions
across all 14 sections as you type; Escape clears the search before closing
Full Settings. Persistent section tabs show all 14 sections and your current
`N / 14` position so you can click any section directly, or use plain Left and
Right arrows on the section row. Down enters that section's settings. Up and
Down select rows; Up from the first setting returns to the section row. Left
and Right adjust booleans, numbers, and choices. Enter opens an editor with
Save, Reset / inherit, Reload from disk, and Cancel actions. In a text field,
arrows move the caret and Escape cancels the text edit. Escape from the editor
discards the draft. No Control modifier is needed for these navigation actions.
In the command palette, plain Left and Right select filter chips.

All accepted settings and keybinding actions have controls, including nested
accessibility, mux, and theme settings. Lists support adding, editing,
reordering, and removing entries. Keybinding fields capture the next chord;
removing every chord and saving disables the action. Reset restores its
inherited binding. Cursor and selection foreground/background colors save
and reset together. ANSI colors save as a complete set of 16. Remote
record deletion removes that record's extension fields too.

Save validates the complete edit before replacing the configuration. It
preserves unrelated settings, unknown fields, and comments. Concurrent edits
to unrelated fields merge. A changed field in an open draft requires Reload
from disk before saving it. A completed save with a directory-sync warning
has already replaced the file; do not repeat an Add operation because of
that warning. Live settings apply through the normal configuration watcher.
Each control describes when startup, platform, or daemon settings take effect.

The font picker offers the default chain, installed monospace fonts, custom
paths, and two additional bundled candidates, IBM Plex Mono and Commit Mono.
Their portable configuration identifiers are `bundled:ibm-plex-mono` and
`bundled:commit-mono`. They can also appear in `font_fallback`. Both use the
SIL Open Font License; their license texts ship with the application. The
default font remains unchanged. Environment font overrides retain precedence,
and the picker shows the primary face the host actually loaded. Selecting
an unreadable path retains the normal fallback chain.

Use **Open config.toml in editor** inside Full Settings or the `open_config`
palette action in the **Settings** tab to open `config.toml` in `$VISUAL`, then
`$EDITOR`, in a new terminal window. When neither is set, macOS and Linux use
`nano` in that window, and Windows opens Notepad (`notepad.exe`) in its own
window with no terminal window. The action creates the default template only when the
file is missing. It does not parse the file before opening the editor, so you
can repair malformed TOML.

```toml
# Optional standard macOS Command shortcuts. Off by default.
macos_shortcuts = true

# Host keybindings (keybindings). Each entry replaces every default chord for
# that action, including its macOS shortcut; list aliases explicitly; [] unbinds.
# Chord = mod+...+key with
# ctrl, shift, alt, super (cmd/meta/win) and a key: a letter, digit,
# punctuation (`\` `-` `=` `[` `]` `;` `'` `,` `.` `/` or spelled: backslash,
# minus, comma, ...), or enter, tab, backspace, delete, escape, space,
# insert, up, down, left, right, home, end, pageup, pagedown, f1-f24.
# A chord needs ctrl, alt, or super. Two actions on one chord, an unknown
# action, or a reserved input (plain ctrl+c, ctrl+2, ctrl+space,
# shift+insert, the ctrl+shift punctuation find fallbacks) reject the file.
# An active IME may consume ctrl+space or ctrl+2 before the host receives it.
# Use Shift+arrow or another available mark path when needed.
# Action names and defaults: `prismattyc-host --help`.
[keys]
split_right = "ctrl+alt+enter"
find = ["ctrl+shift+f", "ctrl+alt+f"]
copy = "super+c"       # replaces Ctrl+Shift+C
paste = "super+v"      # replaces Ctrl+Shift+V
# close_tab = []        # disable this action, including Cmd+W
command_palette = "ctrl+shift+p"
theme_picker = []
open_config = []
# Layout presets retile the current tab's existing panes. They do not spawn
# or close a pane. `layout_2` … `layout_9` still spawn until N panes.
# Presets are unbound by default. Bind them here if you want a chord.
# preset_single = []          # no-op when the tab has more than one pane
# preset_split_h = "ctrl+alt+h"  # even columns
# preset_split_v = "ctrl+alt+v"  # even rows
# preset_grid = "ctrl+alt+g"     # two rows; ceil(n/2) on top (3 panes → 2+1)
# preset_main_vertical = []      # focused pane left; others stacked right
# preset_main_horizontal = []    # focused pane top; others in a row below

# Mux defaults. prismattyc-host accepts this table and ignores it.
# pmux applies it; CLI flags and PMUX_* / PMUX_* still win.
[mux]
instance = "default"                 # $XDG_RUNTIME_DIR/prismattyc/pmux.sock
# socket = "/run/user/1000/prismattyc/pmux.sock"  # absolute; overrides instance
# attach_on_new = false              # default true: `pmux new` attaches in a TTY
# space_open_runs_commands = "agents"  # agents|all|none; `pmux space open --no-run` skips
# remote_size = "latest"               # latest|host; TTY attach fits, detach restores host
# allow_mixed_case_session_names = false  # default true; false limits labels to mailbox-address format
# program_status_display = false           # default true; display OSC 7501 reports only (program-status.md)
# experimental_activity = false          # default true; false turns the activity feed off live, no restart
# shell = "pwsh.exe"                    # unset: COMSPEC or cmd.exe on Windows
# resume_trusted = ["nvim", "lazygit"]  # commands a program may ask to resume; "*" trusts all (program-resume.md)
# resume_allow_elevated = false         # default false: a root pmux server takes no resume reports
# live_update = true                    # default true: Save and restart hands running sessions to the new pmux server
# pty_holder = true                     # Windows, default true: each pane's console runs in a pane holder process
```

`program_status_display` defaults to `true` and hot-reloads. It controls the
display of untrusted OSC 7501 program reports in pane status and the activity
monitor; it does not affect seat state or automation. See
[Program status reports](program-status.md).

Cmd+Q (quit) and Cmd+N (new window) are available by default.
`macos_shortcuts = true` adds Cmd+T (new tab), Cmd+W (close tab), Cmd+C/V/A
(copy, paste, select all), Cmd+F (find), Cmd+K (clear screen and scrollback),
Cmd+Shift+= (larger font), Cmd+- (smaller font), and Cmd+0 (reset font size). Use
`prismattyc-host --list-bindings` to print the active chords after config
overrides. An explicit `[keys]` entry that drops its Command chord keeps only
the listed chords; the host prints a warning naming the suppressed shortcut
so it can be added back as an alias. `[]` unbinds without warning.

On macOS, with `macos_shortcuts = true`, Cmd+Left and Cmd+Right send `^A` and
`^E` (line start and end) and Cmd+Backspace sends `^U`. The flag stays off by
default. Those three are bytes for the shell, not host actions, so they do
not appear in `[keys]`.

Home, End, and the arrow keys follow DECCKM. When the child turns application
cursor mode on (`CSI ? 1 h`, which `smkx` sends), unmodified keys use SS3
(`ESC O H`, `ESC O F`, `ESC O A` through `ESC O D`). Otherwise they use CSI
(`ESC [ H`, `ESC [ F`, `ESC [ A` through `ESC [ D`). A modifier keeps the
xterm CSI form `ESC [ 1 ; mod letter` whether or not DECCKM is on. Kitty
keyboard disambiguate also keeps the CSI form. Page Up, Page Down, Delete,
Insert, and the function keys are unchanged.

On macOS the runtime default for `focus_left` and `focus_right` is
`ctrl+alt+left` and `ctrl+alt+right` (Ctrl+Option+Left / Ctrl+Option+Right)
when `[keys]` does not set those actions. The generated template leaves
both keys commented, so a fresh config follows that default and
Option+Left / Option+Right reach the shell as word jumps (`ESC b` and
`ESC f`), matching Terminal.app and iTerm2. Linux uses `alt+left` and
`alt+right` when those keys are absent. Focus up and down stay
Option+Up and Option+Down, and those lines stay live in the template.
Uncommenting a line pins it on every OS: `focus_left = "alt+left"` focuses
the pane and does not send `ESC b`. A config written by an older build has
those two lines live at the portable chords; comment them out to follow
the platform default.

Any action can be rebound by its name in `[keys]`; a string binds one chord,
an array binds aliases, and `[]` disables it. The list command shows actions
with no active chord as `(unbound)`.

### Keys that act in one part of the app

Some keys only act in one part of the app, such as the terminal's selection
keys, the macOS menu, or the keys of an open overlay. They are bound under
`[key_contexts.<context>]`, so their names never clash with `[keys]`. The
contexts are `terminal`, `macos_menu`, and one per overlay: `palette`,
`menu` (context menus and the Space panel), `picker` (the Space, terminal,
attach and remote pickers), `theme_picker`, `dir_picker`, `overview`,
`find`, `dialog` (the restart dialog), `transparency`, `prompt` (the session
name prompt), `restore`, `splash`, `card` (the server card), `placeholder`
(a pane whose session ended), `caption` (the walkthrough caption), `rail`
(the Space rail or sidebar with keyboard focus), `rename` (renaming a tab),
`settings` and `space_field` (a text field in the Space panel). `text`
holds the keys text fields share: delete back and forward, paste, select
all, and caret moves. It serves the search fields of the palette, pickers,
directory picker, tab overview and find, the Transparency value, Settings'
text fields, and tab, Space and session names; the Space panel's field has
its own `space_field` keys. An overlay's own keys come first. The generated
template lists every action with its defaults.

`pointer` holds mouse gestures. Its chords name a mouse button (`click`,
`right_click`, `middle_click`) with modifiers, and mouse buttons work only
there:

```toml
[key_contexts.pointer]
# Open links with Alt+click instead of Ctrl+click (Cmd+click on macOS).
open_link = "alt+click"
```

`take_mouse` (Shift by default) lets the terminal select and scroll even
while the program reads the mouse; only its modifiers count. `pane_menu`
(right-click without Shift) opens a pane's menu.

A plug-in's views have their own contexts, named
`plugin.<plug-in id>.<view>`. Their actions and default keys come from the
plug-in's manifest, and you rebind them the same way:

```toml
[key_contexts."plugin.org.moonbase.example.main"]
refresh = "ctrl+r"
```

The activity monitor's views are `main`, `block` and `ascii`, and
[its keys](activity-monitor-ui.md#keys) list their actions. For example, to
move between seats with Ctrl+N and Ctrl+P instead of `j` and `k` in the main
view:

```toml
[key_contexts."plugin.org.moonbase.activity-monitor.main"]
down = ["down", "ctrl+n"]
up = ["up", "ctrl+p"]
```

`pmux render-status --json` lists the contexts open now under
`keys.contexts`, top first: the first one in the list gets a key before the
others.

On macOS, `terminal` also has `line_start`, `line_end` and `kill_line`
(Cmd+Left, Cmd+Right and Cmd+Backspace when `macos_shortcuts` is on) and
`word_left` and `word_right` (Option+Left and Option+Right). They send the
shell's own keys: Ctrl+A, Ctrl+E, Ctrl+U, Esc b and Esc f. Bind them on any
platform to send those bytes.

While an overlay is open it owns the keyboard: its bindings act, and any
other key types into its search field or does nothing. An overlay's `cancel`
must keep a key that works on every press: one with no `when`, or whose
`when` is `"!repeat"` or has a `"!repeat"` alternative. `cancel = []`, or a
cancel whose keys all need some other condition, is refused.

```toml
[key_contexts.terminal]
# / while scrolled back opens find; also use ? for it.
find_slash = [{ chord = "/", match = "character", when = "scrolled_back" },
              { chord = "?", match = "character", when = "scrolled_back" }]
# Turn the Shift+Insert paste fallback off.
paste_fallback = []

[key_contexts.macos_menu]
minimize = "super+alt+m"

[key_contexts.palette]
# Ctrl+J and Ctrl+K move through the palette, as well as the arrows.
down = ["down", "ctrl+j"]
up = ["up", "ctrl+k"]
```

A context binding may be a plain or Shift-only key. Written as a table, it
can also say:

- `match`: `"character"` matches the character the layout types,
  `"position"` matches the physical key, and `"either"` (the default) tries
  the position first, then the character. The same table form works in
  `[keys]`.
- `when`: a condition built from `guest_alt_screen`, `selection`,
  `select_mode`, `keyboard_select`, `scrolled_back`, `smart_ctrl_c`,
  `query_empty`, `super_held`, `family_collapsed`, `repeat` (the key is
  held down) and `rail_vertical` (the Space rail runs top to bottom),
  joined with `&&`, each optionally negated with `!`. Up to four
  such alternatives may be joined with `||`. `when` works in `[keys]` too:
  `copy`, `select_all`, `scroll_line_up` and `scroll_line_down` default to
  `"!guest_alt_screen || super_held"`, so they give way to a full-screen
  program unless Super is held, and an entry without its own `when` keeps
  that condition.
- `extra_modifiers`: modifiers the chord does not name that may also be
  held. `true` allows any, `false` none, and a list such as `["shift"]`
  allows exactly those. Without it, Super may be held too, as for every
  chord.

Two actions in one context cannot share a key that one key press could match
both ways. The config is refused unless their conditions exclude each other,
meaning one needs a fact the other negates.

Programs in the terminal rely on some keys: Ctrl+C, Ctrl+Space, Ctrl+2,
Shift+Insert and the find fallbacks. Binding one of them to an action in
`[keys]` is refused unless the entry says so on purpose, as in
`zoom_pane = { chord = "ctrl+c", confirm_reserved = true }`. The program in
the terminal then no longer receives that key, and the app prints a warning
when it loads the config.

`[[key_sends]]` binds a chord that sends fixed bytes to the program, at most
16 bytes. Use it to give a program back a key you bound to an action:

```toml
[[key_sends]]
chord = "ctrl+alt+c"
bytes = "\u0003"
note = "Ctrl+C for the program"
```

Layout presets (`preset_single`, `preset_split_h`, `preset_split_v`,
`preset_grid`, `preset_main_vertical`, `preset_main_horizontal`) retile
the current tab's existing panes. They do not spawn or close a pane.
That is the difference from `layout_2` … `layout_9`.
They are unbound by default. Bind them under `[keys]` if you want a chord.
`preset_single` is a no-op when the tab has more than one pane.
`preset_split_h` is even columns. `preset_split_v` is even rows.
`preset_grid` is two even rows with `ceil(n/2)` panes on top
(three panes become two plus one). `preset_main_vertical` puts the
focused pane on the left and stacks the others on the right.
`preset_main_horizontal` puts the focused pane on top and the others
in a row below. Zoom is cleared first, as for other retiles. A retile
that cannot satisfy pane minima leaves the layout unchanged and shows
a status message.

Arrange actions (`arrange_single`, `arrange_split`, `arrange_grid`,
unbound by default) grow or shrink the tab instead of only retiling it.
Growing spawns empty shells to fill the target with focus unchanged;
shrinking never closes panes, it zooms the focused pane and shows a
"still running" toast (Ctrl+Shift+Z restores the split).

## Layout

`layout` picks the arrangement. `bars` (the default) shows the tabs bar and
the spaces bar. `sidebar` replaces both with one tree of Spaces and their
tabs. Graphite and classic both honor `sidebar`.

Open the command palette's **Layout** tab and choose `chrome_layout` (the top
option), or open **Settings → Layout**. With Graphite chrome, `chrome_layout`
shows **Layout: Bars** and **Layout: Sidebar**; classic sets `layout` in
Full Settings or this file. A choice applies to the window at once, with no
restart. It is saved to `layout`, so other open windows follow it.

With `layout = "sidebar"`, drag the inner edge to resize the tree. The pointer
uses the column-resize cursor in Graphite and the left-right resize cursor in
classic, and the edge highlights while the pointer is on it. The width is
saved as `sidebar_width_px` (200–2000, default 256). A long name does not
change the width: names ellipsize, and the list scrolls. Double-click the
edge to return to 256. Dragging narrower than 200 snaps the sidebar closed.
Panes reflow on a short interval during the drag, and once more when the
button is released.

The sidebar can collapse to a 52 px icon strip. Use the chevron in the
sidebar header, `sidebar_collapse` (`Ctrl+Alt+Shift+S`, also in the command
palette), or drag the edge below 200. The strip shows an icon for each space
and each session, with the status dot and a tooltip for the full name. Click
a space icon to open that space. Click a session icon to focus that pane.
`+ New tab`, `+ New space`, and Commands sit at the bottom as icons. The strip
scrolls inside its fixed width. Expanding restores the last dragged width.
The collapsed state is saved as `sidebar_collapsed`.

`space_rail = "right"` docks that sidebar on the right, with the grip on its
left edge. Other `space_rail` values keep the sidebar on the left. The spaces
rail itself is not drawn while the sidebar is showing.

## Spaces rail

The rail shows the saved spaces (`spaces/*.json`, see `pmux space ls`) as
chips, the space counterpart of the tab strip. It is a view over the files:
a chip never owns a session.

Open the command palette and run `space_settings`. You can also right-click
a Space chip and select **Spaces settings…**. Changes are saved to this
configuration and apply to the running windows.

```toml
space_rail = "bottom"        # bottom (default) | left | top | right | off
space_reorder = false         # enable mouse and Shift+arrow reordering
space_rail_chip_cols = 0     # horizontal chip limit, 6-40; 0 = 28
space_rail_width_cols = 18   # side rail width in cells, 8-60
space_rail_pane_names = true # show live session names in a second row
```

`[spaces] autosave` defaults to true. Adding or closing a tab, terminal, or
agent session, changing a split or its ratio, using Arrange, dragging tabs
or panes, or moving a session between spaces saves the arrangement after a
short idle, about one second. The rail shows Saving…, then Saved. Manual
Save writes the same file immediately. `[spaces] autosave = false` opts out.
When that key is absent, the legacy `space_autosave` value applies. When
both are absent, autosave stays on. Autosave does not run while a space is
opening or being restored.

The daemon also refreshes saved working directories, foreground commands,
and agent bindings after they remain stable for about one second. These
changes are saved even when the pane arrangement stays the same.

Set `space_reorder = true` to drag saved Space chips in any rail or Graphite
sidebar, or focus the rail and use `Shift+Left` / `Shift+Right` (horizontal)
or `Shift+Up` / `Shift+Down` (vertical). The shared order is stored separately
from each Space layout and is also used by `pmux space ls`.

- `bottom` / `top`: one row of chips under the panes (above the Ctrl+Shift
  chord strip) or above the tab strip. Chips start at the left edge; each
  chip is as wide as its label plus the close cell, up to
  `space_rail_chip_cols` (longer names ellipsize). A compact `+` chip
  follows the last space.
- `left` / `right`: a fixed-width column with chips stacked from the top.
  Drag the inner edge to resize it. The width is saved as
  `space_rail_width_cols`. A long name does not resize the terminal area.
  With `chrome_style = "graphite"`, the column is 220 px at the default
  width of 18 (other widths scale by `cols / 18`, and with the window
  scale). A 44 px header lines up with the tabs bar. Each Space is a
  two-line chip (the name, then live pane names) and the list scrolls
  inside the column, so every Space stays reachable. The working count,
  the attention count, and the "Hold Ctrl Shift" hint stay in the footer.
  The inner edge uses the col-resize cursor. Classic columns are unchanged
  and still omit chips that do not fit.
- With `space_rail_pane_names = true`, each chip shows live session names in a
  second row at the terminal font size. Names update after a session moves or is renamed. A name disappears
  when its last live pane exits.
  Long lists are clipped inside the chip. Open its context menu for full names.
- The rail is part of the host geometry: pane content shrinks by the rail's
  row or column, and PTY sizes follow. Chips that do not fit are not shown,
  except a Graphite left or right column, which scrolls them inside the
  fixed column instead.
- Chips are listed oldest first. Saving or renaming keeps their order. The
  current space sits on `tab_active_bg` (the same lift as the active tab)
  with a focus-colour title, a marker line, and a dot where the `×` would
  be. The host knows its space from `PMUX_SPACE`, a chip click, or `pmux
  space open` from a terminal; when it does not (a bare launch or `pmux
  attach --all`), it marks the one saved space whose tabs match the live
  tabs. The rail re-reads the directory once a second, so `pmux space
  save` / `rm` from a terminal update it.

Every click answers with a toast on the focused pane: "opening space
NAME", "NAME is the current space", or why nothing happened.

Mouse:

| Press | Effect |
|---|---|
| left click on a chip | switch to that space in this window (`pmux space open NAME --no-attach`); a fresh bare window is populated too |
| left click on `×` | arm the delete confirm on that chip; a second click, Enter, or Delete removes the file |
| right click on a chip | open the Space context menu, including Rename |
| middle click on a chip | arm the delete confirm |
| left click on `+` | a dialog asks for a new Space name; Enter creates one fresh shell and opens it in this window; Esc cancels |

Keyboard (palette actions, unbound by default; bind them under `[keys]`):

| Action | Effect |
|---|---|
| `space_rail_focus` | move focus to the rail: ←/→ (↑/↓ on a side rail) or Tab step over the chips and `+`, Enter opens (or creates a fresh Space on `+`), F2 renames, Delete asks, Esc returns to the pane |
| `space_rail_context_menu` | open the same menu as right-click on a space, session (tab), or pane row in the sidebar or vertical rail; Menu or Shift+F10 while the rail is focused also works |
| `space_rail_next` / `space_rail_prev` | open the neighbour of the current space, wrapping |
| `save_space` | save the current Space arrangement |
| `open_space` / `delete_space` | the filtered pickers over the same files |
| `move_pane_to_space` | move the focused session or blank terminal into another saved Space |

Each window has its own Space view. Opening a Space in a second window
leaves the first window unchanged. Windows on different Spaces use different
sessions. Move pane and Move session transfer running work to another Space.
The source view removes the transferred work. Moving its last session leaves
an empty view.

The current space cannot be deleted from the rail; open another space first.
A name that already exists, or one with `/` or `..`, keeps the dialog open
and shows why.

### Remote Spaces over SSH

`[[remote]]` entries add one chip per SSH destination to the Space rail,
after the `+` (issue #24). Select a chip to connect and list the running
Spaces on that machine; select it again to refresh. Its glyph shows the
state: `○` not connected, `…` connecting, `●` connected, `!` failed (the
list shows the full error and a Retry row). Choosing a running Space opens
a new tab attached to that Space's active session. Each entry has
a unique `id` (`a-z`, `0-9`, inner `-`), an `ssh` Host alias from your SSH
config, and an optional `label`. User, port, keys and proxies belong in
`~/.ssh/config`; the alias may not start with `-` or contain spaces, `@`,
`:` or shell characters.

A catalog request runs `ssh -T -o BatchMode=yes -o ConnectTimeout=10 --
ALIAS pmux space catalog` only on an explicit connect or refresh, never
in the background. `BatchMode` means authentication uses keys or
ssh-agent only: a password or passphrase prompt, or an unknown or changed
host key, becomes a visible error instead of a hidden prompt. Verify a new
host once with `ssh ALIAS` in a terminal. Requests stop after 20 seconds
or 1 MiB of output. `pmux` must be on the remote non-interactive `PATH`,
and the remote `pmuxd` must already be running; the host never installs
software or starts a daemon remotely.

The attach tab runs `ssh -t -o BatchMode=yes -o ConnectTimeout=10 -- ALIAS
pmux attach --session-id ID --space-id SPACE`. Only the session and Space
ids from the catalog reach the remote command. The remote refuses with
"refresh the Space list" when that Space no longer owns the session (for
example after the remote daemon restarted), and it never starts a daemon.
Resizing the tab resizes the remote session through SSH. Closing the tab
ends the local `ssh` only; the remote session keeps running. The remote
needs a terminfo entry for the tab's `TERM`.

## Hot reload

The host polls the config file's mtime once a second (not inotify). Saving
the file applies changes on the next poll tick:

- `focus_border` — recolors immediately; deleting the key reverts to default.
- `theme` — swaps terminal defaults, ANSI 0–15, cursor/selection, and host
  chrome immediately; deleting the key restores Prismattyc Default.
- `selective_border_rings` — off unless the file sets it true. Partial frames
  then restore and re-stroke only rings that change (focus, pulse, sweep, or
  damage under the ring). Deleting the key turns that off again.
- `focus_border_animation` — takes effect on the next focus change; switching
  to `"none"` (or deleting the key) settles any in-progress sweep.
- `focus_border_animation_ms` / `focus_border_animation_head` — apply from
  the next sweep; deleting a key restores its default (280ms / head on).
- `reduced_motion` — applies immediately; `true` settles any in-progress
  sweep into the ring and shows the backdrop behind a dialog without its
  fade-in; deleting the key restores both. The system's own settings apply
  without this key: Reduce motion (macOS), Animation effects off (Windows) or
  GNOME animations off also show the backdrop at once, and Reduce
  transparency (macOS), Transparency effects off (Windows) or GNOME's
  high-contrast theme make it dim without blurring. They are read each time a
  dialog opens.
- `splash` — startup only; a reload does not show or hide an already-open
  splash. Default true. The first window shows it even when sessions are
  already running. `--no-splash` and `PRISMATTYC_NO_SPLASH` still hide
  it when this key is true. Later windows skip it.
- `splash_animation` — applies immediately while the splash is showing;
  `false` freezes the art static, deleting the key restores the animation.
- `hover_blend` — applies immediately to strip, rail, and scrollbar hover;
  deleting the key restores `0.10`.
- `[keys]` — the key table is rebuilt on the next poll and the Ctrl+Shift
  chord strip relabels; deleting an entry restores that action's defaults.
  A conflicting or unparsable entry rejects the whole save (banner), so the
  previous bindings stay live.
- `background_image` / `background_opacity` / `background_blur_px` —
  re-decode on the next poll. Deleting `background_image` restores the
  flat theme background.
- `pane_opacity_active` / `pane_opacity_inactive` — repaint the pane surface
  (padding, outline, spare grid pixels, and default-background cells) on the
  next poll. Deleting a key restores 1.0.
- `window_opacity` / `chrome_opacity` — repaint on the next poll **when the
  window was created with an alpha visual**. Going from `1.0` to a lower value
  needs a restart; the host prints one line saying so. Deleting a key restores
  1.0 (opaque).
- `window_blur` — hot-reloaded. On macOS, the host adds an
  `NSVisualEffectView` behind the content view. It uses the
  `underWindowBackground` material with `behindWindow` blending. On native
  Wayland, it uses `ext-background-effect-v1`. It is accepted and ignored
  with a notice when the platform cannot provide blur. On Hyprland
  use a `windowrulev2 = blur` instead (see
  [docs/hyprland.md](hyprland.md)).
- `font` / `font_fallback` / `font_px` — reloads the font chain and recomputes
  the cell grid at the current window size.
- `font_ligatures` / `font_features` — update host-only terminal-grid shaping
  without changing PTY dimensions. The default is off; when enabled, the
  default features are `calt` and `liga`.
- `window_padding_px` / `pane_gap_px` / `pane_padding_px` — reflows pane
  slots, terminal content, and tab content immediately, including PTY sizes
  and hit-testing; deleting a key restores its 5px default.
- `space_rail_pane_names` — shows live session names in each chip. Set it to `false` to restore one-row chips.
- `space_rail` / `space_rail_chip_cols` — moves or hides the spaces rail and
  reflows the panes around it on the next poll; deleting a key restores
  `bottom` / 0 (28-cell cap).
- `pane_titles` — hot-reloaded. `focused` (default) shows the focused pane
  OSC title in the title row of a selected multi-pane tab. `hover` keeps
  the preview shown while hovering a pane handle only. An unfocused pane whose title
  changes still lingers in the title row for `bell_toaster_ms` and tints
  its handle. Deleting the key restores `focused`.
- `link_click` — hot-reloaded, default `plain`. This applies to OSC 8 links
  and detected HTTP(S) URLs. A click opens after release only when press and
  release stay on the same link within half a cell; drags select text and
  double/triple-clicks select a word/line. `modifier` requires Ctrl-click on
  Linux or Command-click on macOS. Unmodified clicks still go to programs
  using mouse reporting.
- `drag_toaster` — applies to the next drag; deleting the key restores
  `true`.
- `toasts` — hot-reloaded, default `all`. Status toasts are the chips that
  answer Space, move, save, and restore actions ("cairn: view applied; 3
  reused sessions…"). `errors` shows only failures and refused requests;
  `off` shows none. A stricter level clears a live status chip it now
  hides. Every status message, shown or hidden, stays in Recent messages:
  Settings → Recent messages…, or the `recent_messages` palette action.
  Bell, pasted-image, write-fail, and drag chips keep their own keys.
  Settings → Toasts writes this key; deleting it restores `all`.
- `visual_bell` / `audible_bell` / `bell_toaster` / `bell_toaster_ms` /
  `os_notify_bell` — apply to the next BEL; deleting a key restores its
  default (flash, sound, and toaster on, 10s linger; OS notification off).
  Reopening a log-backed session restores its output without replaying old
  bells or agent-attention alerts. New alerts still use these settings.
- `pane_visual_bell` — hot-reloaded, default `false`. With `visual_bell = true`,
  replaces the full-window flash and visible-pane BEL toast with a two-pixel
  inverted perimeter for 120 ms. Repeated bells coalesce without extending the
  deadline. Occlusion, view replacement and geometry changes cancel the accent.
  Hidden-pane toast/attention handling, sound and OS notifications are unchanged.
  Disabling the option clears a live accent; it does not replay it in the old mode.
- `walkthrough_audio` — apply to the next walkthrough clip. Deleting the
  key restores `true`. Missing clips, `false`, or no player leave captions
  unchanged. `walkthrough_voice` is generation-time only;
  playback uses bundled clips.
- `attention_sound` / `attention_badge` / `os_notify_attention` — apply to
  the next agent-attention signal; deleting a key restores sound, badge, and
  OS notifications. Attention OS notifications still throttle per pane.
  Turning `visual_bell` or `bell_toaster` off settles a lit flash or live
  BEL toast immediately. A write-fail chip
  (` input disconnected — reopen the pane `) stays until it expires or you
  click it.
- `[a11y] os_tree` — startup only. `false` skips AccessKit registration.
  The window looks and behaves as it did before this key existed. A reload
  that flips the key does not attach or detach the adapter; restart the
  host. Deleting the table restores the default (`true`). While the
  adapter is live, each dirty paint republishes the chrome tree.
- `[a11y] announce` — hot-reloaded. `false` keeps the AccessKit tree and
  silences live-region speech. Deleting the key restores the default
  (`true`).
- `panes` — startup only; a reload logs a reminder and changes nothing.

A save that fails parsing or validation is rejected as a whole: current
settings stay live, and the window shows a coral footer bar
(`config rejected: <reason>`) until the next valid save clears it. A config
that was already invalid at startup shows the same bar once the window opens.
The bar yields to the Ctrl+Shift chord cheat-sheet while held.

Live PTYs and scrollback are preserved by a reload. A font or spacing change
resizes the grid the same way a window resize does — which, like a window
resize, clears any in-progress selection.

Reloads only ever apply real, parseable file content: a briefly missing or
zero-length file (editors rename or truncate mid-save) is skipped. To reset
everything to defaults at runtime, save a file containing just a comment
(`# defaults`).

The poller watches `config.toml`, not a custom theme file. After editing a
custom theme, save `config.toml` again to load the new palette.

### Theme overrides

`[theme_overrides]` recolours keys of the named theme without copying a
theme file. The template lists every key commented at the
prismattyc-default value; uncomment one to change it. Values are `#RRGGBB`.
`ansi` must list 16 colours. `cursor_fg`/`cursor_bg` and
`selection_fg`/`selection_bg` come in pairs. Overrides apply on top of any
theme, including one picked with `theme_picker`, and hot-reload with the
file. A bad value rejects the whole file with a stderr message, so the host
keeps its last good palette.

```toml
theme = "monokai"

[theme_overrides]
attention_badge = "#ff8800"
```

Unbound `[keys]` actions are listed commented (`# swap_pane_prev = []`) so
the action name is discoverable. Uncomment and set a chord to bind one.

## New panes and tabs

Choose a default in **Spaces settings → Session names**:

| Setting | New tabs, splits, and layout expansion |
|---|---|
| `session_naming = "ask"` (default) | Show the naming popup. Choose Create or Blank terminal. |
| `session_naming = "auto"` | Assign a suggested name and create a managed session. |
| `session_naming = "blank"` | Open a local login shell without a session or mailbox. |

The preference persists across launches. These direct actions override it:

| Action | Default shortcut | Result |
|---|---|---|
| `new_blank_tab` | Ctrl+Alt+Shift+T | New blank tab |
| `blank_split_right` | Ctrl+Alt+Shift+E | Blank split to the right |
| `blank_split_down` | Ctrl+Alt+Shift+D | Blank split below |
| `new_session_tab` | Ctrl+Alt+Shift+N | New automatically named session tab |
| `session_split_right` | Ctrl+Alt+Shift+R | Session split to the right |
| `session_split_down` | Ctrl+Alt+Shift+B | Session split below |

You can rebind these actions under `[keys]` or run them from the palette.
Session labels preserve mixed case and spaces by default, in the naming
popup and with `pmux new`. The mailbox address is derived from the label in
lowercase. Label lookup is case-sensitive: `Graphite-Main` and
`graphite-main` are different labels and may coexist, with separate
mailboxes. To limit new labels to the lowercase mailbox-address format, set
`allow_mixed_case_session_names = false` under `[mux]`. Existing saved Space
labels continue to restore when this setting is off.
Blank terminals belong to the Space view where you open them. Switching
Spaces hides that view and keeps its shells running. Returning restores
its tabs, split layout, and focus.

To move a blank terminal, right-click its pane and select **Move pane to space**.
Select the destination Space. The terminal leaves the current view and
appears in the destination. Its process, directory, and scrollback stay intact.

### Command lookup in login-shell panes

On Unix, a login shell starts with the pane's environment and then reads its
startup files. On stock macOS, zsh's system login profile can move system
directories ahead of a directory you prepended to `PATH`. To give your
directory priority, prepend it in `~/.zprofile`.

In the MoonbaseOS sandbox, the system profile adds `~/.local/bin` and
`~/bin` to `PATH` when those directories exist and are missing. Your own
login profile takes effect afterward. If it replaces `PATH`, that value
wins, even if it drops those directories. Run `command -v <command>` in
the pane to see which executable the shell will use.

### Alternate-screen scrollback

Full-screen TUIs keep the classic live-only view by default. Set
`alt_screen_scrollback = true` (or `--alt-screen-scrollback`, or
`PRISMATTYC_ALT_SCREEN_SCROLLBACK=1`) to keep rows the TUI scrolls off the
top of its screen reachable in host scroll, scrollbar, and selection. The
wheel targets the pane under the pointer without moving focus. Exiting the
TUI leaves its retained rows in the shell's scrollback. The three sources
OR together: there is no flag to force the setting off when the config file
enables it, and toggling it hot-reloads only for panes opened afterwards —
already-open panes keep the value from spawn. See
`docs/scrollback-triage.md`.

### Restore blank terminals after restart

Managed sessions can start automatically at login with **Start at login and
restore workspace**, or `start_at_login = true`. New installations default
off; existing saved workspaces default on after upgrade. See
[Login and workspace restore](login-restore.md) for commands, platform
services, and restore limits.

Enable **Spaces settings → Restore blanks**, or set
`restore_blank_terminals = true`. The default is `false`.
Prismattyc saves blank terminal tabs, split ratios, directories, and focus
for each Space view in this window. Reopening restores the active view.
Other views restore when you first open them.

Restoration opens fresh login shells in the saved directories. It does not
restore shell variables, running commands, or scrollback. If a directory
no longer exists, the shell starts in your home directory. Managed sessions
keep their existing processes. Closing the window ends its local shells.
Turning the setting off removes this window's saved blank terminal layout.

### Go to a directory

`go_to_directory` (**Ctrl+Shift+H**, or **Cmd+Shift+G** on macOS, and in the
palette) opens a list of folders, starting in the focused pane's folder. For
a pane run by the pmux server, the server reports that folder. For a blank
terminal it is the folder the shell last reported (OSC 7), else the
program's own folder.

- Type to filter the folders by name. A path that starts with `/` or `~`
  (or a drive letter on Windows) goes to that folder.
- **Enter** opens a new tab in the highlighted folder; the first row, `.`, is
  the folder being listed. **Alt+Enter** splits the focused pane there
  instead. Clicking a row opens it like Enter.
- **Tab** or **Right** opens a folder in the list. **Backspace** on an empty
  query or **Left** goes up a level.
- **Cmd+Shift+.** (Ctrl+Shift+. elsewhere) shows or hides hidden folders.
- **Cmd+V** or **Ctrl+V** (and Ctrl+Shift+V) pastes the clipboard's first line
  into the query, so a pasted path goes to that folder.
- **Esc** closes the list.

The new terminal is opened the way a new tab or split is: a managed session
with a suggested name, or a blank terminal with `session_naming = "blank"`
or when the pmux server is not running. A program already running in the
focused pane is never typed into. If the pane's shell reports a folder on
another machine, as in a shell reached with `ssh`, the list says so instead
of showing this machine's folders.

### Find an existing terminal

Press **Ctrl+Shift+O**, or run `terminal_switcher` from the palette.
Search by Space, session name, terminal title, or directory. Press Enter to
switch to the existing terminal. Blank terminals in this window and live
managed sessions appear together. A closed or moved target shows a message
instead of creating a replacement session.

### See every tab at once

Press **Ctrl+Shift+G**, or run `tab_overview` from the palette. Every tab
in this window's Space views appears as a card with a live preview, so you
can find a tab by its layout before you switch to it. The selected card is a
scaled-down picture of the tab; the others show each cell as a block of its
colors. Other Spaces appear as cards with their names and open the Space.

Use the arrow keys to move, type to filter by tab or Space name, and press
Enter to open the selected card. Escape or Ctrl+Shift+G closes the overview
and leaves the tab in front unchanged. You can also click a card. Opening the
overview does not resize any pane, so programs in your tabs do not redraw.

Cards stay live while the overview is open: when a program writes to a tab,
its card follows, at most ten times a second, and cards for tabs that did not
change are not drawn again. With `reduced_motion = true`, or the system's
reduce motion setting, cards are a snapshot taken when the overview opens and
again each time the selection moves.

### Space order and Git tab labels

Spaces appear oldest first. Saving or renaming a Space keeps its position.
For older Space files, Prismattyc uses the file creation time when available.
Otherwise, it uses the saved timestamp.

Each tab shows Git information for its focused pane when that pane is in a
local Git working tree. The label includes the repository and branch.
An asterisk (`*`) indicates working-tree changes. A detached HEAD shows the
short commit ID. The label refreshes in the background within a few seconds.
Narrow tabs prioritize the branch and dirty marker. Hover over the tab to
show its full title and Git information. Panes outside a Git working tree
keep their usual titles.
