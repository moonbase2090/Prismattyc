# pmux Protocol and CLI Contract

This document freezes the current wire protocol, CLI surface, JSON output shapes,
socket/data/config paths, environment variables, and mailbox database schema for
`pmux` and `pmuxd` as implemented in `crates/prismattyc-mux`.

External callers—including Bright's native `pmux` connector, agent hooks, and
automation scripts—rely on this contract. Changes must remain additive within
protocol generation 1 and preserve documented CLI flags, exit codes, and JSON
keys.

---

## 1. Control Protocol

- **Framing:** Newline-delimited UTF-8 JSON (`\n` terminated) over a local
  stream socket (`crates/prismattyc-mux/src/control.rs`).
- **Tagging & envelope:** Requests are internally tagged JSON objects using
  `"type"` (snake_case variant names via `#[serde(tag = "type", rename_all = "snake_case")]`)
  and carry `"version"` (`u16`, protocol generation) and `"request_id"` (`u64`).
  Responses carry `"version"`, `"request_id"`, `"status"` (`"ok"` or `"error"`),
  and either `"response"` (tagged by `"kind"`, snake_case) on `"ok"` or
  `"error": {"code", "message"}` on `"error"`.
- **Generation:** `PROTOCOL_VERSION = 1` (`crates/prismattyc-mux/src/control.rs`).
  Changes within generation 1 are additive; older clients ignore unknown fields
  and negotiate optional capabilities via `Hello`.
- **Size limits** (`crates/prismattyc-mux/src/control.rs`):
  - `MAX_REQUEST_BYTES`: `1_048_576` bytes (1 MiB) per control request line.
  - `MAX_RESPONSE_BYTES`: `9_437_184` bytes (9 MiB) per control response line.
- **Bootstrap:** Clients send `{"type": "hello", "version": 1, "request_id": N}`
  and/or `{"type": "server_info", "version": 1, "request_id": N}`
  (`crates/prismattyc-mux/src/compat.rs`, `control.rs`).
  - `Hello` returns `"response": {"kind": "hello", "generation": 1, "package_version": "...", "features": [...]}`.
  - `ServerInfo` returns `"response": {"kind": "server_info", "package_version": "...", "pid": <u32>}`.

### `ControlRequest` Variants (72 total, `crates/prismattyc-mux/src/control.rs`)

| Group | Variants |
| --- | --- |
| Handshake & health | `Ping`, `Hello`, `ServerInfo`, `Snapshot` |
| Events & queries | `Events`, `SubscribeEvents`, `ListPanes`, `InspectPane`, `PaneDirectory` |
| Pane streams & I/O | `OpenPaneStream`, `SubscribePane`, `ReadPaneState`, `ReadPane`, `ReadPaneStyled`, `WritePane`, `PaneWrite`, `RichFocusToggle`, `RichInput`, `CopySemantic`, `SetSyncInput`, `SetPaneStatus` |
| Layout & panes | `Split`, `Close`, `Resize`, `MovePane`, `ApplyArrangement`, `RenamePane`, `SetPaneLabel` |
| Sessions & windows | `CreateSession`, `DestroySession`, `SwitchSession`, `NameSession`, `SessionNames`, `CreateWindow`, `DestroyWindow`, `SwitchWindow`, `RenameWindow` |
| Clients & leases | `RegisterClient`, `DisconnectClient`, `AcquireLease`, `ReleaseLease`, `TakeoverLease`, `SuggestFocus`, `ReportFocus` |
| Spaces | `SetClientSpace`, `TransferSpaceSessions`, `TransferSpacePane` |
| Mail (`Mail*`) | `MailHello`, `MailSend`, `MailClaim`, `MailCommit`, `MailRelease`, `MailInbox`, `MailWait`, `MailWho`, `MailAlias`, `MailBroadcast`, `InjectMail`, `MailAttentionSet`, `MailAttentionClear` |
| Attention | `RaiseAttention`, `AttentionRequests`, `UpdateAttention` |
| Activity & plugins | `Plugin`, `PublishActivity`, `ReadActivity` |
| Lifecycle & resume | `ResumeStart`, `ResumeFailed`, `HandoffUpgrade`, `ShutdownServer`, `ShutdownIdle`, `ShutdownCovered` |

---

## 2. CLI Surface and Exit Codes

Source: `crates/prismattyc-mux/src/bin/pmux.rs` and submodules under
`crates/prismattyc-mux/src/bin/pmux/`.

### Global Options

```text
pmux [-V|--version] [--instance NAME | --socket PATH] [--session NAME] <COMMAND> [ARGS]
```

### Top-Level Verbs (`pmux --help`)

- **Session & pane lifecycle:** `up`, `new`, `attach`, `ls`, `whoami`, `status`,
  `doctor`, `stop`, `restart`, `versions`, `wait`, `clients`, `kick`, `detach`
- **Pane & window operations:** `pane` (`list --json`, `inspect ID --json`),
  `events --json`, `send`, `pane-write`, `save-buffer`, `pipe-pane`, `rename`,
  `label`, `break-pane`, `join-pane`, `arrange`, `sync`, `status-set`, `resume`,
  `dir` (`list`), `session` (`name`, `rename`, `reopen`, `suggest`, `clear`),
  `session-config` (`save`, `check`, `restore`)
- **Tabs & host integration:** `tab` (`list`, `name`, `attach`), `render-status`
- **Spaces & workspaces:** `space`, `layout`, `workspace` (`snapshots`)
- **Mail & attention:** `mail`, `attention`
- **Activity, plugins & tooling:** `activity-emit`, `activity`, `plugin`,
  `skills`, `login`, `config`, `update`, `uninstall`, `completions`, `tutorial`

### Mail Verbs (`pmux mail --help`)

```text
pmux mail [--as <agent>] <verb> [args]
```

Verbs: `send`, `claim`, `commit`, `release`, `inbox`, `watch`, `alias`, `who`,
`broadcast`, `status`.

- **Identity resolution order:** `--as <agent>` → `$PMUX_AGENT` → agent bound
  to the pane's session (via `PRISMATTYC_PANE_ID`).
- **Relied-upon exit codes (`pmux mail watch`):**
  - `0`: one or more letters arrived.
  - `1`: timeout elapsed with a quiet mailbox (not a daemon error).
  - `3`: `pmuxd` exited or closed the connection (`crates/prismattyc-mux/src/mail_liveness.rs`).

### Space Verbs (`pmux space --help`)

Verbs: `create`, `save`, `open`, `attach`, `add`, `move`, `rename`, `remove`,
`monitor`, `details`, `result`, `role`, `link`, `attention`, `template`, `ls`,
`catalog`, `rm`, `clear`, `reset`.

---

## 3. JSON and Text Output Shapes

### `pmux pane list --json`

Returns a JSON array of objects (parsed by Bright's connector in
`lumen-term/src/pmux.rs`):

| Field | JSON Type | Meaning |
| --- | --- | --- |
| `session_id` | integer (`u64`) | Numeric session identifier |
| `session_name` | string | Session label |
| `window_id` | integer (`u64`) | Owning window identifier |
| `window_title` | string | Owning window title |
| `pane_id` | integer (`u64`) | Numeric pane identifier |
| `process` | string | Foreground process name |
| `cwd` | string | Current working directory |
| `child_alive` | boolean | Whether the pane's child process is alive |

### `pmux status`

Line-oriented `key: value` text output (parsed by Bright's connector):

- `socket:` — resolved daemon socket path
- `status:` — `running` when reachable (otherwise stopped/unreachable)
- `pid:` — daemon PID (decimal integer, present when running)
- `log:` — daemon log path (when reported)
- `fds:` — open/limit file descriptor summary (Unix, when reported)

### `pmux pane inspect ID --json`

Returns a JSON object describing the target pane's process, working directory,
child liveness, and last exit status.

### `pmux events --json`

Streams newline-delimited JSON event objects, each carrying a monotonic `seq`
and event payload (`crates/prismattyc-mux/src/control/event_stream.rs`).

### `pmux mail claim --json`

Returns a JSON object with a `"letters"` array:

```json
{
  "letters": [
    {
      "id": "msg:00000000000000000001",
      "from": "sender-agent",
      "to": "recipient-agent",
      "summary": "One-line summary",
      "body": "Full letter body"
    }
  ]
}
```

### `pmux whoami --json`

Returns a JSON object with the pane's `session`, `id`, `pane`, and `agent`
fields.

---

## 4. Socket Resolution

Source: `default_socket_path` in `crates/prismattyc-mux/src/control.rs` (Unix
line 8218, Windows line 9882) and `user_directory` in
`crates/prismattyc-mux/src/platform.rs` (Windows line 396).

1. Explicit CLI flag `--socket PATH` (highest precedence).
2. Environment variable `PMUX_SOCKET` (when `--socket` is omitted).
3. Instance socket filename:
   - `"default"` → `pmux.sock`
   - any other valid `--instance NAME` → `pmux-<NAME>.sock` (path separators
     are rejected by `validate_socket_instance`).
4. Platform default directory:
   - **Unix (macOS / Linux):** `$XDG_RUNTIME_DIR/prismattyc/<filename>` when
     `XDG_RUNTIME_DIR` is set and owned by the effective UID; otherwise
     `/tmp/prismattyc-<euid>/<filename>`.
   - **Windows:** `%LOCALAPPDATA%\Prismattyc\run\<filename>` (AF_UNIX via
     `uds_windows`, not named pipes; directory permissions verified private to
     the current user).

---

## 5. Data and Configuration Paths

Source: `crates/prismattyc-mux/src/platform.rs`, `mailbox/store.rs`,
`mailbox/agents.rs`, `layout_file.rs`, `pane_log_persist.rs`, `config.rs`.

- **Data directory:** `$XDG_DATA_HOME/prismattyc/` when set, else
  `~/.local/share/prismattyc/` (on Windows: `%LOCALAPPDATA%\Prismattyc\`).
  Contains:
  - `mail.db` — SQLite mailbox store (`default_mail_db_path`)
  - `session-agents.json` — durable session-name → agent-id bindings
    (overridable via `PMUX_SESSION_AGENTS`)
  - `pane-log-<instance>.json` — persisted pane event log (overridable via
    `PMUX_PANE_LOG`)
  - `spaces/` — saved Space definitions
  - `layouts/` — single-session layout files
  - `workspaces/` — workspace snapshots
  - `plugins/` — installed daemon-owned WASM plugins
- **Config file:** `$PRISMATTYC_CONFIG`, else
  `$XDG_CONFIG_HOME/prismattyc/config.toml`, else
  `~/.config/prismattyc/config.toml` (`[mux]` table).

---

## 6. Environment Variables

### Spawned Pane Environment (`crates/prismattyc-mux/src/live.rs`)

| Variable | Behavior on Pane Spawn |
| --- | --- |
| `PRISMATTYC_PANE_ID` | Set to the pane's numeric ID |
| `PMUX_SOCKET` | Set to the daemon's socket path (removed if none) |
| `PMUX_AGENT` | Set to the session's bound agent ID (removed if unbound) |
| `PMUX_TUTORIAL_PACK` | Set to the tutorial pack identifier |
| `PRISMATTYC_SESSION_ID` | Explicitly stripped on pane spawn |

### Caller / Runtime Environment

- `PMUX_SOCKET` — overrides default socket path
- `PMUX_AGENT` — overrides mailbox identity when `--as` is not passed
- `PMUX_PANE_LOG` — overrides persisted pane-log path
- `PMUX_SESSION_AGENTS` — overrides `session-agents.json` path
- `PRISMATTYC_HOST` — indicates execution under the Prismattyc desktop host
- `PRISMATTYC_CONFIG` — overrides config file path
- `PRISMATTYC_DEFAULT_SPACE` — controls automatic default Space creation (`0` disables)
- `PRISMATTYC_SPACES_SOCKET` — socket path exported for Space helpers

---

## 7. Mailbox Database Schema (`mail.db`)

Source: `LETTERS_SCHEMA` in `crates/prismattyc-mux/src/mailbox/store.rs`.

```sql
CREATE TABLE IF NOT EXISTS letters (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    recipient  TEXT NOT NULL,
    from_agent TEXT NOT NULL,
    to_agent   TEXT NOT NULL,
    summary    TEXT NOT NULL,
    body       TEXT NOT NULL,
    state      TEXT NOT NULL CHECK (state IN ('open', 'held'))
);
CREATE INDEX IF NOT EXISTS letters_recipient ON letters (recipient);

CREATE TABLE IF NOT EXISTS mailbox_forwards (
    old_address TEXT PRIMARY KEY,
    recipient   TEXT NOT NULL
);
```

- Letter IDs are formatted as `msg:{seq:020}` (20-digit zero-padded decimal).
- **Lifecycle:** `send`/`broadcast` inserts `open` rows; `claim` transitions
  `open` → `held` and returns all uncommitted (`open` + already `held`) rows
  for reconnect recovery; `commit` deletes `held` rows; `release` returns
  `held` → `open`.
- Renaming a session records a forwarding entry in `mailbox_forwards` so mail
  addressed to the previous agent address routes to the new recipient.
