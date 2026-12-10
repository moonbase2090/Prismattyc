# Program resume (OSC 7577)

A program running in a pane can tell the pmux server how to start it again
after the server restarts: after **Update and restart**, a `pmux restart`, or
a login restore. The pmux server then reopens the pane in its shell and runs
the command the program reported, instead of guessing it from the process
list. Resuming starts a new process. Nothing is handed over from the old one,
and the program restores its own state from whatever it saved (for example a
Neovim session file).

On macOS and Linux, **Save and restart** usually keeps the program running
instead: the new pmux server takes over the pane, and nothing is resumed (see
[keeping programs running](update-and-restart.md#keeping-programs-running)).
Resume runs when that hand-over cannot happen, and after a `pmux restart`
without saved sessions or a login restore.

The pmux server implements revision 0.6 of the OSC 7577 program resume
protocol (Rex Program Resume Protocol, 2026-12-01). It is on by default on
Linux and macOS.

## What a program does

1. It checks for `OSC7577_TOKEN` in its environment. If the variable is not
   set, the terminal does not take reports and the program does nothing.
2. It builds a report body: `pid=PID:time=SECONDS` plus either
   `argv=` (each argument as standard base64 of UTF-8, joined by `,`) and an
   optional `cwd=` (base64 of an absolute directory), or `clear=1` to remove
   its record.
3. It appends `:mac=` and the lowercase hex SHA-256 of the body, a `:` and
   the token.
4. It writes `ESC ] 7577 ; body ESC \` (or BEL) to its terminal.

A program reports again whenever its resume command changes, and sends
`clear=1` when the user quits it on purpose. It does not send `clear=1` when
it exits because the terminal went away. A program that starts other
programs removes `OSC7577_TOKEN` from their environment. A shell passes it
on. A launcher that runs a child with less authority (as another user, in a
chroot or container, or in a sandbox) must remove `OSC7577_TOKEN` from that
child's environment.

This shell wrapper reports for the program it starts, then replaces itself
with it:

```sh
#!/bin/sh
# resume-wrap PROGRAM [ARGS...]
[ -n "$OSC7577_TOKEN" ] || exec "$@"
argv=
for arg in "$@"; do
  argv="$argv${argv:+,}$(printf '%s' "$arg" | base64 | tr -d '\n')"
done
msg="pid=$$:time=$(date +%s):argv=$argv:cwd=$(pwd | tr -d '\n' | base64 | tr -d '\n')"
if command -v sha256sum >/dev/null 2>&1; then
  mac=$(printf '%s:%s' "$msg" "$OSC7577_TOKEN" | sha256sum | cut -c1-64)
else
  mac=$(printf '%s:%s' "$msg" "$OSC7577_TOKEN" | shasum -a 256 | cut -c1-64)
fi
printf '\033]7577;%s:mac=%s\007' "$msg" "$mac" >/dev/tty
unset OSC7577_TOKEN
exec "$@"
```

`printf` is a shell builtin, so the token does not appear in the process list.

## What the pmux server checks

The pmux server gives the first process of each local pane its own random
token. It never passes on a token it was given by the terminal it runs in,
and a pane whose program is `ssh`, `mosh` or `rsh` gets no token, so the
token does not leave the machine. Do not add `OSC7577_TOKEN` to an ssh
`SendEnv` list.

As the protocol intends, any process of the same user that holds the
pane's token is trusted to report. A report is **ignored**, and changes
nothing, when:

- its MAC is missing, not last, or wrong for the pane's token;
- its time is more than 60 seconds from the clock, or older than the last
  report accepted from the same pid;
- it is longer than 2048 bytes, counting the escape sequence;
- the server has observed a confined process among the pane's descendants
  or on its controlling terminal. The server samples these processes once a
  second. A process running as another user, in another root or namespace,
  or in a sandbox makes the pane ineligible for further reports until its
  program restarts. A live handoff preserves this decision. An incomplete
  inspection also prevents acceptance until the processes can be checked.
  The server logs the refusal once per pane.

A launcher must still strip the token when it starts a restricted child.
A process that starts and exits between inspections may go unobserved.
Owner verification happens asynchronously. If a reporting process exits before
the server can inspect it, the report is refused as unchecked; the server does
not save a record without proof that its owner belonged to the pane. This is
intentional fail-closed behavior.
The resume client requires an absolute executable verified by the server.
A missing executable ends the handoff and clears the pending record.

What is detected:

- **macOS:** another user, and a sandbox (as `sandbox_check` reports it, for
  example a process started under `sandbox-exec` or an App Sandbox app). A
  changed root directory is not detected.
- **Linux:** another user, a seccomp filter (as in many containers and
  sandboxes), and a root directory or user, mount or pid namespace different
  from the pmux server's. Other confinement, such as an AppArmor or SELinux
  profile or a Landlock ruleset, is not detected.
- A process that confines itself after starting, without any of the above,
  is not detected. Removing the token from restricted children is what the
  protocol relies on.

A report with a correct MAC and time is **refused**, and any record of its
pid is removed, when:

- a key or value is malformed, a key is repeated, or a required key is
  missing;
- it has both `argv` and `clear`, or neither;
- the program name is relative (such as `./run.sh`) or starts with `-`;
- `cwd` is not absolute;
- an argument is not valid base64 of UTF-8, or contains a control
  character;
- `need` names a key the server does not implement;
- its pid is not running, runs as another user, or is not the pane's first
  process or one of its descendants.

Accepted reports replace the pane's record. A record is dropped when its
program exits while the server is running (an exit in the last two seconds
before the server stops still counts as running), when its program sends
`clear=1`, or when you close the pane. Records are not removed by a terminal
reset, the alternate screen, clearing the screen or prompt marks.

## Restoring

Records are saved with the rest of the workspace, in a file only you can
read and write. Every program in the pane inherits the token, so a report
only claims a command. The pmux server therefore also records the executable
the reporting process is really running, and checks it again each time it
checks the process is still alive. A wrapper that reports and then runs its
target is bound once the target is running.

When the pmux server restores a pane, it uses the pane's record if all of
these hold:

- saved commands are re-run for this restore (Update and restart always does;
  otherwise `[mux] space_open_runs_commands` decides);
- the reported command is the program its owner was last seen running. An
  absolute program path must be that same file. A bare name must be that
  file's name, and the name must find that same file on the `PATH` the
  pane is started with (its saved spawn environment, or the server's own
  `PATH` when it saved none), so another program of the same name earlier on
  `PATH` cannot take its place;
- that program's name is trusted (see below);
- the record was made by the same user. A record reported as another user
  is discarded, not kept;
- the reported directory still exists;
- the last resume of this record started and stayed up for ten seconds. A
  resume that failed, or crashed the server, is not tried again.

Otherwise it falls back to what it restored before: the command it finds by
inspecting the pane's processes. A record it skips (except one reported as
another user) is kept, logged with the reason, and shows the reason as
`not_resumed` in the pane snapshot. A record whose command never matched its
program says "reported command does not match the running program".

To resume, the server types `pmux resume-run ID` into the restored pane's
shell, after the shell has read its startup files. That command fetches the
record from the server over its private socket and replaces itself with the
verified program file, giving it the reported name as `argv[0]`. Each
argument reaches the program unchanged; the shell never parses them. The
program runs as the shell's foreground job, so suspending or quitting it
returns to the shell. The ID works once.

## Reporting from a hook or script

A program that cannot write the report itself, such as an agent with a
start-up hook, runs `pmux resume set`. It builds, signs and writes the same
report the section above describes, with the pane's `OSC7577_TOKEN`, so the
rules under "What the pmux server checks" apply unchanged.

```sh
pmux resume set [--cwd DIR] [--pid PID] -- COMMAND [ARGS...]
pmux resume set --clear [--pid PID] [-- COMMAND]
```

- **When to run it.** Run it while the program is running, at start and
  whenever the command that would resume it changes (for example when an
  agent learns its conversation id). Run `pmux resume set --clear` when the
  user quits it on purpose.
- **Which process owns the record.** The `pmux` command exits at once, so the
  record is owned by the nearest ancestor of `pmux resume set` whose
  executable is the program in `COMMAND`. A hook run by the program therefore
  needs nothing more. When the program is not an ancestor, pass its process id
  with `--pid`. The command fails when no such process is found.
- **Name the program as the server will check it.** Use an absolute path
  (`/usr/local/bin/nvim`), or a bare name that finds that same file on the
  `PATH` of the shell the pane restarts in. Otherwise the record is kept but
  not resumed, with the reason in the pane snapshot.
- **Directory.** The current directory, unless `--cwd` names one.
- **Clearing.** `--clear` with `COMMAND` or `--pid` removes the record of
  that process. Plain `--clear` reports for the 8 nearest ancestors of the
  command (the terminal keeps at most 8 reports that arrive together), because
  the server removes only the record of the process that owns it. When the
  program is further up, give `--pid` or its `COMMAND`.
- **What it refuses.** Before anything is written, the command fails when the
  program is not a bare name or an absolute path, or when an argument or the
  directory has a control character such as a newline. The server would refuse
  such a report, and a refused report also removes that process's earlier
  record. A relative `--cwd` is made absolute against the current directory.
- **Where it writes.** To the controlling terminal (`/dev/tty`). A process
  with no controlling terminal gets an error; pass the report through a
  program that has one.
- **Exit status.** Non-zero, with a message on stderr, when the pane has no
  token (`OSC7577_TOKEN` is not set), the report is over 2048 bytes, or no
  owner is found. It does not know whether the server accepted the report:
  a wrong token, an untrusted program or a pane with other-user processes are
  ignored by the server, as for any report.
- **Trust.** Only trusted programs are resumed (see Trust below). `pmux
  resume set` does not widen it.
- **Windows.** Not available. The command fails with a message.

The command runs once when you call it. It adds no work to typing or
drawing in a pane.

## Trust

Only trusted programs are resumed without asking, and trust applies to the
verified program, not to the name a report claims. By default these are
`nvim`, `vim`, `hx`, `emacs`, `kak`, `micro`, `lazygit` and `tig`, editors and
Git interfaces that reopen files or a repository, and the agent CLIs that
continue a session: `claude`, `codex`, `kiro-cli`, `cursor-agent`, `gemini`,
`agy` and `grok`.

A name matches the executable the reporting process is really running, or the
command's own name when that command resolves to that executable. The second
case is how agent CLIs are installed: the real file has a versioned name
(`versions/2.1.336`) behind a link called `claude`.

### Interpreter limit

The match needs the real executable, so a program that is a script does not
match. A script run through `node`, `python`, `bash` or another interpreter
reports its interpreter as the running program (`python3.12` and `perl5.34` count as `python` and `perl`): a report naming `claude`
from such a process is not bound (`reported command does not match the
running program`), and a link called `claude` that points at an interpreter
is not trusted by that name. Agent CLIs that ship as scripts (some installs
of `gemini` and `cursor-agent` are) are therefore resumed only after you list
the interpreter yourself, which trusts every script it runs; the default does
not.

### Argument rules

While the default list is in use, some arguments are not replayed. The record
is kept and shows in `not_resumed` with the reason, and the program is not
started:

- `nvim`, `vim`: `-c`, `--cmd`, `+command`, `-u`, `-U`, `-s`, `--listen`,
  `--server`, `--remote-expr`, `--remote-send`. `-S session`, `+12` and file
  names are fine.
- `emacs`: `--eval`, `--execute`, `--funcall`, `--load`, `--script`, `-f`, `-l`.
- `kak`: `-e`, `-E`.
- `claude`, `codex`, `kiro-cli`, `cursor-agent`, `gemini`, `agy`, `grok`: only
  a resume of a session is replayed, so a list of what is allowed replaces a
  list of what is not. These are fine: the resume or continue flag with an
  optional session id (`claude --resume ID`, `codex resume ID`,
  `kiro-cli chat --resume`, `gemini --resume`, `agy --continue`), a model
  (`--model`) and, for `codex`, a working directory (`-C`). The value of a
  flag is one plain word (letters, digits and `. _ : / @ + ~ -`). Everything
  else is not replayed: a prompt (positional, `-p`, `--prompt-interactive`,
  `codex exec`), `--append-system-prompt`, flags that turn off permission
  prompts (`--dangerously-skip-permissions`, `--yolo`, `-a never`,
  `-s danger-full-access`), flags that load code or settings (`--settings`,
  `--mcp-config`, `-c`) and any flag a release adds that is not listed. A
  value may be attached to a one-letter flag (`-Cdir`) and is held to the same
  rule. A prompt or option you start an agent with is therefore not replayed
  after a restart; add the agent to `resume_trusted` if you want that.

A link named for one program that points at another gets the rules of both
names, so `tig` linked to `nvim` is held to the `nvim` rules.

A pane that was open while an agent updated itself is not resumed: the record
names the file that ran, and after an update the command finds a newer file,
which is not the same program as far as the match goes. Start the agent again
in that pane.

These rules are a guard against a record written by another process in the
pane, not a sandbox. They apply only to the default list: a list you set in
`resume_trusted`, or `"*"`, replaces them, and the arguments then reach the
program unchanged.

Trusting a program trusts the arguments its reports carry. Several of these
programs run commands given as arguments, such as `nvim -c` or
`emacs --eval`, so trusting them means a report can replay such a command
after a restart. The pmux server cannot tell which process wrote a report.
Any process of your own user in that pane that holds the token can make a
record naming a process there that runs a trusted program, with arguments
of its choosing. That is the protocol's trust model: such a process could
already run anything as you. Trusting `nvim` therefore means trusting every
same-user process in that pane to resume `nvim` with arguments it picks. To choose your own list, set it under
`[mux]`, matched on the program's file name:

```toml
[mux]
resume_trusted = ["nvim", "lazygit", "htop"]
# resume_trusted = ["*"]   # trust every command a program reports
```

The list is read when the pmux server starts.

## One record per pane

A pane keeps one record. When a program reports while another program in the
pane that started it (directly or through other programs) still has a record,
the report is ignored: restoring the outer program brings the inner one back
with it, so the ancestor's record wins. A report from a program that is not
below the record's owner replaces it, and an ancestor that reports after its
descendant takes the record.

## When records are saved

A record is part of the pane in the saved workspace, so it is written when
the workspace is: within a second of a record being accepted or cleared,
while workspace saving is on (start at login with restore workspace, or a
supervised server). With workspace saving off, nothing is saved, as for the
rest of the workspace. The file stays private to the user.

## The token across a live update

Revision 0.6 says a terminal issues a new token every time it starts. A live
update (**Save and restart** that keeps programs running) is not a start of
those programs: the pane's programs keep running with the token in their
environment, and they cannot be given a new one. Rotating it would silently
stop every running program from reporting until it was started again, with no
gain, since every process in the pane already holds the token and the new
server runs as the same user. pmux therefore keeps the pane's token and its
record across a live update, and issues a fresh token to every pane it
starts, including panes resumed after a restart. This is a deliberate
exception to the revision, pinned by a test.

## Root, Windows and other systems

- When the pmux server runs as root, it sets no tokens, takes no reports and
  resumes nothing, unless you set `resume_allow_elevated = true` under
  `[mux]`.
- On Windows the pmux server does not set `OSC7577_TOKEN` and keeps restoring
  from its own process inspection. It cannot yet check a report's owner or
  start a resume without building command text for `cmd` or PowerShell.
  Revision 0.6 adds absolute paths and command names for Windows; they are
  not supported, because the resume would have to be handed to `cmd` or
  PowerShell as text, which is what the handoff avoids on macOS and Linux.
- Systems other than Linux, macOS and Windows behave like Windows.

## Limits

- A report can be up to 2048 bytes, including the escape sequence.
- Environment variables cannot be reported; put specific values in the
  command's own options.
- Only the reported command comes back. Shell variables, history, and
  wrappers that did not report (such as `sudo -s`) do not.
