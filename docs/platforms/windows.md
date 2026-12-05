# Native Windows host and PMUX

The Windows implementation builds the desktop host, classic terminal, PMUX CLI,
daemon, attach client, and MCP server as native x64 executables. Child terminals
use ConPTY. The host uses the existing tile presenter and damage tracking.

## Build and package

Use Windows 10 version 1809 or newer, or Windows 11, with Python 3.11+, Git,
Rustup, and Visual Studio Build Tools with the C++ workload and Windows SDK.
From a checkout of the desired revision:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/release/build-windows.ps1
```

The script builds the six executables with Rust 1.90 and the static C runtime.
It invokes each executable with `--version`, validates the PE architecture,
and writes a per-user MSI, a ZIP, individual updater assets, source revision
metadata, licenses, and SHA-256 checksums to `build/windows-release`. Use
`-Output PATH` for another new output directory. The default target is
`x86_64-pc-windows-msvc`. The GNU target additionally requires a native MinGW
toolchain on PATH. WiX 5.0.2 compiles the MSI and is installed with
`dotnet tool install --global wix --version 5.0.2` when it is not already on
PATH. The build also adds the `WixToolset.Util.wixext` 5.0.2 extension with
`wix extension add --global` when it is missing. WiX's directory-name check
fails on macOS and Linux, so the MSI is built on Windows.

## Install the MSI

The release asset is `prismattyc-vVERSION-x86_64-pc-windows-msvc.msi`. It is a
per-user package: it does not request administrator rights. It installs the six
executables, licenses, and `NOTICE` under
`%LOCALAPPDATA%\Programs\Prismattyc`. The six executables are in `bin`.
Five command forwarders are in `cmd`: `prismattyc.exe`, `pmux.exe`,
`pmuxd.exe`, `pmux-attach.exe`, and `pmux-mcp.exe`. Each one starts the
executable of the same name in `bin` directly. There is no
`prismattyc-host.exe` in `cmd`, and an upgrade removes the old `.cmd` shims.
A Start menu
shortcut named Prismattyc launches `prismattyc-host.exe`. That is the only
Start menu entry. It opens the GUI, which carries the Prismattyc icon and
does not allocate a console. `prismattyc.exe` is the CLI. Its file
description is Prismattyc CLI, and it is not a shortcut target. A quiet
install prepends the `cmd` directory to the user PATH. The entry is the
`cmd` directory, not `bin`. Pass `ADDTOPATH=0` to leave PATH unchanged.
Reinstalling the same MSI with `ADDTOPATH` omitted or `ADDTOPATH=1` adds or
repairs that entry. `ADDTOPATH=0` removes the package-managed entry.
Repeating either choice does not add duplicates.
An existing install `bin` PATH entry is preserved during installation and
upgrade, including when ADDTOPATH is omitted or `0`. This keeps previously
working commands available. Uninstall removes the preserved `bin` entry and the package-managed `cmd`
entry from PATH. A clean opt-out install does not add a new PATH entry.

A second bare launch of the GUI focuses the existing window. `pmux attach --all`
and `pmux space open --new-window` still open another window. A connect from
the GUI to the local daemon gives up after two seconds, so a stuck socket
cannot stop the window from pumping. Login restore and login sync already run
on a worker thread. Programs the GUI
starts for itself, including `git` and `pmux`, are created with
`CREATE_NO_WINDOW`, so they do not flash a console. The login Startup shortcut
runs `pmux login run` through `wscript` with a hidden window. The installer's
update-pointer script starts PowerShell hidden. The same install writes
`PrismattycPmuxd` under the per-user Run key. That value runs
`start-windows-pmuxd.ps1` with a hidden window at the next logon. The logon
run starts `bin\pmux.exe up` when the default socket is down and leaves a
running daemon alone. An install or upgrade runs the same script with
`-ReplaceStale` after the files are copied. That run clears
`windows-current.json`, stops `pmuxd` when its executable is under the install
directory or the update store, and then starts the installed daemon. A
`pmuxd` executable in any other directory is left running. The host is not
stopped. If `pmux up` fails, the script writes a warning and
the install still finishes with the files in place. Sign in again, or run
`pmux up` from the `cmd` directory, before creating a session. The commit action
runs the script through WixQuietExec, so its output is in the MSI log: either
`pmuxd is running.` or the `WARNING: Prismattyc is installed, but pmuxd did not
start.` line with the reason and the `pmux up` exit code. Each run, at install
and at logon, also overwrites `%LOCALAPPDATA%\Prismattyc\pmuxd-start.txt` with
the time, `exit: N`, and the result. A quiet install shows nothing, so check
that file or `msiexec /l*v` when `pmux` cannot reach the daemon. An elevated
installer still starts `pmuxd` as the same user. The socket owner is that
user, and a socket left owned by `BUILTIN\Administrators` with the private
user ACL is accepted so a later non-elevated `pmux up` can use or replace it.
Uninstall
removes the Run value and does not stop a daemon that is already running. Apps & features
shows the publisher Moonbase2090 and the numeric MSI product version described
below. Its icon is `DisplayIcon` on the uninstall key Windows Installer
created, set to `prismattyc-host.exe,0`. An elevated install writes that value into the machine uninstall key while
it writes the registry. A non-elevated install skips that write, so a denied
machine-key update cannot roll the install back. That display-icon write does not start a helper.
`pmux --version`
still reports the semver.

```powershell
msiexec /i prismattyc-v0.3.34-x86_64-pc-windows-msvc.msi /qn /norestart
msiexec /i prismattyc-v0.3.34-x86_64-pc-windows-msvc.msi /qn /norestart ADDTOPATH=0
```

The first command prepends one `cmd` entry, registers `pmuxd` for logon, and
starts it. The second leaves PATH unchanged and still starts `pmuxd`.
`ADDTOPATH=0` explicitly disables adding the entry. An upgrade that omits
`ADDTOPATH` leaves one `cmd` entry.
Uninstall removes that PATH entry, the Run value, the files, and the
shortcut. An upgrade stops a daemon launched from the install directory or
the update store before it starts the installed executable. Close Prismattyc
before installing when this session must run the new host executable. The preview
installer still prepends the `cmd` directory only when `-AddToPath` is set.
Install and uninstall also remove leftover `windows-preview-*` directories directly under
`%LOCALAPPDATA%\Programs\Prismattyc` when those directories are not reparse
points, the Start shortcuts named `Prismattyc Windows Preview`, and user PATH
entries that pointed into a removed preview or at the install `bin` directory.
A reparse-point preview and its PATH entry stay. Uninstall leaves `%APPDATA%`
configuration and `%LOCALAPPDATA%\Prismattyc` data in place. The update store
is `$XDG_DATA_HOME/prismattyc/updates` when `XDG_DATA_HOME` is nonempty, and
otherwise `%LOCALAPPDATA%\prismattyc\updates`.

MSI `ProductVersion` is `major.minor.build`. Major and minor are at most 255,
build is at most 65535, and it cannot store a prerelease tag, so every release
also gets a slot: a stable release takes the top slot and `X.Y.Z-rc.N` takes
slot N. A candidate sorts before its stable release and before the next
candidate. Two layouts exist, because 0.3.0 through 0.3.64 were built with the
first one and a newer MSI must always sort after an older one.

- Up to 0.3.64: `0.Y.(patch*1000+slot)`. The stable slot is 999 and candidates
  use 1 through 998. `0.3.29-rc.2` is `0.3.29002`, `0.3.29` is `0.3.29999`,
  `0.3.63` is `0.3.63999` and `0.3.64` is `0.3.64999`. These values are fixed
  because installed MSIs carry them. This layout cannot go past patch 64.
- After 0.3.64: `(major+1).minor.(patch*100+slot)`. The stable slot is 99 and
  candidates use 1 through 98. `0.3.65-rc.1` is `1.3.6501`, `0.3.65` is
  `1.3.6599`, `0.4.0` is `1.4.99` and `1.0.0` is `2.0.99`. The major field
  starts at 1, so these sort after every older value, and 0.4.0 and 1.0.0
  still sort after every 0.3.x. This reaches patch 654 and major 254. Apps &
  features shows this number, not the release tag.

The UpgradeCode
`681faa33-88f2-5c22-aeba-86ab1fffd4da` stays fixed so a newer MSI replaces the
older one. A rebuild of the same product version also replaces the installed
product and leaves one Apps & features entry. Every build of one version shares
a file version, so the package sets `REINSTALLMODE=emus`, which replaces files
of an equal version. The rebuild's executables are the ones installed.
Other prerelease spellings are rejected, and so is a version the fields cannot hold.

Before copying files, an install grants SYSTEM and Administrators access on
a file whose access list is the protected user-only list an in-app update
writes: one FullControl entry for the current user and no inherited entries.
An in-app monitor update can leave that list on
`pmux-activity-monitor.exe`, and the installer service cannot read the file
security until those two entries are present. Files and directories with any
other access list are left unchanged. The same step stops `pmuxd`
when its executable is inside `%LOCALAPPDATA%\Programs\Prismattyc` or the
update store, and it deletes `windows-current.json`, so the files being
copied are not still in use by a staged daemon and the next launch does not
forward to that staged copy. It does not stop the host. Restart Manager stays
disabled, so an in-use host executable can remain until that process exits.
Close Prismattyc before installing when the new host must be the one running.
`pmux update` still stores new builds in the update store above, and the
installed executables forward to the selected version until an MSI install
clears the pointer. The clear runs again after the files are copied and does
not itself stop a process. A nonempty `XDG_DATA_HOME` selects the same update
directory `platform::data_home` uses. The staged payloads stay in place.

Live proofs that install Prismattyc, start `pmuxd`, or open the host run as a
local Windows user created for that proof, in a profile with no Prismattyc
install. They do not run in the account that owns the development session.
Issue #307 was proved that way. The owner's PATH, Run key, and
`%LOCALAPPDATA%` stay unchanged. The mux ConPTY fixture is
`cargo test -p prismattyc-mux --lib`. It does not install Prismattyc, write
the Run key, or use the default socket. It does start ConPTY guests in
whichever account runs it. Cleanup compares the volume serial and file index
of the child that test started, then terminates that process handle. It does
not kill by image name. It may run in the development account because it does
not install Prismattyc, write the Run key, or use the default socket.

`scripts/release/test-windows-msi.ps1` quotes every msiexec argument, so an
MSI path that contains spaces stays one argument. It installs with
`msiexec /qn`, checks the files, shortcut, Apps & features entry, and
`--version` when expected versions are passed, and upgrades from an older MSI
when `-UpgradeFrom` is set. `-SameVersionFrom` installs another build of the
same product version first. After the main install, every executable in `bin`
must match the main MSI's payload, which the script extracts with
`msiexec /a`. The two packages must share a product version and differ in at
least one executable. It then locks one installed executable, runs
msiexec again with `REBOOT=ReallySuppress`, and fails if that lock does not
survive or the file bytes change. It prints the msiexec exit code. It
uninstalls and checks that the install is gone while the preserved data files
remain. The final line names only the phases that ran.

Extract the ZIP into a directory you own when you are not using the MSI.
Launch `bin\prismattyc-host.exe`. Do not add `bin` to PATH. The `cmd`
directory contains the forwarders.
After that, `pmux update` or `prismattyc update` installs a newer published
release and leaves running programs on the old version until they restart. The
default shell remains `%COMSPEC%`, or `cmd.exe` if that variable is absent or blank.
Set `[mux] shell = "pwsh.exe"` or `shell = "powershell.exe"` in `config.toml`
to opt in to PowerShell. An explicit shell setting overrides `COMSPEC`. An explicit program after `--` still
starts that program.

## Code signing

The Windows release job signs the six tool executables and
`prismattyc-cmd-forwarder.exe` before packaging, then signs the MSI, when all
of these repository variables are set:

| Variable | Purpose |
| --- | --- |
| `AZURE_TENANT_ID` | Entra tenant ID |
| `AZURE_CLIENT_ID` | App registration used by GitHub OIDC |
| `AZURE_SUBSCRIPTION_ID` | Subscription that holds the signing account |
| `AZURE_ARTIFACT_SIGNING_ENDPOINT` | Regional endpoint, such as `https://eus.codesigning.azure.net` |
| `AZURE_ARTIFACT_SIGNING_ACCOUNT` | Artifact Signing account name |
| `AZURE_ARTIFACT_SIGNING_CERTIFICATE_PROFILE` | Certificate profile name |

If any variable is missing, the job logs `Windows code signing skipped` and
publishes an unsigned MSI and ZIP. A missing account is not a build failure.
The manifest field `signing` is `unsigned` or `azure-artifact-signing`. When
signing is on, the job runs `signtool verify /pa` on the packaged executables,
the five `cmd` forwarders inside the ZIP, and the MSI. A signed package copies
the signed forwarder instead of building it again. Signatures use SHA-256 and
the RFC 3161 timestamp at
`http://timestamp.acs.microsoft.com`.

Authentication is OpenID Connect through `azure/login` and
`azure/artifact-signing-action`. There is no client secret in the workflow.
Create the account, complete identity validation, and create a certificate
profile in the Azure portal. Microsoft currently offers Artifact Signing to
organizations in the United States and Canada with at least three years of
verifiable history. Assign the app registration the Artifact Signing
Certificate Profile Signer role on that profile.

A standard federated credential matches issuer, subject, and audience exactly.
A `*` in that subject is a literal character, not a pattern. Issuer:
`https://token.actions.githubusercontent.com`. Audience:
`api://AzureADTokenExchange`.

An exact subject matches one ref. The subject for a tag push of `v0.3.29` is
`repo:moonbase2090/Prismattyc:ref:refs/tags/v0.3.29`. The subject for a
workflow dispatch from `main` is
`repo:moonbase2090/Prismattyc:ref:refs/heads/main`. `release.yml` runs on a
pushed tag and on workflow dispatch. The dispatch subject is the selected
workflow ref, not the `tag` input. `windows-package.yml` is dispatch-only, so
its subject is `repo:moonbase2090/Prismattyc:ref:refs/heads/<branch>` or
`repo:moonbase2090/Prismattyc:ref:refs/tags/<tag>` for the ref selected in
the dispatch.

A flexible credential leaves subject empty and sets `claimsMatchingExpression`
with `languageVersion` 1. GitHub expressions match `sub` and `repository_id`.
This repository's id is `1369174898`. Two credentials cover tag pushes and
branch dispatches:

`claims['sub'] matches 'repo:moonbase2090/Prismattyc:ref:refs/tags/*' and claims['repository_id'] eq '1369174898'`

`claims['sub'] matches 'repo:moonbase2090/Prismattyc:ref:refs/heads/*' and claims['repository_id'] eq '1369174898'`

These expressions match the name-based subject. If this repository enables
immutable subject claims, replace them with the `sub` value from a workflow
token. Do not commit tenant, client, or signing values.

The manual `Windows package` workflow runs the same script, runs the per-user
install proof on the runner, and uploads the package and proof as build
artifacts. It does not publish a GitHub release or install anything on a
user's machine.

## Unsigned cross-compiled preview

A preview is separate from production packaging and is not accepted by the
updater. With Python 3.11+, a clean checkout, and all six GNU Windows binaries
built from that revision, package it without executing Windows programs:

```sh
python3 scripts/release/package-windows-preview.py --repo . \
  --bins target/x86_64-pc-windows-gnu/release --out build/windows-preview
```

Use a new output directory. The ZIP name and manifest contain the full source
revision. It includes all six executables, licenses, `source.tar.gz`, source
metadata, and file checksums; `SHA256SUMS` covers the ZIP. The packager checks PE
architecture and the embedded short revision, which is a consistency check,
not proof of binary provenance. The preview explicitly records unsigned,
cross-compiled, native-runtime-unverified status. Production packaging still
requires Windows and native executable validation.

Review the package origin before running its included installer. Extract the
whole ZIP, then run `powershell -NoProfile -ExecutionPolicy Bypass -File
.\install.ps1` from its directory. It verifies the manifest files and bounded
`--version` probes, installs into a new per-user directory under
`%LOCALAPPDATA%\Programs\Prismattyc\windows-preview-<full-revision>`, and
creates a revision-specific Start menu shortcut. The package includes a `cmd`
directory of forwarders next to `bin`. The installer checks that those
executables are present and does not write a `.cmd` shim. Optional `-AddToPath` prepends that `cmd`
directory to the user PATH; omit it to keep command selection unchanged.
An MSI install removes leftover `windows-preview-*` directories under
`%LOCALAPPDATA%\Programs\Prismattyc`.
No running executable is overwritten and no host or daemon is started or stopped.
Version probes do not establish interactive runtime or performance correctness;
checksums do not authenticate an unsigned publisher. The preview uses the normal
configuration and runtime locations, so launching it may connect to an existing
daemon. Do not stop that daemon to try the preview while it owns active sessions.

## Open files

Windows does not apply a launchd or systemd open-file limit, and the
installer does not change the handle budget. The daemon compares its open
handles with a budget of 8192 and warns once when it reaches 80 percent of
that budget. While the daemon is running, `pmux status` prints
`fds: USED/LIMIT`. That count is open handles, compared with 8192.

## Platform boundaries

- The local control protocol remains NDJSON over native AF_UNIX sockets.
  Windows socket support and ConPTY establish the Windows 10 1809 minimum.
- Default sockets live under `%LOCALAPPDATA%\Prismattyc\run`. The directory
  belongs to the current user and has an inheritable user-only DACL before a
  socket is bound. Reparse-point directories and foreign-owned endpoints are
  rejected. A `BUILTIN\Administrators` owner is accepted only when the endpoint
  DACL is already the protected user-only ACL written for an elevated create.
  An explicit socket path needs a parent directory with the same
  private DACL; the daemon does not change permissions on arbitrary parents.
- Configuration uses `%APPDATA%`; persistent data uses `%LOCALAPPDATA%`.
  Explicit XDG configuration/data overrides are still accepted.
- Attach input uses one bounded console reader and native wait handles.
  The existing paint subscription wakes the renderer. Platform adaptation adds
  no decorative passes, additional frame timer, or full-grid redraw policy.
- Windows has no Unix foreground process group. Foreground discovery uses one
  process-tree snapshot and a batch command refresh, capped at 256 processes in
  a pane tree. It follows a single shell-child chain and verified PMUX
  forwarding children to the running command. Waiting forwarding parents are
  excluded from nested-viewer selection. Branching forwarding chains and
  unreadable metadata remain unknown.
  A shell without children is also unknown: process metadata cannot distinguish
  its prompt from a builtin waiting for input. Automatic command replay into
  existing panes, including template launch into existing shells, is therefore
  blocked on Windows. Fresh-session creation still supplies its initial command.
  Background jobs cannot be distinguished from foreground jobs by this fallback.
- Space capture quotes commands for the Windows default shell, including paths
  with spaces and arguments with trailing backslashes. Commands containing
  control characters, percent signs, exclamation marks, or embedded double
  quotes are not saved for automatic replay through cmd/PowerShell; they remain
  busy for replay guards and their agents can still receive mail. Native agent
  executable names are case-insensitive and accept the `.exe` suffix.
- Updates stage complete version directories. A write-through replacement of
  one state file selects all six executables. Existing entry-point executables
  forward to that directory; running executable files are never overwritten.
  Rollback swaps current and previous directories. This forwarding retains an
  idle parent process until its child exits.
- Daemon shutdown uses the control protocol first. Forced Windows termination
  uses the native process API. Updating binaries does not restart a daemon or
  replace the image of an already-running host.

## Release evidence

Cross-compilation establishes compilation and linking only. A release needs
native evidence for host rendering and input, ConPTY resize/scroll/split,
attach/detach, persistent sessions, Spaces, mailbox/MCP, clipboard, socket
access from another user, stale endpoint recovery, and update/rollback in a
disposable installation. Record the exact source revision and OS build.
Measure idle CPU, typing latency, resize behavior, and scroll throughput on the
Windows host before advertising performance parity.

Keep release candidates separate from signed macOS and existing immutable
release assets. Publish a new source version only after its platform gates
pass. See [the release process](../release-process.md).
