# pmux Extraction Inventory: Prismattyc-Only vs. Standalone Pieces

This document inventories every source module in `crates/prismattyc-mux/src/`,
all host launch paths, host side files, product plumbing, shared config files,
`PRISMATTYC_*` environment variables, crate dependencies, and `prismattyc-host`
reverse dependencies as of `origin/main` (`6112252a`).

Classifications used below:
- **standalone core** — required by the standalone `pmux` multiplexer with no
  dependency on the Prismattyc desktop host.
- **host-only** — exists solely for `prismattyc-host` or Prismattyc desktop
  product packaging/distribution.
- **shared** — used by both `pmux` (daemon/CLI/attach) and `prismattyc-host`;
  must either move to a shared crate (`pmux-protocol` / `pmux-client` /
  `pmux-vt`) or be split behind a hook/feature.
- **unclear** — evidence does not yet uniquely determine standalone vs.
  host-only ownership (reason noted).

---

## 1. Host Launch Paths in CLI & Attach

| Path / Location | Trigger | Used By | Classification | Proposed Home |
| --- | --- | --- | --- | --- |
| `bin/pmux.rs:1566-1723` | `pmux attach --all` / `pmux tab attach --all` locates `prismattyc-host` (`PRISMATTYC_HOST` or `PATH`) and spawns it with `prismattyc-host.log` | CLI, host | host-only | Prismattyc (or configurable GUI-open hook in `pmux`) |
| `bin/pmux.rs:5091` | Attach under registered `prismattyc-host` writes `{stem}.attach-tabs.json` | CLI, host | host-only | Prismattyc / host hook |
| `bin/pmux.rs:6631` (`bin/pmux/spaces.rs`) | `pmux space open` opens sessions in `prismattyc-host` unless `--no-attach` or `--tty` | CLI, host | shared (CLI verb standalone; host launch hook host-only) | `pmux repo` (CLI) + Prismattyc (GUI launcher) |
| `bin/pmux.rs:7284` | `pmux layout apply space` opens restored sessions in `prismattyc-host` | CLI, host | shared (layout apply standalone; host launch host-only) | `pmux repo` + Prismattyc |
| `bin/pmux-attach.rs:1020,2219,3692` | `PRISMATTYC_HOST=1` adjusts rail/tab chrome, scroll chrome, and mouse wheel handling when nested under `prismattyc-host` | attach, host | shared | `pmux repo` (generic host-capability flag or `PRISMATTYC_HOST` compat) |

---

## 2. Host Side Files Next to the Socket

| Side File | Writer / Reader | Classification | Proposed Home |
| --- | --- | --- | --- |
| `pmux.host.pid` | `host_register.rs` (host writes, CLI reads to detect live host) | host-only | Prismattyc |
| `pmux.host.ack` | `host_register.rs` / `attach_tabs.rs` (host acknowledges tab open) | host-only | Prismattyc |
| `pmux.host.theme.json` | `host_theme.rs` (host writes active theme; CLI/attach reads) | host-only | Prismattyc |
| `pmux.host.render.json` | `host_render_status.rs` (host writes render guards; `pmux render-status` reads) | host-only | Prismattyc |
| `pmux.attach-tabs.json` | `attach_tabs.rs` / `host_tabs.rs` (CLI requests host tabs; host consumes) | host-only | Prismattyc |
| `prismattyc-host.log` | `bin/pmux.rs:1716-1723` (detached host stdout/stderr next to socket) | host-only | Prismattyc |

---

## 3. Product Plumbing & Shared Configuration

| Area | Modules | Evidence | Classification | Proposed Home |
| --- | --- | --- | --- | --- |
| Release updater | `release_update.rs`, `release_update/{complete,monitor_launcher,progress,rollback_target}.rs` | Hard-codes `moonbase2090/Prismattyc`, handles `Prismattyc.app` / DMG / MSI and `prismattyc-host` binaries | shared (mechanism) / host-only (product slug & app bundle) | Split: standalone `pmux` updater in `pmux repo` (`moonbase2090/pmux`), app updater in Prismattyc |
| Source dev updater | `update.rs` | Walks repo for `crates/prismattyc-host` + `crates/prismattyc-mux`, runs `scripts/install-prismattyc-host-macos.sh` | host-only | Prismattyc |
| Uninstaller | `uninstall.rs` | Removes `prismattyc-host`, `prismattyc-host.desktop`, app bundle, PATH shims | host-only (app parts) / standalone (pmux uninstall) | Split between Prismattyc and `pmux repo` |
| Login supervision | `login.rs` | Registers `pmuxd` login service (launchd / systemd / Windows startup) | standalone core | `pmux repo` (re-brand service labels in Phase 4) |
| macOS PATH shim | `path_shim.rs` | Links app-bundled `pmux` from `Prismattyc.app/Contents/MacOS/` onto PATH | host-only | Prismattyc |
| Walkthrough | `walkthrough.rs` | Interactive tutorial shared with `prismattyc-host` | shared | `pmux repo` (CLI tutorial) or Prismattyc (host UI) |
| Config & keymaps | `config.rs`, `keys_config.rs` | Reads `[mux]` table from `$PRISMATTYC_CONFIG` / `~/.config/prismattyc/config.toml`; host reads the same file | shared | `pmux repo` (with neutral `~/.config/pmux/config.toml` + legacy fallback in Brief E) |

---

## 4. `PRISMATTYC_*` Environment Variables in `crates/prismattyc-mux/src/`

All 21 `PRISMATTYC_*` identifiers referenced in `crates/prismattyc-mux/src/`:

| Variable | Refs | Used By | Classification | Proposed Home |
| --- | --- | --- | --- | --- |
| `PRISMATTYC_PANE_ID` | 23 | mux (`live.rs`), CLI (`whoami`, `mail`), host | shared (legacy pane ID; pair with `PMUX_PANE_ID` in Brief E) | `pmux repo` (dual-export during transition) |
| `PRISMATTYC_SESSION_ID` | 13 | mux (`live.rs` strips on spawn), CLI | standalone core (legacy scrub) | `pmux repo` |
| `PRISMATTYC_HOST` | 10 | CLI (`bin/pmux.rs`), attach (`bin/pmux-attach.rs`), host | host-only | Prismattyc / compat check |
| `PRISMATTYC_REPO` | 8 | CLI (`update.rs:97`, CLI tests in `bin/pmux.rs`) | host-only | Prismattyc |
| `PRISMATTYC_ATTACH_PTY` | 7 | attach (`bin/pmux-attach.rs`) | standalone core (rename to `PMUX_*` later) | `pmux repo` |
| `PRISMATTYC_CONFIG` | 5 | mux (`config.rs`), host | shared | `pmux repo` (with `PMUX_CONFIG` fallback in Brief E) |
| `PRISMATTYC_SPACES_SOCKET` | 5 | CLI (`bin/pmux.rs:709`), attach (`bin/pmux-attach.rs:5873`, set & cleared), mux (`default_space.rs:104` cleared, `layout_file.rs:710` read), host | shared | `pmux repo` |
| `PRISMATTYC_NO_LOGIN_SERVICE` | 3 | mux (`login.rs`) | standalone core | `pmux repo` |
| `PRISMATTYC_ATTACH_POLL` | 2 | attach (`bin/pmux-attach.rs`) | standalone core | `pmux repo` |
| `PRISMATTYC_DEFAULT_PLUGINS` | 2 | mux (`plugins/`) | standalone core | `pmux repo` |
| `PRISMATTYC_EXPERIMENTAL_RICH` | 2 | daemon (`bin/pmuxd.rs:35,54`, also `--experimental-rich`) | unclear (rich-input experiment read by `pmuxd`; verify if standalone attach uses it) | `shared crate` / `pmux repo` |
| `PRISMATTYC_FD_ISOLATED` | 2 | mux Unix test only (`control.rs:15217,15225`) | standalone core (test-only hook; exclude from runtime contract) | `pmux repo` |
| `PRISMATTYC_FOCUS_BORDER` | 2 | attach (`bin/pmux-attach.rs`) | standalone core | `pmux repo` |
| `PRISMATTYC_TEST_MAPPED_READY` | 2 | mux tests / startup sync | standalone core (test hook) | `pmux repo` |
| `PRISMATTYC_UNSUPERVISED` | 2 | CLI (`bin/pmux.rs:1261,1264`) | standalone core | `pmux repo` |
| `PRISMATTYC_ATTACH_DRAIN_PROBE` | 1 | attach (`bin/pmux-attach.rs`, test probe) | standalone core | `pmux repo` |
| `PRISMATTYC_ATTACH_READ_COUNT` | 1 | attach (`bin/pmux-attach.rs`, test probe) | standalone core | `pmux repo` |
| `PRISMATTYC_DAEMON_IDENTITY` | 1 | daemon (`bin/pmuxd.rs:533`) | standalone core | `pmux repo` |
| `PRISMATTYC_DEFAULT_SPACE` | 1 | mux (`default_space.rs`, tests) | standalone core | `pmux repo` |
| `PRISMATTYC_PLUGIN_BUNDLE_DIR` | 1 | build-time (`crates/prismattyc-mux/build.rs:6,50`, passed by `update.rs:187`) | standalone core (build-time plugin bundling) | `pmux repo` |
| `PRISMATTYC_SUPERVISED` | 1 | mux (`workspace.rs:792`, `SUPERVISED_ENV`) | standalone core | `pmux repo` |

---

## 5. Workspace & First-Party External Crate Dependencies (`crates/prismattyc-mux/Cargo.toml`)

Scope: this table covers workspace path dependencies (including dev- and build-dependencies) and first-party git dependencies (`lunatui-*`); standard crates.io dependencies (`serde`, `rusqlite`, `ureq`, `wasmtime`, etc.) carry over directly to the standalone manifest.

| Dependency | Current Manifest Kind | Used For | Classification | Proposed Home / Future Feature Split |
| --- | --- | --- | --- | --- |
| `prismattyc-core` | required path dep (+ dev-dep) | Cell/color wire types (`ColorWire`), `AgentId`, activity types, version helpers | shared | `shared crate` (pinned git dep or published versioned crate shared with Prismattyc) |
| `prismattyc-emulator` | required path dep | Server-side VT emulator per pane (`live.rs`, `pane_log_persist.rs`, `handoff.rs`) | shared | `shared crate` (same ownership as `prismattyc-core`; single source of truth to prevent drift) |
| `prismattyc-process` | required path dep | Child process spawning without leaking handles | shared | `shared crate` or `pmux repo` |
| `prismattyc-keys` | required path dep | Plugin key bindings and chords (`plugins/keys.rs`, `keys_config.rs`) | shared (plugins + host) | `shared crate` (candidate optional plugin feature later) |
| `prismattyc-winres` | required path build-dep | Windows binary resource metadata | shared | `pmux repo` (own build metadata after split) |
| `pmux-plugin-api` / `pmux-plugin-runtime` | required path deps (unconditional today) | WASM component plugin WIT API and Wasmtime runtime | standalone core | `pmux repo` (candidate optional feature later; unconditional in current manifest) |
| `pmux-plugin-fixture` | required path dev-dep (`tests/plugin_worker.rs:106`) | Component fixture used to verify plugin worker runtime in integration tests | standalone core (dev-dep) | `pmux repo` (must be extracted alongside `pmux-plugin-api` / `pmux-plugin-runtime` so Cargo resolves the manifest) |
| `lunatui-core`, `lunatui-image`, `lunatui-term` | required workspace git deps (unconditional today) | Plugin view presenter and pixel painting (`plugins/{presenter,paint,input}.rs`) | standalone core | External git/versioned dependency in `pmux repo` (candidate optional plugin UI feature later; unconditional in current manifest) |

---

## 6. Reverse Dependencies: `prismattyc-host` Uses of `prismattyc_mux::*`

65 files under `crates/prismattyc-host/src/` import from `prismattyc_mux`. Top
imported symbols and modules:

| Symbol / Module | Ref Count | Classification | Target After Split |
| --- | --- | --- | --- |
| `Axis`, `CellRect`, `PaneLayout`, `Split`, `SavedNode`, `Snapshot`, `SessionSnapshot`, `PaneId`, `PaneEvent`, `PaneLogFrame`, `ColorWire`, `PROTOCOL_VERSION` | 180+ | shared (protocol & layout model) | `pmux-protocol` |
| `compat`, `local_socket`, `platform`, `private_fs`, `child_deadline` | 115+ | shared (client transport & platform helpers) | `pmux-client` / `pmux-protocol` |
| `attach_tabs`, `host_render_status`, `host_tabs`, `host_theme`, `walkthrough` | 75 | host-only | Move into `prismattyc-host` |
| `SavedSpace`, `SavedSpaceTab`, `SavedSpaceSession`, `save_space`, `load_space`, `list_spaces`, `spaces_dir`, `new_space_id`, `load_floats`, `space_team`, `remote_catalog` | 100+ | shared (Spaces persistence & remote catalog) | `pmux-client` / `pmux-protocol` (or `pmux-spaces`) |
| `procinfo`, `InjectAgent`, `team_attention`, `crash_record`, `transact_config`, `MuxKeyKind` | 65+ | shared | `pmux-client` / `pmux-core` |
| `release_update` | 13 | host-only (app updater) | Move app-update portion into `prismattyc-host` |

---

## 7. Complete Module Inventory (`crates/prismattyc-mux/src/` — 127 files)

Every `.rs` file under `crates/prismattyc-mux/src/` appears exactly once below.

| Module Path (under `crates/prismattyc-mux/src/`) | LOC | Used By | Classification | Proposed Home |
| --- | ---: | --- | --- | --- |
| `activity.rs` | 787 | mux, CLI | standalone core | `pmux repo` |
| `activity_config.rs` | 413 | mux, CLI | standalone core | `pmux repo` |
| `activity_webhook.rs` | 1,480 | mux, CLI | standalone core | `pmux repo` |
| `attach_focus.rs` | 125 | attach, mux | standalone core | `pmux repo` |
| `attach_scan.rs` | 293 | CLI, attach | standalone core | `pmux repo` |
| `attach_tabs.rs` | 1,134 | CLI, host | host-only | `Prismattyc` |
| `attention.rs` | 353 | mux, CLI | standalone core | `pmux repo` |
| `bin/pmux-attach.rs` | 11,175 | attach | standalone core (small `PRISMATTYC_HOST=1` compat branch) | `pmux repo` |
| `bin/pmux-attach/windows_terminal.rs` | 265 | attach | standalone core | `pmux repo` |
| `bin/pmux.rs` | 13,427 | CLI | shared (core CLI standalone; `attach --all` & host launches host-only) | `pmux repo` (host launch behind hook) |
| `bin/pmux/activity_emit.rs` | 1,480 | CLI | standalone core | `pmux repo` |
| `bin/pmux/activity_install.rs` | 651 | CLI | standalone core | `pmux repo` |
| `bin/pmux/activity_install_receipt.rs` | 299 | CLI | standalone core | `pmux repo` |
| `bin/pmux/dir.rs` | 115 | CLI | standalone core | `pmux repo` |
| `bin/pmux/lifecycle.rs` | 2,461 | CLI | standalone core | `pmux repo` |
| `bin/pmux/pane_queries.rs` | 139 | CLI | standalone core | `pmux repo` |
| `bin/pmux/pane_write.rs` | 145 | CLI | standalone core | `pmux repo` |
| `bin/pmux/session_config.rs` | 359 | CLI | standalone core | `pmux repo` |
| `bin/pmux/skills.rs` | 998 | CLI | standalone core | `pmux repo` |
| `bin/pmux/spaces.rs` | 1,918 | CLI, host | shared (Spaces CLI standalone; `space open` GUI launch host-only) | `pmux repo` (host launch behind hook) |
| `bin/pmux/spaces/monitor.rs` | 187 | CLI | standalone core | `pmux repo` |
| `bin/pmux/spaces/reset.rs` | 155 | CLI | standalone core | `pmux repo` |
| `bin/pmux/wait.rs` | 684 | CLI | standalone core | `pmux repo` |
| `bin/pmux/workspace_cmd.rs` | 113 | CLI | standalone core | `pmux repo` |
| `bin/pmuxd.rs` | 917 | daemon | standalone core | `pmux repo` |
| `child_deadline.rs` | 225 | mux, host | shared | `shared crate` / `pmux repo` |
| `cli_output.rs` | 86 | CLI | standalone core | `pmux repo` |
| `compat.rs` | 471 | mux, CLI, host, mcp | shared | `pmux-protocol` / `pmux-client` |
| `compat/previous.rs` | 358 | mux, CLI, host | shared | `pmux-protocol` |
| `component_restart.rs` | 271 | mux, CLI | standalone core | `pmux repo` |
| `config.rs` | 1,470 | mux, CLI, host | shared | `pmux repo` (with neutral + legacy config lookup) |
| `control.rs` | 21,102 | mux, CLI, host, mcp | shared (split protocol types/framing into `pmux-protocol`; server dispatch stays in daemon) | `pmux-protocol` + `pmux-core` |
| `control/event_stream.rs` | 659 | mux, CLI, host | shared | `pmux-protocol` + `pmux-core` |
| `control/pane_stream.rs` | 576 | mux, attach, host | shared | `pmux-protocol` + `pmux-core` |
| `control/pane_write.rs` | 254 | mux, CLI | standalone core | `pmux repo` |
| `crash_record.rs` | 1,095 | mux, host | shared | `pmux repo` |
| `daemon_lock.rs` | 182 | daemon | standalone core | `pmux repo` |
| `daemon_log.rs` | 196 | daemon | standalone core | `pmux repo` |
| `default_space.rs` | 222 | mux | standalone core | `pmux repo` |
| `dir_list.rs` | 715 | mux, CLI, host | shared | `pmux repo` |
| `domain.rs` | 2,297 | mux, host | shared (model types in protocol; state machine in core) | `pmux-core` / `pmux-protocol` |
| `executable.rs` | 65 | mux, CLI | standalone core | `pmux repo` |
| `fd_budget.rs` | 279 | daemon | standalone core | `pmux repo` |
| `float_record.rs` | 249 | mux, host | unclear (tracks floating windows/panes; primarily consumed by `prismattyc-host` via `load_floats`, verify if CLI Spaces need it) | `Prismattyc` or `pmux repo` |
| `geometry.rs` | 1,172 | mux, host | shared | `pmux-core` |
| `handoff.rs` | 1,266 | daemon | standalone core | `pmux repo` |
| `host_register.rs` | 600 | CLI, host | host-only | `Prismattyc` |
| `host_render_status.rs` | 121 | CLI, host | host-only | `Prismattyc` |
| `host_tabs.rs` | 293 | CLI, host | host-only | `Prismattyc` |
| `host_theme.rs` | 137 | CLI, attach, host | host-only | `Prismattyc` |
| `ids.rs` | 46 | mux, host, mcp | shared | `pmux-protocol` |
| `image_paste.rs` | 390 | attach | standalone core | `pmux repo` |
| `inject_submit.rs` | 621 | mux, host | shared | `pmux-core` |
| `keys_config.rs` | 359 | mux, host | shared | `pmux repo` |
| `layout.rs` | 245 | mux, host | shared | `pmux-protocol` / `pmux-core` |
| `layout_file.rs` | 2,111 | mux, CLI, host | shared | `pmux-core` / `pmux-client` |
| `lib.rs` | 191 | mux, CLI, host, mcp | shared (re-exports public surface during decoupling) | `pmux repo` |
| `live.rs` | 4,074 | daemon | standalone core | `pmux-core` |
| `local_socket.rs` | 478 | mux, CLI, host, mcp | shared | `pmux-protocol` / `pmux-client` |
| `login.rs` | 631 | CLI, daemon | standalone core | `pmux repo` |
| `logind_inhibit.rs` | 71 | daemon (Linux) | standalone core | `pmux repo` |
| `mail_liveness.rs` | 551 | CLI, mux | standalone core | `pmux repo` |
| `mailbox/agents.rs` | 66 | mux | standalone core | `pmux-core` |
| `mailbox/mod.rs` | 11 | mux | standalone core | `pmux-core` |
| `mailbox/store.rs` | 601 | mux | standalone core | `pmux-core` |
| `mailbox/watch.rs` | 186 | mux | standalone core | `pmux-core` |
| `pane_log.rs` | 796 | mux, host | shared | `pmux-core` / `pmux-protocol` |
| `pane_log_persist.rs` | 1,159 | daemon | standalone core | `pmux-core` |
| `pane_stream.rs` | 545 | mux, attach, host | shared | `pmux-protocol` |
| `path_shim.rs` | 924 | CLI (macOS) | host-only | `Prismattyc` |
| `platform.rs` | 1,869 | mux, CLI, host, mcp | shared | `pmux-protocol` / `pmux-core` |
| `platform/console_vt.rs` | 173 | attach (Windows) | standalone core | `pmux repo` |
| `plugins/bundle.rs` | 450 | mux, CLI | standalone core (plugin feature) | `pmux repo` |
| `plugins/catalog.rs` | 446 | mux, CLI | standalone core (plugin feature) | `pmux repo` |
| `plugins/cli.rs` | 352 | CLI | standalone core (plugin feature) | `pmux repo` |
| `plugins/client.rs` | 275 | CLI, mcp | shared (plugin client helpers) | `pmux-client` |
| `plugins/endpoint.rs` | 80 | mux | standalone core (plugin feature) | `pmux repo` |
| `plugins/endpoint_import.rs` | 242 | mux | standalone core (plugin feature) | `pmux repo` |
| `plugins/input.rs` | 127 | mux | standalone core (plugin feature) | `pmux repo` |
| `plugins/keys.rs` | 697 | mux | standalone core (plugin feature) | `pmux repo` |
| `plugins/manager.rs` | 2,496 | daemon | standalone core (plugin feature) | `pmux repo` |
| `plugins/manifest.rs` | 566 | mux, CLI | standalone core (plugin feature) | `pmux repo` |
| `plugins/mod.rs` | 75 | mux | standalone core (plugin feature) | `pmux repo` |
| `plugins/monitor_tests.rs` | 271 | mux tests | standalone core (plugin feature) | `pmux repo` |
| `plugins/package.rs` | 556 | mux, CLI | standalone core (plugin feature) | `pmux repo` |
| `plugins/paint.rs` | 207 | mux | standalone core (plugin feature) | `pmux repo` |
| `plugins/presenter.rs` | 811 | mux | standalone core (plugin feature) | `pmux repo` |
| `plugins/protocol.rs` | 203 | mux, CLI, mcp | shared | `pmux-protocol` |
| `plugins/remote.rs` | 859 | mux, CLI | standalone core (plugin feature) | `pmux repo` |
| `plugins/restart.rs` | 219 | daemon | standalone core (plugin feature) | `pmux repo` |
| `plugins/schema.rs` | 268 | mux | standalone core (plugin feature) | `pmux repo` |
| `plugins/update.rs` | 243 | mux, CLI | standalone core (plugin feature) | `pmux repo` |
| `plugins/wire.rs` | 282 | mux, CLI | shared | `pmux-protocol` |
| `plugins/worker.rs` | 675 | daemon | standalone core (plugin feature) | `pmux repo` |
| `private_fs.rs` | 174 | mux, CLI, host | shared | `pmux-protocol` / `pmux-core` |
| `process_lock.rs` | 279 | mux | standalone core | `pmux repo` |
| `procinfo.rs` | 4,860 | mux, CLI, host | shared | `pmux-core` |
| `program_resume.rs` | 3,088 | daemon, CLI | standalone core | `pmux-core` |
| `prompt_idle.rs` | 181 | daemon | standalone core | `pmux-core` |
| `pty_holder.rs` | 1,321 | daemon (Windows) | standalone core | `pmux-core` |
| `pty_holder_frame.rs` | 324 | daemon (Windows) | standalone core | `pmux-core` |
| `release_update.rs` | 4,152 | CLI, host | host-only (Prismattyc release slug & app bundle; standalone `pmux` needs its own release slug) | Split: `Prismattyc` + `pmux repo` |
| `release_update/complete.rs` | 1,248 | CLI, host | host-only (Prismattyc app completion) | Split: `Prismattyc` + `pmux repo` |
| `release_update/monitor_launcher.rs` | 1,000 | CLI, host | host-only (launches update monitor UI) | `Prismattyc` |
| `release_update/progress.rs` | 248 | CLI, host | shared | `pmux repo` / `Prismattyc` |
| `release_update/rollback_target.rs` | 391 | CLI, host | shared | `pmux repo` / `Prismattyc` |
| `remote_catalog.rs` | 818 | CLI, host | shared | `pmux-client` / `pmux-protocol` |
| `remote_size.rs` | 360 | daemon | standalone core | `pmux-core` |
| `resume_report.rs` | 536 | daemon, CLI | standalone core | `pmux-core` |
| `rlimit.rs` | 140 | daemon | standalone core | `pmux-core` |
| `session_end.rs` | 117 | daemon (Windows) | standalone core | `pmux-core` |
| `session_name.rs` | 168 | mux, CLI | standalone core | `pmux-core` |
| `shutdown_signals.rs` | 160 | daemon | standalone core | `pmux-core` |
| `space_autosave.rs` | 867 | mux | standalone core | `pmux-core` |
| `space_team.rs` | 602 | mux, host | shared | `pmux-core` / `pmux-protocol` |
| `space_template.rs` | 279 | mux, CLI, mcp | shared | `pmux-core` |
| `space_template_tests.rs` | 135 | mux tests | standalone core | `pmux-core` |
| `standby.rs` | 714 | daemon | standalone core | `pmux-core` |
| `supervisor.rs` | 392 | mux, mcp | unclear (legacy supervisor/attention bridge; verify whether standalone `pmux` keeps it or drops after `pmux-mcp` migration) | `pmux repo` or retire |
| `team_attention.rs` | 26 | mux, host | shared | `pmux-protocol` |
| `uninstall.rs` | 1,896 | CLI | host-only (Prismattyc app/desktop removal mixed with pmux cleanup) | Split: `Prismattyc` + `pmux repo` |
| `update.rs` | 444 | CLI | host-only (dev-installs `prismattyc-host` & macOS app bundle) | `Prismattyc` |
| `update_fault.rs` | 111 | daemon/CLI tests | standalone core | `pmux repo` |
| `update_record.rs` | 942 | daemon, CLI | standalone core | `pmux repo` |
| `walkthrough.rs` | 1,219 | CLI, host | shared | `pmux repo` or `Prismattyc` |
| `workspace.rs` | 1,167 | daemon, CLI | standalone core | `pmux-core` |
| `workspace_snapshots.rs` | 334 | daemon, CLI | standalone core | `pmux-core` |
