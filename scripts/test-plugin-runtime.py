#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Build contained fixtures and exercise the real CLI, daemon and workers.

Requires Rust 1.90 and its wasm32-unknown-unknown standard library. Packages
are embedded only into the isolated proof build, never installed into the
operator's running daemon. Run on each supported OS before release.
"""

import argparse
from contextlib import nullcontext
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import tomllib

from native_control import control_socket


REPO = Path(__file__).resolve().parent.parent
PLUGIN = "org.moonbase.runtime-fixture"
REPOSITORY = "moonbase2090/Prismattyc"


def private_windows_directory(path):
    import ctypes as C
    from ctypes import wintypes as W
    kernel = C.WinDLL("kernel32", use_last_error=True)
    security = C.WinDLL("advapi32", use_last_error=True)
    kernel.GetCurrentProcess.restype = W.HANDLE
    kernel.CloseHandle.argtypes = [W.HANDLE]
    kernel.CloseHandle.restype = W.BOOL
    kernel.LocalFree.argtypes = [C.c_void_p]
    kernel.LocalFree.restype = C.c_void_p
    security.OpenProcessToken.argtypes = [W.HANDLE, W.DWORD, C.POINTER(W.HANDLE)]
    security.OpenProcessToken.restype = W.BOOL
    security.GetTokenInformation.argtypes = [W.HANDLE, C.c_int, C.c_void_p, W.DWORD, C.POINTER(W.DWORD)]
    security.GetTokenInformation.restype = W.BOOL
    security.ConvertSidToStringSidW.argtypes = [C.c_void_p, C.POINTER(C.c_void_p)]
    security.ConvertSidToStringSidW.restype = W.BOOL
    security.ConvertStringSecurityDescriptorToSecurityDescriptorW.argtypes = [W.LPCWSTR, W.DWORD, C.POINTER(C.c_void_p), C.c_void_p]
    security.ConvertStringSecurityDescriptorToSecurityDescriptorW.restype = W.BOOL
    security.SetFileSecurityW.argtypes = [W.LPCWSTR, W.DWORD, C.c_void_p]
    security.SetFileSecurityW.restype = W.BOOL

    def checked(value):
        if not value:
            raise C.WinError(C.get_last_error())

    token = W.HANDLE()
    sid_text = C.c_void_p()
    descriptor = C.c_void_p()
    checked(security.OpenProcessToken(kernel.GetCurrentProcess(), 8, C.byref(token)))
    try:
        size = W.DWORD()
        security.GetTokenInformation(token, 1, None, 0, C.byref(size))
        checked(size.value)
        user = C.create_string_buffer(size.value)
        checked(security.GetTokenInformation(token, 1, user, size, C.byref(size)))
        # TOKEN_USER starts with SID_AND_ATTRIBUTES, whose first field is PSID.
        sid = C.cast(user, C.POINTER(C.c_void_p)).contents.value
        checked(security.ConvertSidToStringSidW(sid, C.byref(sid_text)))
        owner = C.wstring_at(sid_text)
        sddl = f"O:{owner}D:P(A;OICI;FA;;;{owner})"
        checked(security.ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, 1, C.byref(descriptor), None))
        checked(security.SetFileSecurityW(str(path), 0x80000005, descriptor))
    finally:
        if descriptor.value:
            kernel.LocalFree(descriptor)
        if sid_text.value:
            kernel.LocalFree(sid_text)
        kernel.CloseHandle(token)


def mcp_rejects_unterminated_input(binary, arguments, env, log_path):
    with log_path.open("wb") as error_log:
        process = subprocess.Popen([str(binary), *arguments], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=error_log, env=env)
        try:
            try:
                process.stdin.write(b"{" + b" " * (4 * 1024 * 1024))
                process.stdin.flush()
            except BrokenPipeError:
                pass
            # Keep stdin open: an uncapped read_until would wait forever here.
            assert process.wait(timeout=10) != 0
        finally:
            try:
                process.stdin.close()
            except BrokenPipeError:
                pass
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)


def build(args, scratch):
    target = args.target_dir.resolve()
    env = os.environ.copy()
    env.pop("PRISMATTYC_PLUGIN_BUNDLE_DIR", None)
    env["CARGO_TARGET_DIR"] = str(target)
    cargo = ["cargo", f"+{args.toolchain}"]

    def run(*command, **overrides):
        profile = ["--release"] if args.release else []
        subprocess.run([*cargo, command[0], *profile, *command[1:]], cwd=REPO, env={**env, **overrides}, check=True)

    if args.fixture_bundle:
        bundle = args.fixture_bundle.resolve()
        index = bundle / "pmux-plugins.json"
        assert index.stat().st_size <= 64 * 1024, "fixture catalog exceeds its byte budget"
        catalog = json.loads(index.read_bytes())
        assert catalog["version"] == 1 and 0 < len(catalog["packages"]) <= 64
        for entry in catalog["packages"]:
            digest = entry["sha256"]
            assert len(digest) == 64 and all(character in "0123456789abcdef" for character in digest)
            archive = bundle / f"{digest}.pmux-plugin"
            assert archive.stat().st_size == entry["bytes"] <= 64 * 1024 * 1024
            assert hashlib.sha256(archive.read_bytes()).hexdigest() == digest
        print("PASS reused exact private fixture archives " + hashlib.sha256(index.read_bytes()).hexdigest(), flush=True)
    elif args.bundle:
        bundle = args.bundle.resolve()
        run("build", "-p", "prismattyc-mux", "--example", "plugin_bundle", "--locked")
        helper = target / ("release" if args.release else "debug") / "examples" / ("plugin_bundle.exe" if os.name == "nt" else "plugin_bundle")
        subprocess.run([str(helper), "verify", str(bundle), "--candidate"], cwd=REPO, env=env, check=True)
    else:
        guest_env = {key: value for key, value in env.items() if key not in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS")}
        subprocess.run([*cargo, "build", "-p", "pmux-plugin-fixture", "-p", "pmux-activity-monitor-plugin", "-p", "pmux-activity-connector-plugin", "--release", "--target", "wasm32-unknown-unknown", "--locked"], cwd=REPO, env=guest_env, check=True)
        module = target / "wasm32-unknown-unknown/release/pmux_plugin_fixture.wasm"
        good = REPO / "crates/pmux-plugin-fixture/package"
        bad = scratch / "bad-readiness"
        shutil.copytree(good, bad)
        manifest = (bad / "plugin.toml").read_text().replace('version = "1.0.0"', 'version = "1.0.1"')
        manifest = manifest.replace('notices = ["LICENSE"]', 'notices = ["LICENSE"]\nassets = ["fixture-fail-ready"]')
        (bad / "plugin.toml").write_text(manifest)
        (bad / "fixture-fail-ready").write_text("reject readiness")
        bundle = scratch / "bundle"
        monitor = REPO / "crates/pmux-activity-monitor-plugin/package"
        monitor_module = target / "wasm32-unknown-unknown/release/pmux_activity_monitor_plugin.wasm"
        connector = REPO / "crates/pmux-activity-connector-plugin/package"
        connector_module = target / "wasm32-unknown-unknown/release/pmux_activity_connector_plugin.wasm"
        run("run", "-p", "prismattyc-mux", "--example", "package_plugin", "--locked", "--", str(bundle), str(good), str(module), str(bad), str(module), str(monitor), str(monitor_module), str(connector), str(connector_module))
    if args.feature == "restart-migration":
        run("build", "-p", "prismattyc-mux", "--bin", "pmux", "--bin", "pmuxd", "--locked",
            PRISMATTYC_PLUGIN_BUNDLE_DIR=str(bundle))
        return target / ("release" if args.release else "debug")
    if args.feature == "production":
        manifest = tomllib.loads((REPO / "crates/pmux-activity-monitor-plugin/package/plugin.toml").read_text())
        entries = json.loads((bundle / "pmux-plugins.json").read_bytes())["packages"]
        if any(entry["id"] == manifest["id"] and entry["version"] == manifest["version"] for entry in entries):
            run("test", "-p", "prismattyc-mux", "--lib", "--locked", "packaged_monitor_draws",
                "--", "--ignored", "--nocapture", PRISMATTYC_PLUGIN_BUNDLE_DIR=str(bundle))
        else:
            print(f"Monitor {manifest['version']} is pending publication. Run its fuel test with the candidate bundle.", flush=True)
    run("build", "-p", "prismattyc-mux", "--example", "plugin_frame_probe", "--locked")
    run("build", "-p", "prismattyc-mux", "--bin", "pmux", "--bin", "pmuxd", "--bin", "pmux-attach", "--locked", PRISMATTYC_PLUGIN_BUNDLE_DIR=str(bundle))
    if args.feature == "production" and os.name != "nt":
        run("test", "-p", "prismattyc-mux", "--lib", "--locked", "a_guest_epoch_timeout",
            "--", "--ignored", PRISMATTYC_PLUGIN_BUNDLE_DIR=str(bundle),
            XDG_DATA_HOME=str(scratch / "epoch-test-data"),
            PRISMATTYC_CONFIG=str(scratch / "epoch-test.toml"))
    run("build", "-p", "pmux-mcp", "--locked", PRISMATTYC_PLUGIN_BUNDLE_DIR=str(bundle))
    run("build", "--manifest-path", "tools/activity-monitor/Cargo.toml", "--locked", PRISMATTYC_PLUGIN_BUNDLE_DIR=str(bundle))
    return target / ("release" if args.release else "debug")


class Connection:
    def __init__(self, path):
        self.socket = control_socket(path)
        self.socket.settimeout(45)
        self.reader = self.socket.makefile("rb")
        self.sequence = 0

    def close(self):
        self.reader.close()
        self.socket.close()

    def request(self, kind, **fields):
        self.sequence += 1
        self.socket.sendall((json.dumps({"version": 1, "request_id": self.sequence, "type": kind, **fields}) + "\n").encode())
        frame = self.reader.readline(4 * 1024 * 1024 + 1)
        assert frame.endswith(b"\n") and len(frame) <= 4 * 1024 * 1024
        reply = json.loads(frame)
        assert reply["version"] == 1 and reply["request_id"] == self.sequence
        return reply

    def plugin(self, operation, **fields):
        return self.request("plugin", plugin_api="2.0.0", operation={"operation": operation, **fields})


def offline_catalog(runtime, env):
    """Serve catalog refresh from an empty published catalog, offline.

    A source build bundles packages whose versions may also be published with
    other bytes, and the live listing changes with every release, so the update
    proof must not read the real catalog. The daemon finds this curl first on
    its PATH; every URL it was asked for is logged, and any other URL fails."""
    directory = runtime / "offline-bin"
    directory.mkdir()
    requests = runtime / "catalog-requests.log"
    tag = "pmux-plugins-v1.0.0"
    catalog = b'{"version":1,"packages":[]}'
    asset = f"https://github.com/{REPOSITORY}/releases/download/{tag}/pmux-plugins.json"
    release = [{"tag_name": tag, "draft": False, "prerelease": True, "immutable": True, "assets": [
        {"name": "pmux-plugins.json", "size": len(catalog), "digest": "sha256:" + hashlib.sha256(catalog).hexdigest(), "browser_download_url": asset}]}]
    curl = directory / "curl"
    curl.write_text(f"""#!{sys.executable}
import sys
url = sys.argv[-1]
with open({str(requests)!r}, "a") as log:
    log.write(url + "\\n")
if url.startswith({f"https://api.github.com/repos/{REPOSITORY}/releases?"!r}):
    sys.stdout.write({json.dumps(release)!r})
elif url == {asset!r}:
    sys.stdout.write({catalog.decode()!r})
else:
    sys.stderr.write("curl: the offline catalog has no " + url + "\\n")
    sys.exit(22)
""")
    curl.chmod(0o755)
    env.pop("GITHUB_TOKEN", None)
    env["PATH"] = os.pathsep.join([str(directory), env.get("PATH", "")])
    return requests


def exercise(bins, scratch, feature="all", expected_catalog=None, frame_probe=None):
    # Short socket paths also work with macOS's sockaddr_un limit.
    runtime = Path(tempfile.mkdtemp(prefix="pmux-plug-")).resolve()
    if os.name == "nt":
        try:
            private_windows_directory(runtime)
        except BaseException:
            shutil.rmtree(runtime)
            raise
    config = runtime / "config.toml"
    endpoint = runtime / "daemon.sock"

    def saved_journal():
        # The instance's durable plug-in journal, under the isolated data directory.
        found = list((runtime / "data" / "prismattyc" / "workspaces").glob("*/plugins.json"))
        assert len(found) == 1, found
        return found[0]

    env = {key: value for key, value in os.environ.items() if not key.startswith(("HIVE_", "PMUX_", "PRISMATTYC_"))}
    env.update(XDG_DATA_HOME=str(runtime / "data"), XDG_CONFIG_HOME=str(runtime / "config"), PRISMATTYC_CONFIG=str(config), PMUX_SESSION_AGENTS=str(runtime / "agents.json"))
    if feature != "production":
        # These proofs drive explicit install and enable from an empty store.
        env["PRISMATTYC_DEFAULT_PLUGINS"] = "0"
    catalog_requests = None
    if feature == "all" and os.name != "nt":
        catalog_requests = offline_catalog(runtime, env)
    suffix = ".exe" if os.name == "nt" else ""
    pmux = bins / f"pmux{suffix}"
    pmuxd = bins / f"pmuxd{suffix}"
    if feature == "restart-migration":
        env["PMUX_SERVER"] = str(pmuxd)
        env["XDG_STATE_HOME"] = str(runtime / "state")
    daemon = None
    connections = []
    log = (scratch / "daemon.log").open("wb")

    def setting(on, extra=""):
        temporary = config.with_suffix(".new")
        temporary.write_text(f"start_at_login = false\n[mux]\nexperimental_activity = {'true' if on else 'false'}\n{extra}")
        os.replace(temporary, config)

    def start(restore_workspace=False):
        nonlocal daemon
        program = ["cmd.exe", "/d", "/c", "pause > nul"] if os.name == "nt" else ["/bin/sh", "-c", "read -r line"]
        arguments = [str(pmuxd), "--socket", str(endpoint)]
        if restore_workspace:
            arguments.append("--restore-workspace")
        process = subprocess.Popen([*arguments, "--", *program], env=env, stdout=log, stderr=log)
        daemon = process
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if process.poll() is not None:
                log.flush()
                detail = (scratch / "daemon.log").read_text(errors="replace")[-16384:]
                detail = detail.replace(str(runtime), "<runtime>").replace(str(scratch), "<proof>")
                raise RuntimeError("isolated daemon exited:\n" + detail)
            try:
                if endpoint.with_suffix(".pid").read_text().strip() != str(process.pid):
                    time.sleep(0.02)
                    continue
                connection = Connection(endpoint)
                connections.append(connection)
                return process, connection
            except OSError:
                time.sleep(0.02)
        process.kill()
        process.wait()
        raise RuntimeError("isolated daemon did not become ready")

    def stop(process):
        process.terminate()
        try:
            process.wait(5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()

    def cli(*args, succeeds=True, text=False):
        result = subprocess.run([str(pmux), "--socket", str(endpoint), "plugin", *args], env=env, capture_output=True, text=True, encoding="utf-8", timeout=45)
        assert (result.returncode == 0) == succeeds, result.stderr
        if not succeeds:
            return result.stderr
        return result.stdout if text else json.loads(result.stdout)

    def tool(name, arguments="{}"):
        result = cli("invoke", PLUGIN, name, arguments)
        assert result["result"] == "tool"
        return json.loads(result["json"])

    def core(*args):
        result = subprocess.run([str(pmux), "--socket", str(endpoint), *args], env=env, capture_output=True, text=True, encoding="utf-8", timeout=45)
        assert result.returncode == 0, result.stderr
        return result.stdout

    def restart_migration():
        monitor = "org.moonbase.activity-monitor"
        connector = "org.moonbase.activity-connector"
        older = "1.3.4"
        newest = max(
            (entry for entry in expected_catalog if entry["id"] == monitor),
            key=lambda entry: tuple(map(int, entry["version"].split("."))),
        )
        assert newest["version"] != older, newest
        catalog = cli("discover")["packages"]
        assert sorted(entry["sha256"] for entry in catalog) == sorted(
            entry["sha256"] for entry in expected_catalog
        ), catalog
        grants = ["activity.read:local"]
        cli("install", monitor, "--version", older)
        cli("enable", monitor, "--version", older, "--allow", grants[0])
        cli("install", connector, "--version", "1.0.1")
        cli("enable", connector, "--version", "1.0.1", "--allow", grants[0])
        disabled = cli("disable", connector)["state"]

        def selections():
            return {state["id"]: state for state in cli("list")["states"]}

        def record(name, data):
            (scratch / f"restart-migration-{name}.json").write_text(json.dumps(data, indent=2) + "\n")

        before = selections()
        assert before[monitor]["enabled"] and before[monitor]["selected"]["version"] == older
        assert before[monitor]["grants"] == grants
        assert before[connector] == disabled and disabled["enabled"] is False
        record("before", before)

        session = "default"
        assert [item["name"] for item in baseline] == [session], baseline
        old_pid = json.loads(core("versions"))["daemon"]["pid"]
        env.pop("PRISMATTYC_DEFAULT_PLUGINS")
        try:
            deferred = json.loads(core("restart", "--daemon", "--json"))
            record("deferred", deferred)
            assert [item["status"] for item in deferred["components"]] == ["deferred", "pending"], deferred
            assert json.loads(core("versions"))["daemon"]["pid"] == old_pid
            assert session in core("ls") and selections() == before
            core("stop", session)

            restarted = json.loads(core("restart", "--daemon", "--json"))
            record("restart", restarted)
            assert restarted["components"] == [
                {"component": "daemon", "status": "restarted"},
                {"component": "plugins", "status": "reconciled", "changed": [monitor], "failures": []},
            ], restarted
            after = selections()
            record("after", after)
            assert json.loads(core("versions"))["daemon"]["pid"] != old_pid
            assert after[monitor]["selected"]["version"] == newest["version"], after
            assert after[monitor]["selected"]["digest"] == newest["sha256"], after
            assert after[monitor]["enabled"] and after[monitor]["grants"] == grants, after
            assert after[connector] == disabled, after
            print(f"PASS CLI restart: monitor {older} -> {newest['version']} with the same grant, "
                  "connector 1.0.1 stays disabled, live session defers migration", flush=True)
        finally:
            core("stop")
            assert json.loads(core("versions"))["daemon"]["status"] == "not_running"

    def cpu_seconds(pid):
        if os.name == "nt":
            output = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command",
                f"(Get-Process -Id {pid}).TotalProcessorTime.TotalSeconds"],
                capture_output=True, text=True, timeout=30, check=True).stdout
            return float(output.strip())
        stat = Path(f"/proc/{pid}/stat")
        if stat.exists():
            fields = stat.read_text().rsplit(")", 1)[1].split()
            return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
        value = subprocess.run(["ps", "-o", "time=", "-p", str(pid)], capture_output=True, text=True, timeout=10, check=True).stdout.strip()
        days, _, clock = value.rpartition("-")
        seconds = 0.0
        for part in clock.split(":"):
            seconds = seconds * 60 + float(part)
        return seconds + int(days or 0) * 86400

    def workers():
        # pmuxd's plug-in workers are copies of pmuxd; panes are other programs.
        if os.name == "nt":
            output = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command",
                f"Get-CimInstance Win32_Process -Filter 'ParentProcessId={daemon.pid}' | "
                "Where-Object { $_.Name -like 'pmuxd*' } | ForEach-Object { $_.ProcessId }"],
                capture_output=True, text=True, timeout=30, check=True).stdout
            return [int(line) for line in output.split()]
        output = subprocess.run(["ps", "-A", "-o", "pid=,ppid=,comm="], capture_output=True, text=True, timeout=10, check=True).stdout
        found = []
        for line in output.splitlines():
            fields = line.split(None, 2)
            if len(fields) == 3 and fields[1] == str(daemon.pid) and Path(fields[2]).name.startswith("pmuxd"):
                found.append(int(fields[0]))
        return found

    def activity_bench():
        # Repeatable cost of seat metadata: N live seats, then the reads a
        # monitor and pmuxd's own session projection make.
        connector = "org.moonbase.activity-connector"
        cli("install", connector)
        cli("enable", connector, "--allow", "activity.read:local")
        count = int(os.environ.get("ACTIVITY_BENCH_SEATS", "20"))
        program = "cmd.exe" if os.name == "nt" else "/bin/sh"
        argv = ["/d", "/c", "pause > nul"] if os.name == "nt" else ["-c", "read -r line"]
        for index in range(count):
            name = f"bench-seat-{index:02d}"
            reply = connection.request("create_session", name=name,
                spawn={"program": program, "argv": argv, "cwd": None, "env": {}},
                agent_id=name, headless=False)
            assert reply["status"] == "ok", reply

        def read_ms():
            started = time.perf_counter()
            reply = connection.request("read_activity", cursor=None, limit=256)
            elapsed = (time.perf_counter() - started) * 1000
            assert reply["status"] == "ok", reply
            seats = reply["response"]["page"]["sessions"]["seats"]
            assert sum(seat["seat"].startswith("bench-seat-") for seat in seats) == count, seats
            last_states.clear()
            last_states.extend(seat["state"] for seat in seats if seat["seat"].startswith("bench-seat-"))
            return elapsed

        last_states = []

        def summary(values):
            ordered = sorted(values)
            return {"median": round(ordered[len(ordered) // 2], 2), "max": round(ordered[-1], 2), "n": len(ordered)}

        time.sleep(3)
        read_ms()
        # Every bench seat has a live pane, so its processes are inspected.
        assert "stopped" not in last_states, last_states
        cold = []
        for _ in range(5):
            time.sleep(2.5)
            cold.append(read_ms())
        burst = [read_ms() for _ in range(40)]
        snapshot = []
        snapshot_failures = []
        for _ in range(5):
            started = time.perf_counter()
            # Record a failed snapshot (such as a plug-in call deadline) instead
            # of stopping, so a slow baseline still produces numbers.
            result = subprocess.run([str(pmux), "--socket", str(endpoint), "plugin", "run", monitor, "--snapshot", "--cols", "120", "--rows", "40"],
                env=env, capture_output=True, text=True, encoding="utf-8", timeout=120)
            snapshot.append((time.perf_counter() - started) * 1000)
            if result.returncode != 0 or "bench-seat-" not in result.stdout:
                snapshot_failures.append(result.stderr.strip().splitlines()[-1][:200] if result.stderr.strip() else "no seats drawn")
        window = float(os.environ.get("ACTIVITY_BENCH_WINDOW", "10"))
        before = cpu_seconds(daemon.pid)
        time.sleep(window)
        idle = cpu_seconds(daemon.pid) - before
        # A monitor reads up to two pages every 250 ms.
        before = cpu_seconds(daemon.pid)
        deadline = time.monotonic() + window
        polls = 0
        while time.monotonic() < deadline:
            read_ms()
            read_ms()
            polls += 1
            time.sleep(0.25)
        polled = cpu_seconds(daemon.pid) - before

        def rss_mb(pid):
            if os.name == "nt":
                output = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command",
                    f"(Get-Process -Id {pid}).WorkingSet64"],
                    capture_output=True, text=True, timeout=30, check=True).stdout
                return round(int(output.strip()) / 2**20, 1)
            status = Path(f"/proc/{pid}/status")
            if status.exists():
                line = next(line for line in status.read_text().splitlines() if line.startswith("VmRSS:"))
                return round(int(line.split()[1]) / 1024, 1)
            output = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True, timeout=10, check=True).stdout
            return round(int(output.strip()) / 1024, 1)

        def worker_cpu():
            return sum(cpu_seconds(pid) for pid in workers())

        def worker_rss():
            return round(sum(rss_mb(pid) for pid in workers()), 1)

        pmuxd_rss_idle = rss_mb(daemon.pid)
        # The live monitor in a pane, the way the Activity Monitor Space runs it.
        live_monitor = "org.moonbase.activity-monitor"
        cli("install", live_monitor)
        cli("enable", live_monitor, "--allow", "activity.read:local")
        launcher = bins / f"pmux-activity-monitor{suffix}"
        reply = connection.request("create_session", name="bench-monitor",
            spawn={"program": str(launcher), "argv": ["--socket", str(endpoint)], "cwd": None, "env": {}},
            headless=False)
        assert reply["status"] == "ok", reply

        def monitor_pid():
            snapshot = connection.request("snapshot")["response"]["snapshot"]
            panes = [pane for session in snapshot["sessions"] if session["name"] == "bench-monitor"
                     for window in session["windows"] for pane in window["panes"]]
            return panes[0]["child_pid"] if panes and panes[0].get("child_pid") else None

        deadline = time.monotonic() + 20
        while monitor_pid() is None:
            assert time.monotonic() < deadline, "the live monitor never started"
            time.sleep(0.25)
        viewer = monitor_pid()
        time.sleep(5)
        before = (cpu_seconds(daemon.pid), cpu_seconds(viewer), worker_cpu())
        time.sleep(window)
        after = (cpu_seconds(daemon.pid), cpu_seconds(viewer), worker_cpu())
        watched = [round(100 * (late - early) / window, 1) for early, late in zip(before, after)]
        rss_watched = (rss_mb(daemon.pid), rss_mb(viewer), worker_rss())
        # Seat load: every seat runs one turn with a test every two seconds.
        published = 0

        def publish(seat, run, kind):
            nonlocal published
            event = {"schema_version": 1, "seat": seat, "run_id": run,
                     "event_id": hashlib.sha256(f"{seat}:{run}:{kind}:{time.monotonic_ns()}".encode()).hexdigest(),
                     "source": "hooks", "kind": kind}
            reply = connection.request("publish_activity", event=event)
            assert reply["status"] == "ok", reply
            published += 1

        before = (cpu_seconds(daemon.pid), cpu_seconds(viewer), worker_cpu())
        started = time.monotonic()
        deadline = started + window
        turn = 0
        while time.monotonic() < deadline:
            turn += 1
            for index in range(count):
                seat = f"bench-seat-{index:02d}"
                run = hashlib.sha256(f"{seat}:{turn}".encode()).hexdigest()
                for kind in ("turn_started", "test_started", "test_passed", "turn_finished"):
                    publish(seat, run, kind)
            time.sleep(2.0)
        loaded_window = time.monotonic() - started
        after = (cpu_seconds(daemon.pid), cpu_seconds(viewer), worker_cpu())
        loaded = [round(100 * (late - early) / loaded_window, 1) for early, late in zip(before, after)]
        rss_loaded = (rss_mb(daemon.pid), rss_mb(viewer), worker_rss())
        assert monitor_pid() == viewer, "the live monitor exited under load"
        live = {
            "pmuxd_rss_mb_idle_feed_on": pmuxd_rss_idle,
            "watched_idle": {"pmuxd_cpu_percent": watched[0], "monitor_cpu_percent": watched[1],
                             "plugin_worker_cpu_percent": watched[2],
                             "pmuxd_rss_mb": rss_watched[0], "monitor_rss_mb": rss_watched[1],
                             "plugin_worker_rss_mb": rss_watched[2]},
            "watched_under_load": {"events_per_second": round(published / loaded_window, 1),
                                   "pmuxd_cpu_percent": loaded[0], "monitor_cpu_percent": loaded[1],
                                   "plugin_worker_cpu_percent": loaded[2],
                                   "pmuxd_rss_mb": rss_loaded[0], "monitor_rss_mb": rss_loaded[1],
                                   "plugin_worker_rss_mb": rss_loaded[2]},
        }
        measured = subprocess.run(["git", "rev-parse", "HEAD"], cwd=REPO, capture_output=True, text=True)
        result = {
            "commit": measured.stdout.strip() if measured.returncode == 0 else None,
            "seats": count,
            "platform": sys.platform,
            "cold_read_ms": summary(cold),
            "back_to_back_read_ms": summary(burst),
            "monitor_snapshot_ms": summary(snapshot),
            "monitor_snapshot_failures": len(snapshot_failures),
            "monitor_snapshot_errors": sorted(set(snapshot_failures)),
            "pmuxd_cpu_percent_idle_feed_on": round(100 * idle / window, 1),
            "pmuxd_cpu_percent_monitor_polling": round(100 * polled / window, 1),
            "monitor_polls": polls,
            "seat_states": sorted(set(last_states)),
            "live_monitor": live,
        }
        (scratch / "activity-bench.json").write_text(json.dumps(result, indent=2) + "\n")
        print("ACTIVITY_BENCH " + json.dumps(result), flush=True)

    def discovery_proof():
        nonlocal connection, daemon
        connector = "org.moonbase.activity-connector"
        monitor = "org.moonbase.activity-monitor"
        for plugin in [connector, monitor]:
            cli("install", plugin)
            cli("enable", plugin, "--allow", "activity.read:local")

        def create(name):
            program = "cmd.exe" if os.name == "nt" else "/bin/sh"
            argv = ["/d", "/c", "pause > nul"] if os.name == "nt" else ["-c", "read -r line"]
            reply = connection.request("create_session", name=name,
                spawn={"program":program,"argv":argv,"cwd":None,"env":{}},
                agent_id=name, headless=False)
            assert reply["status"] == "ok", reply
            return reply["response"]["session_id"]

        def seats():
            reply = cli("invoke", connector, "seats")
            assert not reply["is_error"], reply
            return {seat["seat"]:seat for seat in json.loads(reply["json"])["seats"]}

        quiet = create("quiet-seat")
        create("unhooked-seat")
        initial = connection.request("read_activity", cursor=None, limit=256)["response"]["page"]
        assert initial["cursor"]["sequence"] == initial["current_sequence"], initial
        assert all(record["event"]["source"] == "runtime" for record in initial["records"]), initial
        assert {seat["seat"] for seat in initial["sessions"]["seats"]} == {"quiet-seat", "unhooked-seat"}
        observed = seats()
        assert {"quiet-seat", "unhooked-seat"} <= observed.keys(), observed
        for name in ("quiet-seat", "unhooked-seat"):
            initial_count = sum(record["event"]["seat"] == name for record in initial["records"])
            assert observed[name]["retained_events"] >= initial_count, observed[name]
            if observed[name]["retained_events"]:
                assert observed[name]["last_source"] == "runtime", observed[name]
        first_frame = cli("run", monitor, "--snapshot", "--cols", "100", "--rows", "30", text=True)
        assert "quiet-seat" in first_frame and "unhooked-seat" in first_frame, first_frame
        (scratch / "discovery-initial.json").write_text(json.dumps(initial, indent=2) + "\n")
        (scratch / "discovery-initial-frame.txt").write_text(first_frame)
        core("space", "save", "activity-discovery", "quiet-seat", "unhooked-seat")
        stop(daemon)
        daemon, connection = start(restore_workspace=True)
        deadline = time.monotonic() + 5
        while True:
            restored = connection.request("read_activity", cursor=None, limit=256)["response"]["page"]
            restored_seats = {seat["seat"]: seat for seat in restored["sessions"]["seats"]}
            assert {"quiet-seat", "unhooked-seat"} <= restored_seats.keys(), restored
            if all(restored_seats[name]["state"] == "idle" for name in ("quiet-seat", "unhooked-seat")):
                break
            if time.monotonic() >= deadline:
                break
            time.sleep(0.1)
        if not all(restored_seats[name]["state"] == "idle" for name in ("quiet-seat", "unhooked-seat")):
            processes = subprocess.run(["ps", "-axo", "pid,ppid,pgid,tpgid,command"], capture_output=True, text=True).stdout
            shell_processes = [line for line in processes.splitlines() if "read -r line" in line or "pmuxd --socket" in line]
            raise AssertionError(f"restored session health was not idle: {restored}; processes={shell_processes}")
        restored_frame = cli("run", monitor, "--snapshot", "--cols", "100", "--rows", "30", text=True)
        assert "quiet-seat" in restored_frame and "unhooked-seat" in restored_frame, restored_frame
        (scratch / "discovery-daemon-restarted.json").write_text(json.dumps(restored, indent=2) + "\n")
        (scratch / "discovery-daemon-restarted-frame.txt").write_text(restored_frame)
        for sequence in range(520):
            reply = connection.request("publish_activity", event={"schema_version":1,
                "seat":"busy-seat", "run_id":"busy-run", "event_id":f"event-{sequence}",
                "source":"hooks", "kind":"working"})
            assert reply["status"] == "ok", reply
        page = connection.request("read_activity", cursor=restored["cursor"], limit=256)["response"]["page"]
        assert page["reset"] == "retention_gap" and len(page["records"]) == 256, page
        assert all(record["event"]["seat"] == "busy-seat" for record in page["records"])
        assert {"quiet-seat", "unhooked-seat"} <= seats().keys()
        restarted = cli("run", monitor, "--snapshot", "--cols", "100", "--rows", "30", text=True)
        assert "quiet-seat" in restarted and "unhooked-seat" in restarted, restarted
        (scratch / "discovery-retention-gap.json").write_text(json.dumps(page, indent=2) + "\n")
        (scratch / "discovery-restarted-frame.txt").write_text(restarted)
        core("new", "--no-attach", "--no-agent", "discovery-view", "--",
            str(pmux), "--socket", str(endpoint), "plugin", "run", monitor, "--no-pixels")
        view = next(session for session in connection.request("snapshot")["response"]["snapshot"]["sessions"] if session["name"] == "discovery-view")
        pane = view["windows"][0]["panes"][0]["id"]

        def screen(needle):
            deadline = time.monotonic() + 45
            while time.monotonic() < deadline:
                output = core("save-buffer", str(pane), "-")
                if needle in output:
                    return output
                time.sleep(0.1)
            raise AssertionError(f"live discovery view did not show {needle}: {output}")

        screen("quiet-seat")
        create("later-seat")
        screen("later-seat")
        reply = connection.request("destroy_session", session_id=quiet)
        assert reply["status"] == "ok", reply
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            removed = seats().get("quiet-seat")
            if removed and removed["last_source"] == "runtime" and removed["last_kind"] == "stopped":
                break
            time.sleep(0.1)
        assert removed and removed["last_kind"] == "stopped", removed
        final_screen = screen("down")
        assert "quiet-seat" in final_screen and "later-seat" in final_screen, final_screen
        (scratch / "discovery-live-frame.txt").write_text(final_screen)
        (scratch / "discovery-result.json").write_text(json.dumps({"status":"PASS", "checks":["runtime seed events only", "pmuxd workspace restore", "named idle seats after restart", "520-event retention gap", "fresh monitor", "live discovery", "stopped seat remains visible"]}, indent=2) + "\n")
        print("PASS named shell-idle seat discovery after daemon restore; unchanged cursor; 520-event retention gap; fresh monitor views retain quiet seats; live periodic discovery and stopped-seat display; existing activity-only grants", flush=True)

    def seat_states_proof():
        """Scripted seats on a real pmuxd: hooks and pane output decide working,
        stuck, idle and pane-only states the same way, whatever pmuxd's own
        output-only verdict says. Takes about six minutes of real time."""
        assert os.name != "nt", "seat-states uses Unix process names"
        connector = "org.moonbase.activity-connector"
        monitor = "org.moonbase.activity-monitor"
        cli("install", connector)
        cli("enable", connector, "--allow", "activity.read:local")
        # sleep under a name like an agent CLI: pmuxd sees an agent in front.
        # A link keeps that name in argv; a copied system binary may not run.
        agent_bin = scratch / "agent-bin"
        agent_bin.mkdir()
        agent = agent_bin / "codex"
        agent.symlink_to(shutil.which("sleep"))
        sessions = {}

        def create(name, script):
            reply = connection.request("create_session", name=name,
                spawn={"program": "/bin/sh", "argv": ["-c", script], "cwd": None, "env": {}},
                agent_id=name, headless=False)
            assert reply["status"] == "ok", reply
            sessions[name] = reply["response"]["session_id"]

        counter = [0]

        def publish(seat, kind):
            counter[0] += 1
            event = {"schema_version": 1, "seat": seat, "run_id": f"{seat}-run",
                     "event_id": f"{seat}-{counter[0]}", "source": "hooks", "kind": kind}
            assert connection.request("publish_activity", event=event)["status"] == "ok"

        def daemon_states():
            page = connection.request("read_activity", cursor=None, limit=1)["response"]["page"]
            return {seat["seat"]: seat["state"] for seat in page["sessions"]["seats"]}

        try:
            for name in ("hooked-quiet", "open-turn", "finished-turn"):
                create(name, f"echo started; exec {agent} 900")
            create("pane-only", "while :; do echo tick; sleep 15; done")
            for name in ("hooked-quiet", "open-turn", "finished-turn"):
                publish(name, "turn_started")
            publish("open-turn", "tool_started")
            publish("finished-turn", "turn_finished")
            quiet_since = time.monotonic()
            deadline = quiet_since + 9 * 60
            beat = 0.0
            while True:
                states = daemon_states()
                if time.monotonic() - beat >= 30:
                    # The hooks keep reporting while the pane prints nothing.
                    publish("hooked-quiet", "tool_started" if counter[0] % 2 else "tool_finished")
                    beat = time.monotonic()
                if states.get("hooked-quiet") == "stuck" and time.monotonic() - quiet_since >= 5 * 60 + 10:
                    break
                assert time.monotonic() < deadline, f"pmuxd never called the quiet agent pane stuck: {states}"
                time.sleep(2)
            publish("hooked-quiet", "tool_started")
            frame = cli("run", monitor, "--snapshot", "--cols", "100", "--rows", "16", text=True)
            states = daemon_states()
            (scratch / "seat-states-frame.txt").write_text(frame)
            (scratch / "seat-states-daemon.json").write_text(json.dumps(states, indent=2, sort_keys=True) + "\n")
            rows = {name: next((line for line in frame.splitlines() if f" {name} " in line), "") for name in sessions}
            for name, row in rows.items():
                assert " local " in row, (name, frame)
            # pmuxd's verdict (an agent with five quiet minutes of output) says stuck;
            # its hooks say working, and the monitor agrees with the hooks.
            assert states["hooked-quiet"] == "stuck", states
            assert "●" in rows["hooked-quiet"] and "stuck" not in rows["hooked-quiet"], frame
            assert "!" in rows["open-turn"] and "stuck" in rows["open-turn"], frame
            assert "○" in rows["finished-turn"] and "idle" in rows["finished-turn"], frame
            assert "●" in rows["pane-only"] and "no events" in rows["pane-only"], frame
        finally:
            for session_id in sessions.values():
                connection.request("destroy_session", session_id=session_id)
        (scratch / "seat-states-result.json").write_text(json.dumps({"status": "PASS", "daemon": states, "rows": rows}, indent=2) + "\n")
        print("PASS seat states on a real pmuxd: hooked agent with a quiet pane stays working while pmuxd calls it stuck; open turn stuck after five quiet minutes; finished turn settles to idle; pane-only seat works by output; every row names its source", flush=True)

    def mcp_proof(arguments, activity_only, expected_seats=()):
        import queue
        import threading
        messages = queue.Queue(maxsize=16)
        error_log = (scratch / "mcp-stderr.log").open("wb")
        process = subprocess.Popen([str(bins / f"pmux-mcp{suffix}"), *arguments], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=error_log, env={**env,"PMUX_SOCKET":str(endpoint),"PMUX_AGENT":"INVALID AMBIENT ID"})

        def receive():
            try:
                while True:
                    line = process.stdout.readline(4 * 1024 * 1024 + 1)
                    if not line:
                        break
                    assert line.endswith(b"\n") and len(line) <= 4 * 1024 * 1024
                    messages.put(json.loads(line), timeout=10)
            except Exception as error:
                messages.put(error, timeout=10)

        reader = threading.Thread(target=receive, daemon=True)
        reader.start()
        def request(identity, method, params):
            process.stdin.write((json.dumps({"jsonrpc":"2.0","id":identity,"method":method,"params":params})+"\n").encode())
            process.stdin.flush()
            while True:
                response = messages.get(timeout=30)
                assert isinstance(response, dict), response
                if response.get("id") == identity:
                    assert "result" in response, response
                    return response["result"]
        try:
            request(1,"initialize",{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"plugin-proof","version":"1"}})
            process.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
            process.stdin.flush()
            tools = request(2,"tools/list",{})["tools"]
            names = sorted(tool["name"] for tool in tools)
            if activity_only:
                assert names == ["pmux_activity_hosts","pmux_activity_poll","pmux_activity_recent","pmux_activity_seats","pmux_activity_wait"], names
                assert all("outputSchema" in tool for tool in tools)
                result = request(3,"tools/call",{"name":"pmux_activity_hosts","arguments":{}})
                assert not result.get("isError", False), result
                assert json.loads(result["content"][0]["text"])["hosts"] == [{"label":"local","endpoint":"local"}]
                result = request(4,"tools/call",{"name":"pmux_activity_seats","arguments":{}})
                assert not result.get("isError", False), result
                seats = json.loads(result["content"][0]["text"])
                assert seats["retained_history_only"] is False, seats
                assert [seat["seat"] for seat in seats["seats"]] == list(expected_seats), seats
                result = request(5,"tools/call",{"name":"pmux_activity_poll","arguments":{}})
                assert result["isError"] and json.loads(result["content"][0]["text"])["error"]["code"] == "rate_limited", result
            else:
                assert "pmux_inbox" in names and not any(name.startswith("pmux_activity_") for name in names)
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
            reader.join(timeout=2)
            error_log.close()
        assert process.returncode == 0, (scratch / "mcp-stderr.log").read_text()


    def mcp_http_proof(expected_seats=()):
        import urllib.error
        import urllib.request
        secret = "http-proof-" + hashlib.sha256(os.urandom(16)).hexdigest()
        process = subprocess.Popen([str(bins / f"pmux-mcp{suffix}"), "--activity-only", "--listen", "127.0.0.1:0", "--token-env", "PMUX_MCP_HTTP_PROOF"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, env={**env,"PMUX_SOCKET":str(endpoint),"PMUX_MCP_HTTP_PROOF":secret,"PMUX_AGENT":"INVALID AMBIENT ID"})
        try:
            announced = process.stderr.readline().decode()
            assert secret not in announced and "http://127.0.0.1:" in announced, announced
            url = "http://" + announced.split("http://", 1)[1].strip()
            def call(identity, method, params, bearer):
                headers = {"Content-Type":"application/json","Accept":"application/json, text/event-stream"}
                if bearer is not None:
                    headers["Authorization"] = bearer
                body = json.dumps({"jsonrpc":"2.0","id":identity,"method":method,"params":params}).encode()
                try:
                    with urllib.request.urlopen(urllib.request.Request(url, body, headers), timeout=30) as reply:
                        return reply.status, json.loads(reply.read())
                except urllib.error.HTTPError as error:
                    return error.code, None
            initialize = {"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"plugin-proof","version":"1"}}
            assert call(1, "initialize", initialize, None)[0] == 401
            assert call(1, "initialize", initialize, "Bearer " + secret + "x")[0] == 401
            bearer = "Bearer " + secret
            assert call(1, "initialize", initialize, bearer)[0] == 200
            status, reply = call(2, "tools/list", {}, bearer)
            names = sorted(tool["name"] for tool in reply["result"]["tools"])
            assert status == 200 and names == ["pmux_activity_hosts","pmux_activity_poll","pmux_activity_recent","pmux_activity_seats","pmux_activity_wait"], (status, names)
            status, reply = call(3, "tools/call", {"name":"pmux_activity_hosts","arguments":{}}, bearer)
            assert status == 200 and not reply["result"].get("isError", False), reply
            assert json.loads(reply["result"]["content"][0]["text"])["hosts"] == [{"label":"local","endpoint":"local"}]
            status, reply = call(4, "tools/call", {"name":"pmux_activity_seats","arguments":{}}, bearer)
            seats = json.loads(reply["result"]["content"][0]["text"])
            assert [seat["seat"] for seat in seats["seats"]] == list(expected_seats), seats
            status, reply = call(5, "tools/call", {"name":"pmux_send","arguments":{"to":"x","summary":"y"}}, bearer)
            assert status != 200 or reply.get("error") or reply["result"].get("isError"), reply
        finally:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
            process.stderr.close()

    def terminal_view():
        command = [str(pmux), "--socket", str(endpoint), "plugin", "run", "org.moonbase.activity-monitor", "--no-pixels"]
        driver = runtime / "terminal-driver.py"
        modes = runtime / "terminal-modes.json"
        driver.write_text('''import ctypes, json, os, subprocess, sys
from pathlib import Path
def modes():
    if os.name == "nt":
        from ctypes import wintypes
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.GetStdHandle.argtypes = [wintypes.DWORD]
        kernel.GetStdHandle.restype = wintypes.HANDLE
        kernel.GetConsoleMode.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
        result = []
        for stream in [-10, -11]:
            value = wintypes.DWORD()
            if not kernel.GetConsoleMode(kernel.GetStdHandle(stream), ctypes.byref(value)):
                raise ctypes.WinError(ctypes.get_last_error())
            result.append(value.value)
        return repr(result)
    import termios
    attributes = termios.tcgetattr(0)
    if sys.platform == "darwin":
        # XNU sets this queue-state bit whenever it restores ICANON.
        # https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/tty.c
        attributes[3] &= ~termios.PENDIN
    return repr(attributes)
before = modes()
for arguments, expected_exit in [(["--help"], 0), (["tutorial", "--help"], 0),
                                 (["uninstall", "--help"], 0), (["mail", "--help"], 0),
                                 (["space", "invalid-console-proof-verb"], 2),
                                 (["session", "invalid-console-proof-verb"], 2)]:
    check = subprocess.run([*sys.argv[2:5], *arguments], capture_output=True)
    observed = modes()
    if check.returncode != expected_exit or observed != before:
        record = {"arguments":arguments,"before":before,"after":observed,
                  "exit":check.returncode,"expected_exit":expected_exit}
        Path(sys.argv[1]).write_text(json.dumps(record))
        raise AssertionError(record)
result = subprocess.run(sys.argv[2:])
after = modes()
Path(sys.argv[1]).write_text(json.dumps({"before":before,"after":after,"exit":result.returncode}))
print("view-restored" if before == after and result.returncode == 0 else "view-mode-leaked", flush=True)
sys.stdin.readline()
''')
        command = [sys.executable, str(driver), str(modes), *command]
        core("new", "--no-attach", "--no-agent", "plugin-view-proof", "--", *command)
        session = next(session for session in connection.request("snapshot")["response"]["snapshot"]["sessions"] if session["name"] == "plugin-view-proof")
        window = session["windows"][0]
        pane = window["panes"][0]["id"]

        def screen(needle):
            deadline = time.monotonic() + 10
            last = ""
            while time.monotonic() < deadline:
                last = core("save-buffer", str(pane), "-")
                if needle in last:
                    return last
                time.sleep(0.05)
            raise AssertionError(f"live view did not show {needle!r}: {last!r}")

        screen("fixture-seat")
        feed(False)
        screen("feed off")
        feed(True)
        screen("connected")
        assert connection.request("publish_activity", event={"schema_version":1,"seat":"fixture-seat","run_id":"run-live","event_id":"live-1","source":"hooks","kind":"waiting"})["status"] == "ok"
        screen("fixture-seat")
        core("send", str(pane), "?", "--literal", "--force")
        screen("Keys")
        core("send", str(pane), "x", "--literal", "--force")
        assert connection.request("resize", window_id=window["id"], cols=42, rows=12)["status"] == "ok"
        screen("fixture-seat")
        # Monitor 1.5.0 takes its keys from the keymap: move quit from q to z.
        # A pinned bundle may still carry an earlier monitor that reads raw keys.
        selected = cli("inspect", "org.moonbase.activity-monitor")["state"]["selected"]["version"]
        quit_key = "q"
        if tuple(map(int, selected.split("."))) >= (1, 5, 0):
            setting(True, '[key_contexts."plugin.org.moonbase.activity-monitor.main"]\nquit = ["z"]\n')
            core("send", str(pane), "q", "--literal", "--force")
            core("send", str(pane), "?", "--literal", "--force")
            screen("Keys")
            core("send", str(pane), "x", "--literal", "--force")
            quit_key = "z"
            print(f"PASS monitor {selected} keys follow the config: q unbound, z quits", flush=True)
            # Monitor 1.6.0 also shows the bound keys in its hints.
            if tuple(map(int, selected.split("."))) >= (1, 6, 0):
                assert connection.request("resize", window_id=window["id"], cols=120, rows=30)["status"] == "ok"
                footer = screen("z  quit")
                assert "q  quit" not in footer, footer
                print(f"PASS monitor {selected} hints follow the config: the footer reads z quit", flush=True)
        else:
            print(f"SKIP live key rebinding: monitor {selected} predates key actions", flush=True)
        core("send", str(pane), quit_key, "--literal", "--force")
        try:
            restored = screen("view-restored")
        except AssertionError:
            raise AssertionError(modes.read_text() if modes.exists() else "terminal driver did not return") from None
        assert "view-mode-leaked" not in restored

    def feed(on):
        setting(on)
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            reply = connection.request("read_activity", cursor=None, limit=1)
            if on and reply["status"] == "ok":
                return reply["response"]["page"]["epoch"]
            if not on and reply["status"] == "error" and reply["error"]["code"] == "activity_disabled":
                return None
            time.sleep(0.05)
        raise AssertionError("feed setting did not apply live")

    def remote_proof(query_only=False, expected_seats=()):
        fixture = runtime / "endpoint-fixture.py"
        fixture.write_text('''import json, os, sys, time
from pathlib import Path
mode, marker = sys.argv[1:3]
if mode == "tail":
    Path(marker).write_text(str(os.getpid()))
    after, count, epoch = 0, 2, "def2"
else:
    with Path(marker).open("a") as output:
        output.write(json.dumps(sys.argv[3:])+"\\n")
    args = sys.argv[3:]
    assert args[:6] == ["activity","poll","--limit","256","--host-label","remote-query"]
    after = int(args[7].split(":")[1]) if len(args) == 8 else 0
    count, epoch = 300, "abc1"
end = min(after+256, count)
records = [{"sequence":n,"received_at_ms":1000+n,"event":{"schema_version":1,"seat":"remote-seat","run_id":"run-remote","event_id":f"event-{n}","source":"hooks","kind":"test_failed"}} for n in range(after+1,end+1)]
page = {"epoch":epoch,"oldest_sequence":1,"current_sequence":count,"records":records,"cursor":{"epoch":epoch,"sequence":end},"has_more":end<count,"reset":None}
if mode == "tail":
    print(json.dumps({"type":"activity","page":page}), flush=True)
    while True: time.sleep(1)
else:
    print(json.dumps({"schema_version":1,"host":"remote-query","page":page},indent=2),flush=True)
''')
        query_log = runtime / "query-arguments.jsonl"
        pid_file = runtime / "tail-helper.pid"
        query_argv = [sys.executable,str(fixture),"query",str(query_log)]
        tail_argv = [sys.executable,str(fixture),"tail",str(pid_file)]
        cli("endpoint","add","remote-query","--command-query",json.dumps(query_argv))
        cli("endpoint","add","remote-tail","--command-tail",json.dumps(tail_argv))
        cli("endpoint","add","other-socket","--socket",str(endpoint))
        cli("enable",connector,"--allow","activity.read:local","--allow","activity.read:remote-query","--allow","activity.read:remote-tail","--allow","activity.read:other-socket")
        cli("enable",monitor,"--allow","activity.read:local","--allow","activity.read:remote-query","--allow","activity.read:remote-tail","--allow","activity.read:other-socket")
        deadline = time.monotonic()+15
        while True:
            reply = cli("invoke",connector,"seats",json.dumps({"host":"remote-query"}))
            value = json.loads(reply["json"])
            if not reply["is_error"]: break
            assert time.monotonic() < deadline, value
            time.sleep(0.25)
        assert value["seats"][0]["retained_events"] == 300 and value["cursor"] == {"epoch":"abc1","sequence":300}, value
        assert value["retained_history_only"] is True, value
        if query_only:
            (scratch / "remote-query-result.json").write_text(json.dumps(value, indent=2) + "\n")
            print("PASS legacy remote query retains all 300 events and its source cursor without current-session metadata", flush=True)
            return
        text = cli("run",monitor,"--snapshot","--cols","100","--rows","24","--endpoint","remote-tail",text=True)
        assert "remote-tail" in text and "remote-seat" in text and "test_failed" in text, text
        launcher = bins / f"pmux-activity-monitor{suffix}"
        result = subprocess.run([str(launcher),"--socket",str(endpoint),"--host-cmd","remote-tail",json.dumps(tail_argv),"--snapshot","--size","100x24"],env=env,capture_output=True,text=True, encoding="utf-8",timeout=45)
        assert result.returncode == 0 and "remote-seat" in result.stdout, (result.stdout,result.stderr)
        result = subprocess.run([str(launcher),"--socket",str(endpoint),"--host",f"other-socket={endpoint}","--snapshot"],env=env,capture_output=True,text=True, encoding="utf-8",timeout=45)
        assert result.returncode == 0 and "other-socket" in result.stdout, (result.stdout,result.stderr)
        result = subprocess.run([str(launcher),"--socket",str(endpoint),"--seats"],env=env,capture_output=True,text=True, encoding="utf-8",timeout=45)
        assert result.returncode == 0, result.stderr
        local_seats = json.loads(result.stdout)
        assert local_seats["retained_history_only"] is False, local_seats
        assert [seat["seat"] for seat in local_seats["seats"]] == list(expected_seats), local_seats
        arguments = [json.loads(line) for line in query_log.read_text().splitlines()]
        assert arguments and all(args == ["activity","poll","--limit","256","--host-label","remote-query"] or args == ["activity","poll","--limit","256","--host-label","remote-query","--cursor","abc1:256"] or args == ["activity","poll","--limit","256","--host-label","remote-query","--cursor","abc1:300"] for args in arguments), arguments
        cli("endpoint","remove","remote-tail")
        assert "activity.read:remote-tail" not in cli("inspect",connector)["state"]["grants"]
        wait_gone(int(pid_file.read_text()))
        cli("endpoint","remove","remote-query")
        cli("endpoint","remove","other-socket")
        return tail_argv, pid_file

    def wait_gone(pid):
        def alive():
            if os.name == "nt":
                import ctypes
                from ctypes import wintypes
                kernel = ctypes.WinDLL("kernel32",use_last_error=True)
                kernel.OpenProcess.argtypes = [wintypes.DWORD,wintypes.BOOL,wintypes.DWORD]
                kernel.OpenProcess.restype = wintypes.HANDLE
                handle = kernel.OpenProcess(0x1000,False,pid)
                if not handle: return False
                code = wintypes.DWORD()
                kernel.GetExitCodeProcess.argtypes = [wintypes.HANDLE,ctypes.POINTER(wintypes.DWORD)]
                kernel.CloseHandle.argtypes = [wintypes.HANDLE]
                active = kernel.GetExitCodeProcess(handle,ctypes.byref(code)) and code.value == 259
                kernel.CloseHandle(handle)
                return active
            try: os.kill(pid,0); return True
            except ProcessLookupError: return False
        deadline = time.monotonic()+5
        while alive() and time.monotonic() < deadline: time.sleep(0.05)
        assert not alive(), f"owned endpoint helper {pid} survived cancellation"

    def endpoint_pressure():
        labels = [f"source-{index:02}" for index in range(31)]
        for index in range(512):
            event = {"schema_version":1,"seat":"quota-seat","run_id":"run-quota","event_id":f"quota-{index}","source":"hooks","kind":"waiting"}
            assert connection.request("publish_activity",event=event)["status"] == "ok"
        for label in labels:
            cli("endpoint","add",label,"--socket",str(endpoint))
        grants = ["--allow","activity.read:local"]
        for label in labels:
            grants.extend(["--allow",f"activity.read:{label}"])
        cli("enable",monitor,*grants)
        text = cli("run",monitor,"--snapshot","--cols","100","--rows","60",text=True)
        assert "32 waiting" in text and "quota-seat" in text, text
        for label in labels:
            cli("endpoint","remove",label)

    def legacy_import():
        marker = scratch / "unexpected-helper-start"
        hosts = scratch / "legacy-hosts.toml"
        long_label = "c" * 64
        query = [sys.executable,"-c",f"from pathlib import Path; Path({str(marker)!r}).touch()"]
        hosts.write_text('min_interval_ms = 1000\n[[host]]\nlabel = "local"\nsocket = "default"\n'
            + f'[[host]]\nlabel = "{long_label}"\ncommand = {json.dumps(query)}\n')
        arguments = ["--host",f"legacy-socket={endpoint}","--host-cmd","a-24-character-host-label",json.dumps(query),"--activity-hosts",str(hosts)]
        journal = saved_journal()
        before = journal.read_bytes()
        preview = cli("endpoint","import",*arguments)
        assert preview["applied"] is False and len(preview["proposed_endpoints"]) == 3
        assert journal.read_bytes() == before and not marker.exists()
        imported = cli("endpoint","import",*arguments,"--apply")["endpoints"]
        assert [item["source"]["transport"] for item in imported] == ["socket","command_tail","command_query"]
        assert cli("endpoint","import",*arguments,"--apply")["endpoints"] == imported
        assert not marker.exists()
        assert cli("inspect",monitor)["state"]["grants"] == ["activity.read:local"]
        before = journal.read_bytes()
        cli("endpoint","import","--apply","--host",f"must-not-appear={endpoint}","--host","legacy-socket=/tmp/conflicting.sock",succeeds=False)
        assert journal.read_bytes() == before
        assert all(item["label"] != "must-not-appear" for item in cli("endpoint","list")["endpoints"])
        for item in imported:
            cli("endpoint","remove",item["label"])
        # Count alone cannot bound the durable retry cache. Several successful
        # imports must remain possible when each cached reply is substantial.
        large_argv = json.dumps(["not-executed", *(["x" * 3500] * 3)])
        large = [f'[[host]]\nlabel = "large-{index}"\ncommand = {large_argv}\n' for index in range(20)]
        hosts.write_text("".join(large))
        imported = cli("endpoint","import","--activity-hosts",str(hosts),"--apply")["endpoints"]
        for _ in range(6):
            assert cli("endpoint","import","--activity-hosts",str(hosts),"--apply")["endpoints"] == imported
            assert journal.stat().st_size <= 1024 * 1024
        for item in imported:
            cli("endpoint","remove",item["label"])

    def view_worker_recovery():
        # Only the newly opened view worker belongs to this drive.
        assert connection.plugin("startup_reconciliation")["status"] == "ok"
        before = set(workers())
        opened = connection.plugin("open_view", id=monitor, contribution="main",
                                   viewport={"columns": 100, "rows": 24, "pixels": None})
        handle = opened["response"]["reply"]["handle"]

        def tick():
            return connection.plugin("view_event", handle=handle,
                                     event={"Tick": {"wall_ms": 1000, "monotonic_ms": 0}})

        def stop_this_worker():
            (pid,) = set(workers()) - before
            os.kill(pid, signal.SIGTERM)
            return pid

        first = stop_this_worker()
        assert tick()["response"]["reply"]["result"] == "idle"
        redrawn = tick()["response"]["reply"]
        assert redrawn["result"] == "frame" and redrawn["handle"] == handle
        second = stop_this_worker()
        assert first != second
        stopped = tick()
        assert stopped["status"] == "error" and "worker stopped" in stopped["error"]["message"], stopped
        assert not (set(workers()) - before)

    def monitor_frame_proof(style=None):
        text = cli("run", monitor, "main", "--snapshot", "--cols", "100", "--rows", "24", text=True)
        assert "fixture-seat" in text and "test_failed" in text
        probe_binary = frame_probe or bins / f"examples/plugin_frame_probe{suffix}"
        probe_args = [str(probe_binary), str(endpoint)]
        if style is not None:
            probe_args.append(style)
        probe = subprocess.run(probe_args, env=env, capture_output=True, text=True, encoding="utf-8", timeout=45)
        assert probe.returncode == 0, probe.stderr
        frame = json.loads(probe.stdout)
        assert frame["cells"] == 2400 and "fixture-seat" in frame["text"]
        # The 12-column seat name leaves a 53-cell lane at 8 pixels per cell.
        # Monitor 1.3.4 adds a source column ("local" and a gap), leaving 46
        # cells. The official pin still carries 1.3.3, so both are accepted
        # until the pin moves; then only the 46-cell lane remains.
        lanes = [[{"width":cells * 8,"height":16,"bytes":cells * 8 * 16 * 4}] * 2 for cells in (53, 46)]
        assert frame["rasters"] in lanes, frame["rasters"]
        assert frame["failure_pixels"] > 0
        return frame

    def graph_style_proof():
        cli("install", monitor)
        cli("enable", monitor, "--allow", "activity.read:local")
        feed(True)
        event = {"schema_version": 1, "seat": "fixture-seat", "run_id": "graph-proof",
                 "event_id": "graph-failed", "source": "hooks", "kind": "test_failed"}
        assert connection.request("publish_activity", event=event)["status"] == "ok"
        launcher = bins / f"pmux-activity-monitor{suffix}"
        records = []

        def snapshot(name, style=None, configured=None, term="xterm-256color", succeeds=True):
            setting(True)
            if configured is not None:
                with config.open("a") as output:
                    output.write(f'activity_graph_style = "{configured}"\n')
            arguments = ["--socket", str(endpoint), "--snapshot", "--size", "100x24", "--no-pixels"]
            if style is not None:
                arguments.extend(["--graph-style", style])
            result = subprocess.run([str(launcher), *arguments], env={**env, "TERM": term},
                                    capture_output=True, text=True, encoding="utf-8", timeout=45)
            records.append({"case": name, "argv": [argument.replace(str(runtime), "<runtime>") for argument in arguments],
                            "term": term, "exit_code": result.returncode,
                            "stdout": result.stdout, "stderr": result.stderr.replace(str(runtime), "<runtime>")})
            assert (result.returncode == 0) == succeeds, result.stderr
            if not succeeds:
                assert "unknown variant" in result.stderr, result.stderr
                return
            assert "fixture-seat" in result.stdout and "test_failed" in result.stdout, result.stdout
            (scratch / f"graph-{name}.txt").write_text(result.stdout, encoding="utf-8")
            return result.stdout

        def has_braille(text):
            return any("\u2801" <= character <= "\u28ff" for character in text)

        def has_blocks(text):
            return any("\u2581" <= character <= "\u2588" for character in text)

        try:
            assert has_braille(snapshot("default"))
            assert has_braille(snapshot("braille", style="braille"))
            assert has_braille(snapshot("unknown-terminal", term="unknown-terminal"))
            block = snapshot("block", style="block")
            assert has_blocks(block) and not has_braille(block)
            ascii_frame = snapshot("ascii", style="ascii")
            assert not has_braille(ascii_frame) and not has_blocks(ascii_frame)
            lane = next(line for line in ascii_frame.splitlines() if "fixture-seat" in line)[46:99]
            assert lane.strip() and set(lane) <= set(" ._:-=+*#"), lane
            assert has_blocks(snapshot("configured-block", configured="block"))
            assert has_braille(snapshot("override", style="braille", configured="block"))
            fallback = snapshot("fallback", configured="braille", term="dumb")
            assert not has_braille(fallback) and not has_blocks(fallback)
            assert next(line for line in fallback.splitlines() if "fixture-seat" in line)[46:99].strip()
            snapshot("invalid-config", configured="invalid", succeeds=False)
            setting(True)
            pixels = {style: monitor_frame_proof(style) for style in ("braille", "block", "ascii")}
            (scratch / "graph-pixel-styles.json").write_text(json.dumps(pixels, indent=2) + "\n")
            assert daemon.poll() is None and daemon.pid == pid
            (scratch / "graph-styles-result.json").write_text(json.dumps({
                "status": "PASS", "cases": [record["case"] for record in records],
                "pixels": "typed RGBA lanes retained", "daemon": "preserved",
                "scope": "real contained component and launcher; text frames, not desktop screenshots",
            }, indent=2) + "\n")
            print("PASS default braille, all graph styles, config/CLI precedence, known-ASCII fallback and unchanged pixel uploads", flush=True)
        finally:
            (scratch / "graph-styles-commands.json").write_text(json.dumps(records, indent=2) + "\n")

    try:
        setting(False)
        daemon, connection = start()
        pid = daemon.pid
        baseline = connection.request("snapshot")["response"]["snapshot"]["sessions"]
        monitor = "org.moonbase.activity-monitor"
        if feature == "graph-styles":
            graph_style_proof()
            return
        if feature == "restart-migration":
            restart_migration()
            return
        if feature == "production":
            assert expected_catalog is not None
            assert {entry["id"] for entry in expected_catalog} == {monitor, "org.moonbase.activity-connector"}
            assert sorted(cli("discover")["packages"], key=lambda entry: (entry["id"],entry["version"])) == sorted(expected_catalog, key=lambda entry: (entry["id"],entry["version"]))
            launcher = bins / f"pmux-activity-monitor{suffix}"
            # Only the newest version of each plug-in runs on this core; older packages
            # built for an earlier plug-in API stay listed as retained versions.
            newest = {}
            for entry in expected_catalog:
                version = tuple(int(part) for part in entry["version"].split("."))
                if entry["id"] not in newest or version > newest[entry["id"]][0]:
                    newest[entry["id"]] = (version, entry)
            current = [entry for _, entry in newest.values()]

            def enabled_states():
                return {state["id"]: state for state in cli("list")["states"] if state["enabled"]}

            # A fresh daemon installs and enables both official plug-ins, local access only.
            deadline = time.monotonic() + 60
            while len(enabled_states()) < len(current):
                assert time.monotonic() < deadline, (cli("list"), (scratch / "daemon.log").read_text(errors="replace")[-4000:].replace(str(runtime), "<runtime>").replace(str(scratch), "<proof>"))
                time.sleep(0.25)
            seeded = enabled_states()
            for entry in current:
                state = seeded[entry["id"]]
                expected_grants = (
                    ["activity.manage:local", "activity.read:local"]
                    if entry["id"] == monitor
                    else ["activity.read:local"]
                )
                assert state["grants"] == expected_grants, state
                assert state["selected"]["version"] == entry["version"] and state["selected"]["digest"] == entry["sha256"], state
            # A shortened private archive is restored before the next catalog read.
            selected = seeded[monitor]["selected"]
            archive = runtime / "data/prismattyc/plugins/objects" / selected["digest"] / "package.pmux-plugin"
            with archive.open("r+b") as damaged:
                damaged.truncate(8)
            cli("list")
            assert hashlib.sha256(archive.read_bytes()).hexdigest() == selected["digest"]
            assert "plug-in package is damaged, reinstalling from the bundled copy" in (scratch / "daemon.log").read_text(errors="replace")
            if os.name != "nt":
                view_worker_recovery()
            feed(True)
            for arguments in (["--snapshot"], ["--seats"]):
                result = subprocess.run([str(launcher), "--socket", str(endpoint), *arguments], env=env, capture_output=True, text=True, encoding="utf-8", timeout=45)
                assert result.returncode == 0, (arguments, result.stderr)
            assert json.loads(result.stdout)["retained_history_only"] is False
            feed(False)
            # A user's disable is kept across a restart; seeding never reverses it.
            for entry in current:
                cli("disable", entry["id"])
            stop(daemon)
            daemon, connection = start()
            pid = daemon.pid
            # Let the restarted daemon's first pane settle (title, child) first.
            time.sleep(3)
            baseline = connection.request("snapshot")["response"]["snapshot"]["sessions"]
            assert enabled_states() == {}, cli("list")
            assert all(not state["grants"] for state in cli("list")["states"]), cli("list")
            for entry in current:
                assert any(package["id"] == entry["id"] for package in cli("list")["installed"])

            def onboarding(arguments, plugin, installed):
                result = subprocess.run([str(launcher), "--socket", str(endpoint), *arguments], env=env, capture_output=True, text=True, encoding="utf-8", timeout=10)
                assert result.returncode != 0
                assert plugin in result.stderr, result.stderr
                assert (f"pmux plugin install {plugin}" in result.stderr) == (not installed), result.stderr
                grants = "--allow activity.manage:local --allow activity.read:local" if plugin == monitor else "--allow activity.read:local"
                assert f"pmux plugin enable {plugin} {grants}" in result.stderr, result.stderr
                assert ("installed but not enabled" if installed else "not installed") in result.stderr, result.stderr

            feed(True)
            for arguments in ([], ["--snapshot"], ["--json"], ["--seats"], ["--recent", "fixture-seat"], ["--tail"]):
                plugin = monitor if arguments in ([], ["--snapshot"]) else "org.moonbase.activity-connector"
                onboarding(arguments, plugin, True)
            assert enabled_states() == {}, "Collection does not re-enable a disabled plug-in"
            feed(False)
            # Packages built for an older plug-in API stay listed but cannot be
            # installed. Retained packages that still match this core's API can.
            for entry in expected_catalog:
                if entry not in current:
                    result = subprocess.run([str(pmux), "--socket", str(endpoint), "plugin", "install", entry["id"], "--version", entry["version"]], env=env, capture_output=True, text=True, encoding="utf-8", timeout=45)
                    if result.returncode != 0:
                        assert "incompatible plug-in API" in result.stderr, result.stderr
                    else:
                        assert json.loads(result.stdout)["package"]["digest"] == entry["sha256"], result.stdout
            for entry in current:
                package = cli("install",entry["id"],"--version",entry["version"])["package"]
                assert package["digest"] == entry["sha256"]
            connector = "org.moonbase.activity-connector"
            onboarding(["--seats"], connector, True)
            cli("run",monitor,"--snapshot",succeeds=False)
            cli("invoke",connector,"seats",succeeds=False)
            assert connection.plugin("exports",allowlist=[connector])["response"]["reply"]["tools"] == []
            for entry in current:
                cli("enable",entry["id"],"--version",entry["version"],"--allow","activity.read:local")
            epoch = feed(True)
            event = {"schema_version":1,"seat":"fixture-seat","run_id":"artifact-proof","event_id":"failed-test","source":"hooks","kind":"test_failed"}
            assert connection.request("publish_activity",event=event)["status"] == "ok"
            monitor_frame_proof()
            reply = cli("invoke",connector,"seats")
            assert not reply["is_error"] and json.loads(reply["json"])["seats"][0]["seat"] == "fixture-seat"
            mcp_proof(["--activity-only"],True,["fixture-seat"])
            mcp_proof(["--activity-only","--supervise"],True,["fixture-seat"])
            mcp_http_proof(["fixture-seat"])
            exports = connection.plugin("exports",allowlist=[connector])["response"]["reply"]["tools"]
            assert len(exports) == 5
            cli("disable",connector)
            assert connection.plugin("exports",allowlist=[connector])["response"]["reply"]["tools"] == []
            assert connection.plugin("call_export",handle=exports[0]["handle"],arguments="{}")["status"] == "error"
            cli("enable",connector,"--version",next(entry["version"] for entry in current if entry["id"] == connector),"--allow","activity.read:local")
            feed(False)
            reply = cli("invoke",connector,"poll")
            assert reply["is_error"] and json.loads(reply["json"])["error"]["code"] == "feed_disabled"
            assert feed(True) != epoch and daemon.pid == pid
            reply = cli("invoke",connector,"poll")
            assert not reply["is_error"] and json.loads(reply["json"])["page"]["records"] == []
            assert connection.request("publish_activity",event={**event,"event_id":"after-reenable"})["status"] == "ok"
            sessions = connection.request("snapshot")["response"]["snapshot"]["sessions"]
            assert sessions == baseline, {"baseline": baseline, "now": sessions}
            terminal_view()
            stop(daemon)
            assert sorted(cli("discover")["packages"],key=lambda entry: (entry["id"],entry["version"])) == sorted(expected_catalog,key=lambda entry: (entry["id"],entry["version"]))
            saved = cli("list")
            installed = {(package["id"], package["version"]): package for package in saved["installed"]}
            for entry in current:
                package = installed[(entry["id"], entry["version"])]
                assert package["digest"] == entry["sha256"], (entry, package)
            catalog = {(entry["id"], entry["version"]): entry for entry in expected_catalog}
            for key, package in installed.items():
                entry = catalog[key]
                assert package["digest"] == entry["sha256"], package
            assert {state["id"] for state in saved["states"]} == {monitor, "org.moonbase.activity-connector"}
            assert all(state["enabled"] and state["observed"] == "daemon_unavailable" for state in saved["states"])
            print("PASS exact production catalog/archive digests; fresh daemon grants local read and stopped-session cleanup to the monitor and read-only access to the connector; the launcher needs no setup; a disable survives restart; reinstall is idempotent; real monitor cells/RGBA; connector/direct+supervised MCP; live terminal and hot feed without daemon restart; offline verified metadata; guests were not rebuilt")
            return
        if feature != "all":
            feed(True)
            cli("install",monitor)
            cli("enable",monitor,"--allow","activity.read:local")
            if feature == "discovery":
                discovery_proof()
            elif feature == "seat-states":
                seat_states_proof()
            elif feature == "remote-query":
                connector = "org.moonbase.activity-connector"
                cli("install", connector)
                remote_proof(query_only=True)
            elif feature == "activity-bench":
                activity_bench()
            elif feature == "endpoint-pressure":
                endpoint_pressure()
                print("PASS32 endpoints with512 retained events each")
            else:
                legacy_import()
                print("PASS atomic legacy import, stable identities, byte-bounded retry cache, and no helper launch")
            return
        assert len(cli("discover")["packages"]) == 4
        assert cli("list")["installed"] == []
        cli("invoke", PLUGIN, "poll", succeeds=False)
        installed = cli("install", PLUGIN, "--version", "1.0.0")["package"]
        assert installed["version"] == "1.0.0"
        cli("invoke", PLUGIN, "poll", succeeds=False)
        cli("enable", PLUGIN, "--version", "1.0.0", "--allow", "activity.read:local")
        assert tool("poll") == {"error": "feed-disabled"}
        assert tool("counter") == {"counter": 1}
        first_epoch = feed(True)
        event = {"schema_version": 1, "seat": "fixture-seat", "run_id": "run-1", "event_id": "event-1", "source": "hooks", "kind": "waiting"}
        assert connection.request("publish_activity", event=event)["status"] == "ok"
        assert tool("poll") == {"epoch": first_epoch, "sequence": 1, "seat": "fixture-seat"}
        feed(False)
        assert tool("poll") == {"error": "feed-disabled"}
        second_epoch = feed(True)
        assert first_epoch != second_epoch
        assert tool("poll") == {"epoch": second_epoch, "sequence": 0, "seat": None}
        assert tool("counter") == {"counter": 2}
        assert cli("run", PLUGIN, "main", "--snapshot", "--cols", "3", "--rows", "1", text=True) == "F  \n"
        monitor = "org.moonbase.activity-monitor"
        cli("install", monitor)
        cli("enable", monitor, "--allow", "activity.read:local")
        failed = {**event, "event_id": "event-2", "kind": "test_failed"}
        assert connection.request("publish_activity", event=failed)["status"] == "ok"
        monitor_frame_proof()
        assert connection.plugin("exports", allowlist=[])["response"]["reply"]["tools"] == []
        connector = "org.moonbase.activity-connector"
        cli("install", connector)
        cli("enable", connector, "--allow", "activity.read:local")
        connector_exports = connection.plugin("exports", allowlist=[connector])["response"]["reply"]["tools"]
        connector_names = sorted(export["name"] for export in connector_exports)
        assert connector_names == ["pmux_activity_hosts", "pmux_activity_poll", "pmux_activity_recent", "pmux_activity_seats", "pmux_activity_wait"], connector_names

        def query(name, arguments=None):
            handle = next(export["handle"] for export in connector_exports if export["name"] == f"pmux_activity_{name}")
            response = connection.plugin("call_export", handle=handle, arguments=json.dumps(arguments or {}))
            assert response["status"] == "ok", response
            reply = response["response"]["reply"]
            return json.loads(reply["json"]), reply["is_error"]

        assert query("hosts") == ({"schema_version":1,"min_interval_ms":1000,"hosts":[{"label":"local","endpoint":"local"}]}, False)
        summary, is_error = query("seats")
        assert not is_error and summary["seats"][0]["seat"] == "fixture-seat"
        assert summary["seats"][0]["last_kind"] == "test_failed"
        limited, is_error = query("poll")
        assert is_error and limited["error"]["code"] == "rate_limited" and limited["error"]["retry_after_ms"] == 1000
        time.sleep(1.01)
        recent, is_error = query("recent", {"seat":"fixture-seat","limit":1})
        assert not is_error and recent["records"][0]["event"]["kind"] == "test_failed"
        time.sleep(1.01)
        filtered, is_error = query("poll", {"seat":"other-seat"})
        assert not is_error and filtered["page"]["records"] == []
        assert filtered["next_cursor"] == f"{second_epoch}:1"
        feed(False)
        time.sleep(1.01)
        disabled, is_error = query("poll")
        assert is_error and disabled["error"]["code"] == "feed_disabled"
        feed(True)
        mcp_proof(["--activity-only"], True)
        mcp_proof(["--activity-only","--supervise"], True)
        mcp_http_proof()
        mcp_proof(["--as","fixture-agent"], False)
        for arguments in [["--activity-only"],["--activity-only","--supervise"]]:
            mcp_rejects_unterminated_input(bins / f"pmux-mcp{suffix}",arguments,env,scratch / "mcp-oversize.log")
        exports = connection.plugin("exports", allowlist=[PLUGIN])["response"]["reply"]["tools"]
        assert sorted(export["name"] for export in exports) == ["fixture_counter", "fixture_grow", "fixture_loop", "fixture_poll"]
        handle = next(export["handle"] for export in exports if export["name"] == "fixture_counter")
        forged = Connection(endpoint)
        connections.append(forged)
        assert forged.plugin("call_export", handle=handle, arguments="{}")["status"] == "error"
        cli("invoke", PLUGIN, "counter", '{"undeclared":true}', succeeds=False)
        assert tool("counter") == {"counter": 3}
        cli("install", PLUGIN, "--version", "1.0.1")
        cli("enable", PLUGIN, "--version", "1.0.1", "--allow", "activity.read:local", succeeds=False)
        assert cli("inspect", PLUGIN)["state"]["selected"]["version"] == "1.0.0"
        candidate = cli("inspect", PLUGIN, "--version", "1.0.1")
        assert candidate["manifest"]["version"] == "1.0.1" and candidate["state"]["selected"]["version"] == "1.0.0"
        assert tool("counter") == {"counter": 4}
        cli("enable", PLUGIN, "--allow", "activity.read:local")
        assert cli("inspect", PLUGIN)["state"]["selected"]["version"] == "1.0.0"
        assert tool("counter") == {"counter": 5}
        # One-step update: 1.0.1 installs but refuses readiness, so the update
        # reports the failure and leaves the running version alone.
        if catalog_requests is None:
            print("SKIP one-step update: Windows has no offline catalog stand-in", flush=True)
        else:
            outcome = next(item for item in cli("update", PLUGIN) if item["id"] == PLUGIN)
            assert outcome["from"] == "1.0.0" and outcome["to"] == "1.0.1", outcome
            assert outcome["result"] == {"status": "failed", "detail": "plug-in worker failed: component did not confirm its negotiated API"}, outcome
            assert cli("inspect", PLUGIN)["state"]["selected"]["version"] == "1.0.0"
            requested = catalog_requests.read_text().splitlines()
            assert len(requested) == 2 and requested[0].startswith("https://api.github.com/") and requested[1].endswith("/pmux-plugins.json"), requested
        assert "valid scopes: activity.read:local, activity.manage:local" in cli("enable", PLUGIN, "--allow", "activity.read:nowhere", succeeds=False)
        assert daemon.poll() is None and daemon.pid == pid
        assert connection.request("snapshot")["response"]["snapshot"]["sessions"] == baseline
        tail_argv, tail_pid = remote_proof()
        legacy_import()
        endpoint_pressure()
        assert connection.request("publish_activity", event={**event,"event_id":"before-live-view"})["status"] == "ok"
        terminal_view()
        assert daemon.poll() is None and daemon.pid == pid
        cli("disable", PLUGIN)
        assert connection.plugin("call_export", handle=handle, arguments="{}")["status"] == "error"
        cli("invoke", PLUGIN, "counter", succeeds=False)
        cli("endpoint","add","crash-tail","--command-tail",json.dumps(tail_argv))
        cli("enable",connector,"--allow","activity.read:local","--allow","activity.read:crash-tail")
        prior_tail = tail_pid.read_text()
        cli("invoke",connector,"hosts")
        deadline = time.monotonic()+5
        while tail_pid.read_text() == prior_tail and time.monotonic() < deadline: time.sleep(0.05)
        assert tail_pid.read_text() != prior_tail
        crash_pid = int(tail_pid.read_text())
        for item in connections:
            item.close()
        connections.clear()
        daemon.kill()
        daemon.wait(timeout=10)
        wait_gone(crash_pid)
        journal = saved_journal()
        before = journal.read_bytes()
        offline = cli("list")
        assert next(state for state in offline["states"] if state["id"] == connector)["observed"] == "daemon_unavailable"
        assert len(cli("discover")["packages"]) == 4
        assert cli("inspect", PLUGIN, "--version", "1.0.1")["manifest"]["version"] == "1.0.1"
        assert any(endpoint["label"] == "crash-tail" for endpoint in cli("endpoint", "list")["endpoints"])
        cli("disable", connector, succeeds=False)
        cli("install", monitor, succeeds=False)
        assert journal.read_bytes() == before
        daemon, connection = start()
        assert not cli("inspect", PLUGIN)["state"]["enabled"]
        cli("invoke", PLUGIN, "counter", succeeds=False)
        print("PASS install stays disabled; explicit grants; actual Wasm monitor cells/RGBA and connector queries; live terminal input/resize/restore and hot feed epochs; direct/supervised identity-free MCP and default-empty exports; connection-bound handles; schema rejection; failed readiness preserves selection; remote300-event catch-up/socket/tail and thin launcher; endpoint removal and parent-death helper cleanup; exact-version and read-only offline inspection; atomic legacy endpoint import without grants/helper launch;32-endpoint512-event catch-up; durable disable after restart")
    finally:
        for item in connections:
            item.close()
        if daemon is not None and daemon.poll() is None:
            stop(daemon)
        log.close()
        shutil.rmtree(runtime)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, help="retain proof artifacts in a new directory")
    parser.add_argument("--target-dir", type=Path, default=REPO / "target/plugin-proof")
    sources = parser.add_mutually_exclusive_group()
    sources.add_argument("--bundle", type=Path, help="reuse a verified production artifact without compiling guests")
    sources.add_argument("--fixture-bundle", type=Path, help="reuse exact private fixture archives for graph-style proof on another OS; not production provenance")
    parser.add_argument("--bins", type=Path, help="drive existing packaged production executables after verifying their physical bundle identities; build nothing")
    parser.add_argument("--frame-probe", type=Path, help="separately built native plugin_frame_probe helper, required with --bins")
    parser.add_argument("--toolchain", default="1.90.0")
    parser.add_argument("--release", action="store_true", dest="release", default=True, help="exercise optimized native binaries as shipped (default)")
    parser.add_argument("--debug", action="store_false", dest="release", help="use slower debug native binaries for local diagnostics")
    parser.add_argument("--feature", choices=["all","activity-bench","endpoint-pressure","legacy-import","production","discovery","seat-states","remote-query","graph-styles","restart-migration"], default="all")
    args = parser.parse_args()
    # A killed run (timeout, cancel, closed terminal) still runs the finally
    # blocks that stop each isolated daemon.
    def interrupted(signum, _frame):
        raise SystemExit(128 + signum)
    for name in ("SIGTERM", "SIGHUP", "SIGBREAK"):
        if hasattr(signal, name):
            signal.signal(getattr(signal, name), interrupted)
    if bool(args.bundle) != (args.feature in ("production", "remote-query", "restart-migration")):
        parser.error("--bundle is required with --feature production, remote-query, or restart-migration")
    if args.fixture_bundle and args.feature != "graph-styles":
        parser.error("--fixture-bundle applies only to --feature graph-styles")
    if args.bins and (args.feature != "production" or not args.frame_probe):
        parser.error("--bins requires --bundle, --feature production, and --frame-probe")
    if args.frame_probe and not args.bins:
        parser.error("--frame-probe requires --bins")
    if args.out:
        args.out = args.out.resolve()
        args.out.mkdir(parents=True, exist_ok=False)
    with (nullcontext(str(args.out)) if args.out else tempfile.TemporaryDirectory(prefix="pmux-plugin-build-")) as work:
        scratch = Path(work)
        if args.bins:
            sys.path.insert(0, str(REPO / "scripts/release"))
            from plugin_bundle_provenance import verify_binaries
            bins = args.bins.resolve()
            identity = verify_binaries(bins, args.bundle)["identity"]
            print("PASS existing packaged consumers match source and bundle: " + json.dumps(identity), flush=True)
        else:
            bins = build(args, scratch)
        expected = json.loads((args.bundle / "pmux-plugins.json").read_bytes())["packages"] if args.bundle else None
        exercise(bins, scratch, args.feature, expected, args.frame_probe.resolve() if args.frame_probe else None)


if __name__ == "__main__":
    main()
