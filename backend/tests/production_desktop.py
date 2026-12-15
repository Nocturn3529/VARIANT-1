"""Check a relocated production desktop and its own service without sending user input."""

from hashlib import file_digest
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import time

import httpx
import psutil


def environment(home, profile):
    env = {key: os.environ[key] for key in (
        "SYSTEMROOT", "WINDIR", "LANG", "LC_ALL", "DISPLAY", "WAYLAND_DISPLAY",
        "XAUTHORITY", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
    ) if key in os.environ}
    if sys.platform == "linux" and env.get("DISPLAY") and "XAUTHORITY" not in env:
        authority = Path.home() / ".Xauthority"
        if authority.is_file():
            env["XAUTHORITY"] = str(authority)
    for key in ("HOME", "CFFIXED_USER_HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA",
                "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME",
                "TEMP", "TMP", "TMPDIR"):
        env[key] = str(home)
    env["VARIANT1_NATIVE_DATA_DIR"] = str(profile)
    return env


def record(path, ui_pid, version):
    info = path.lstat()
    assert stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_size <= 65536
    value = json.loads(path.read_bytes())
    assert value["host_runtime"] == "rust" and value["version"] == version
    assert type(value["ui_pid"]) is int and value["ui_pid"] == ui_pid
    assert type(value["pid"]) is int and value["pid"] > 1 and value["pid"] != ui_pid
    assert type(value["port"]) is int and 0 < value["port"] <= 65535
    assert type(value["process_started_at"]) in (int, float) and value["process_started_at"] > 0
    assert isinstance(value["instance_id"], str) and 1 <= len(value["instance_id"]) <= 128
    assert re.fullmatch("[a-f0-9]{48}", value["token"])
    return value


def matches(health, value, trial):
    assert health["instance_id"] == value["instance_id"] and health["version"] == value["version"]
    assert health["status"] == "ok" and health["ready"] is True
    assert health["host_runtime"] == "rust" and health["service_runtime"] == "native"
    assert health["sessions"]["ready"] is True and not health["startup_failures"]
    work = health["work"]
    if trial:
        assert work["trial_profile"] is True
        assert work["scheduler_running"] is False and work["ready"] is False
    else:
        assert work.get("trial_profile", False) is False
        assert work["scheduler_running"] is True and work["ready"] is True


def connected(owner, port):
    return any(
        row.status == psutil.CONN_ESTABLISHED and row.raddr and row.raddr.ip == "127.0.0.1"
        and row.raddr.port == port for row in owner.net_connections(kind="tcp4")
    )


def ready(ui, port_file, binary, version, trial):
    owner = psutil.Process(ui.pid)
    deadline = time.monotonic() + 60
    while not port_file.exists():
        assert ui.poll() is None, "production desktop exited before publishing a host"
        assert time.monotonic() < deadline, "host did not publish a connection record"
        time.sleep(.1)
    data = record(port_file, ui.pid, version)
    host = psutil.Process(data["pid"])
    assert host.ppid() == ui.pid and Path(host.exe()).samefile(binary)
    assert host.create_time() == data["process_started_at"]
    url = f"http://127.0.0.1:{data['port']}/health"
    with httpx.Client(trust_env=False, timeout=1) as client:
        while time.monotonic() < deadline:
            assert ui.poll() is None and host.is_running(), "desktop or host exited during startup"
            if connected(owner, data["port"]):
                try:
                    response = client.get(url)
                except httpx.TransportError:
                    time.sleep(.1)
                    continue
                assert response.status_code == 200
                matches(response.json(), data, trial)
                time.sleep(.3)
                if connected(owner, data["port"]):
                    assert record(port_file, ui.pid, version) == data
                    assert not host.children()
                    return host, data
            time.sleep(.1)
    raise AssertionError("desktop did not connect to its ready host")


def check_second_launch(home, profile, launcher, ui, host, data, version, trial):
    owner = psutil.Process(ui.pid)
    for same_mode in (True, False):
        args = [launcher]
        if trial == same_mode:
            args.extend(["--trial-profile", profile])
        result = subprocess.run(args, cwd=home, env=environment(home, profile),
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                stderr=subprocess.PIPE, timeout=12)
        if same_mode:
            assert result.returncode == 0, "the existing desktop did not acknowledge the second invocation"
        else:
            assert result.returncode == 1 and b"This profile is open in another mode" in result.stderr
        assert ui.poll() is None and host.is_running()
        assert owner.children() == [host] and host.ppid() == ui.pid
        assert record(profile / "backend.json", ui.pid, version) == data
        assert connected(owner, data["port"])


def run(home, profile, launcher, host_path, version, trial, abrupt, second_launch=False):
    port_file = profile / "backend.json"
    assert not os.path.lexists(port_file)
    args = [launcher, "--trial-profile", profile] if trial else [launcher]
    ui = subprocess.Popen(args, cwd=home, env=environment(home, profile),
                          stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        host, data = ready(ui, port_file, host_path, version, trial)
        assert ui.poll() is None
        if second_launch:
            check_second_launch(home, profile, launcher, ui, host, data, version, trial)
        if abrupt:
            ui.kill()
            status = ui.wait(timeout=15)
            assert status != 0 if os.name == "nt" else status == -signal.SIGKILL
        else:
            ui.send_signal(signal.SIGINT)
            assert ui.wait(timeout=20) == 0
    finally:
        if ui.poll() is None:
            ui.kill()
            ui.wait(timeout=10)
    deadline = time.monotonic() + 20
    while host.is_running() or os.path.lexists(port_file):
        assert time.monotonic() < deadline, "host or connection record outlived its desktop"
        time.sleep(.1)
    return data["instance_id"], data["token"]


def rehearse_desktop(home, launcher, package, stage, *, second_launch=False):
    home.mkdir(mode=0o700)
    host = package / "bin" / ("variant1-host.exe" if os.name == "nt" else "variant1-host")
    rows = []
    seen, tokens = set(), set()
    for trial in (False, True):
        mode = "trial" if trial else "regular"
        profile = home / (mode + " Ω")
        profile.mkdir(mode=0o700)
        for index in (1, 2):
            for path, key in [(launcher, "desktop_sha256"), (host, "host_sha256")]:
                with path.open("rb") as handle:
                    assert file_digest(handle, "sha256").hexdigest() == stage[key]
            abrupt = index == 1 or os.name == "nt"
            instance, token = run(home, profile, launcher, host, stage["version"], trial, abrupt, second_launch)
            assert instance not in seen and token not in tokens
            seen.add(instance)
            tokens.add(token)
            rows.append({"profile": mode, "launch": index, "exit": "abrupt" if abrupt else "quit",
                         "connected": True, "scheduler_running": not trial, "host_released": True})
            if second_launch:
                rows[-1]["second_launch"] = {"forwarded": True, "other_mode_refused": True, "same_owner": True}
    return rows
