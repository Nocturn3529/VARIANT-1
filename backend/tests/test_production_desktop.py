"""Exercise the optional launch check without opening a window."""

from contextlib import closing
import json
import os
import sqlite3
import sys
from types import SimpleNamespace

import psutil
import pytest

from tests.production_desktop import check_idle_children, connected, environment, matches, record


@pytest.mark.skipif(os.name != "nt", reason="Windows console host identity")
def test_idle_desktop_accepts_only_its_own_system_console(tmp_path, monkeypatch):
    monkeypatch.setenv("SYSTEMROOT", str(tmp_path))
    system = tmp_path / "System32/conhost.exe"
    system.parent.mkdir()
    system.touch()
    other = tmp_path / "conhost.exe"
    other.touch()
    console = SimpleNamespace(ppid=lambda: 11, exe=lambda: str(system))
    children = [console]
    host = SimpleNamespace(pid=11, children=lambda *, recursive: children)
    assert check_idle_children(host) == [console]
    for unexpected in (
        [SimpleNamespace(ppid=lambda: 11, exe=lambda: str(other))],
        [SimpleNamespace(ppid=lambda: 12, exe=lambda: str(system))],
        [console, SimpleNamespace(ppid=lambda: 11, exe=lambda: str(other))],
    ):
        children[:] = unexpected
        with pytest.raises(AssertionError):
            check_idle_children(host)


def test_desktop_launch_environment_is_fresh_and_never_inherits_host_or_credentials(tmp_path, monkeypatch):
    for key in ("VARIANT1_RUST_HOST", "VARIANT1_SECRETSTORE_KEY", "VARIANT1_UI_PID", "VARIANT1_RUST_PACKAGED",
                "VARIANT1_NATIVE_SMOKE", "VARIANT1_RUST_MODEL_CREDENTIALS", "VARIANT1_RUST_MESSAGING",
                "VARIANT1_NATIVE_DATA_DIR", "OPENAI_API_KEY", "CFFIXED_USER_HOME", "HOME", "PYTHONPATH"):
        monkeypatch.setenv(key, "do not inherit")
    profile = tmp_path / "regular Ω"
    env = environment(tmp_path, profile)
    assert "do not inherit" not in env.values()
    assert env["VARIANT1_NATIVE_DATA_DIR"] == str(profile)
    assert {key for key in env if key.startswith("VARIANT1_")} == {"VARIANT1_NATIVE_DATA_DIR"}
    assert env["HOME"] == env["CFFIXED_USER_HOME"] == env["APPDATA"] == env["TMPDIR"] == str(tmp_path)


def test_implicit_launch_preserves_a_fresh_chat_and_both_old_profiles(tmp_path, monkeypatch):
    from tests import production_desktop as desktop

    home = tmp_path.resolve() / "Home Ω"
    monkeypatch.setenv("VARIANT1_NATIVE_DATA_DIR", "inherited")
    profile = desktop.prepare_default(home)
    assert not profile.exists()
    directory, env = desktop.launch_context(home, profile, True)
    assert directory.is_dir() and directory != home and not any(directory.iterdir())
    assert not any(name.startswith("VARIANT1_") for name in env)
    assert env["HOME"] == env["LOCALAPPDATA"] == env["CFFIXED_USER_HOME"] == str(home)
    with pytest.raises(AssertionError):
        desktop.launch_context(home, tmp_path / "other", True)
    db = profile / "data/conversations/conversations.sqlite3"
    db.parent.mkdir(parents=True)
    with closing(sqlite3.connect(db)) as conn, conn:
        conn.execute("CREATE TABLE conversation_branch(branch_id TEXT,runtime_chat_id TEXT)")
        conn.execute("INSERT INTO conversation_branch VALUES('b', 'chat')")
    assert desktop.check_default(home) == ("b", "chat")
    if sys.platform == "win32":
        assert env["PROGRAMDATA"] == env["ALLUSERSPROFILE"] == str(home)
    for file in list(home.rglob("sentinel")) + [directory / "unexpected"]:
        file.write_text("changed")
        with pytest.raises(AssertionError):
            desktop.check_default(home)
        if file.name == "sentinel":
            file.write_bytes(b"previous app")


def test_desktop_check_requires_the_matching_private_record(tmp_path):
    path = tmp_path / "backend.json"
    value = dict(pid=51, ui_pid=42, process_started_at=1.01, host_runtime="rust", port=3838,
                 instance_id="test", version="example", token="f" * 48)
    path.write_text(json.dumps(value))
    assert record(path, 42, "example") == value
    for patch in [
        {"ui_pid": 43}, {"pid": 42}, {"pid": 1}, {"pid": True}, {"version": "other"}, {"port": 0},
        {"host_runtime": "python"}, {"instance_id": ""}, {"token": "secret"}, {"process_started_at": -1},
    ]:
        path.write_text(json.dumps(value | patch))
        with pytest.raises(AssertionError):
            record(path, 42, "example")


def test_desktop_requires_matching_service_and_trial_scheduler():
    value = {"instance_id": "selected", "version": "current"}
    healthy = dict(**value, host_runtime="rust", service_runtime="native", status="ok", ready=True,
                   sessions={"ready": True}, startup_failures=[])
    for trial in (False, True):
        work = {"scheduler_running": not trial, "ready": not trial, "trial_profile": trial}
        matches(healthy | {"work": work}, value, trial)
        for patch in [
            {"work": work | {"scheduler_running": trial}}, {"work": work | {"trial_profile": not trial}},
            {"work": work | {"ready": trial}}, {"host_runtime": "python"}, {"service_runtime": "adapter"},
            {"version": "other"}, {"instance_id": "other"}, {"startup_failures": ["error"]},
        ]:
            with pytest.raises(AssertionError):
                matches(healthy | {"work": work} | patch, value, trial)


def test_desktop_connection_must_be_established_on_the_recorded_loopback_port():
    remote = SimpleNamespace(ip="127.0.0.1", port=9876)
    row = SimpleNamespace(status=psutil.CONN_ESTABLISHED, raddr=remote)
    app = SimpleNamespace(net_connections=lambda kind: [row])
    assert connected(app, 9876)
    assert not connected(app, 9877)
    remote.ip = "127.0.0.2"
    assert not connected(app, 9876)
    remote.ip = "127.0.0.1"
    row.status = psutil.CONN_LISTEN
    assert not connected(app, 9876)


@pytest.mark.parametrize("trial", [False, True])
@pytest.mark.parametrize("fault", [
    "", "exit_code", "wrong_refusal", "new_ui", "extra_host", "host_exited", "record", "socket",
])
def test_second_launch_is_the_same_desktop_and_rejects_another_mode(tmp_path, monkeypatch, trial, fault):
    from tests import production_desktop as desktop

    profile = tmp_path / "profile Ω"
    launcher = tmp_path / "app"
    data = {"port": 1234}
    ui = SimpleNamespace(pid=202, poll=lambda: 0 if fault == "new_ui" else None)
    host = SimpleNamespace(ppid=lambda: ui.pid, is_running=lambda: fault != "host_exited")
    owner = SimpleNamespace(children=lambda: [host, object()] if fault == "extra_host" else [host])
    monkeypatch.setattr(desktop.psutil, "Process", lambda pid: owner if pid == ui.pid else None)
    monkeypatch.setattr(desktop, "connected", lambda p, port: p == owner and port == 1234 and fault != "socket")
    monkeypatch.setattr(desktop, "record", lambda *_: {"port": 2} if fault == "record" else data)
    calls = []

    def start(args, *, cwd, env, stdin, stdout, stderr, timeout):
        assert cwd == tmp_path and env["VARIANT1_NATIVE_DATA_DIR"] == str(profile)
        assert args[0] == launcher and timeout > 0
        calls.append(args[1:])
        if len(calls) == 1:
            return SimpleNamespace(returncode=1 if fault == "exit_code" else 0, stderr=b"")
        message = b"wrong profile" if fault == "wrong_refusal" else b"This profile is open in another mode"
        return SimpleNamespace(returncode=1, stderr=message)

    monkeypatch.setattr(desktop.subprocess, "run", start)
    values = tmp_path, profile, launcher, ui, host, data, "v", trial
    if fault:
        with pytest.raises(AssertionError):
            desktop.check_second_launch(*values)
    else:
        desktop.check_second_launch(*values)
        args = ["--trial-profile", profile]
        assert calls == ([args, []] if trial else [[], args])

@pytest.mark.parametrize("fault", [
    "", "no_window", "multiple", "other_pid", "other_thread", "hidden", "owned", "wrong_title",
    "process_replaced", "window_reused", "exited", "message_refused",
])
def test_windows_close_targets_the_same_owned_root_once(monkeypatch, fault):
    import ctypes
    from ctypes import wintypes as win
    from unittest.mock import Mock

    from tests.production_desktop import request_windows_close

    pid, thread, root = 941, 54, 0x100000020
    events = []
    api = Mock()

    def windows(tid, visit, arg):
        if tid == thread and fault != "no_window":
            visit(root, arg)
            if fault == "multiple":
                visit(root + 1, arg)
        return True

    def identity(hwnd, out):
        events.append(hwnd)
        other = fault == "other_pid" or (fault == "window_reused" and len(events) > 1)
        ctypes.cast(out, ctypes.POINTER(win.DWORD))[0] = pid + int(other)
        return thread + int(fault == "other_thread")

    def title(_hwnd, buf, _size):
        buf.value = "VARIANT-1 – detail" if fault == "wrong_title" else "VARIANT-1"
        return len(buf.value)

    monkeypatch.setattr(ctypes, "WinDLL", Mock(return_value=api), raising=False)
    monkeypatch.setattr(ctypes, "WINFUNCTYPE", ctypes.CFUNCTYPE, raising=False)
    monkeypatch.setattr(ctypes, "get_last_error", lambda: 5, raising=False)
    monkeypatch.setattr(ctypes, "WinError", OSError, raising=False)
    api.EnumThreadWindows.side_effect = windows
    api.GetWindowThreadProcessId.side_effect = identity
    api.GetWindowTextW.side_effect = title
    api.IsWindowVisible.return_value = fault != "hidden"
    api.GetWindow.return_value = 1 if fault == "owned" else None
    api.PostMessageW.return_value = fault != "message_refused"
    ui = SimpleNamespace(pid=pid, poll=lambda: 0 if fault == "exited" else None)
    owner = SimpleNamespace(
        pid=pid, is_running=Mock(side_effect=[True, fault != "process_replaced"]),
        threads=lambda: [SimpleNamespace(id=thread), SimpleNamespace(id=thread + 1)],
    )
    if fault == "message_refused":
        with pytest.raises(OSError):
            request_windows_close(ui, owner)
    elif fault:
        with pytest.raises(AssertionError):
            request_windows_close(ui, owner)
        api.PostMessageW.assert_not_called()
        if fault in ("other_pid", "other_thread"):
            api.GetWindowTextW.assert_not_called()
        return
    else:
        request_windows_close(ui, owner)
    assert events == [root, root]
    api.PostMessageW.assert_called_once_with(root, 0x0010, 0, 0)
    assert api.PostMessageW.argtypes[0] is win.HWND



def test_disposable_windows_profiles_each_require_one_clean_exit(tmp_path, monkeypatch):
    from hashlib import sha256
    from unittest.mock import Mock

    from tests import production_desktop as desktop

    root = tmp_path / "stage"
    (root / "bin").mkdir(parents=True)
    desktop_file = root / "variant1-desktop.exe"
    desktop_file.write_bytes(b"fixture")
    (root / "bin" / "variant1-host.exe").write_bytes(b"fixture")
    digest = sha256(b"fixture").hexdigest()
    stage = {"desktop_sha256": digest, "host_sha256": digest, "version": "fixture"}
    events = []

    class Window:
        def __init__(self, args, **kwargs):
            assert args[0] == desktop_file
            self.pid = 500 + len(events)
            self.code = None

        def poll(self):
            return self.code

        def kill(self):
            events.append("kill")
            self.code = 1

        def wait(self, timeout):
            assert timeout > 0 and self.code is not None
            return self.code

    def close(ui, owner):
        assert owner.pid == ui.pid and ui.poll() is None
        events.append("close")
        ui.code = 0

    def ready(ui, _record, _binary, _version, _trial):
        return SimpleNamespace(is_running=lambda: False), {"instance_id": ui.pid, "token": ui.pid}, []

    monkeypatch.setattr(desktop, "os", SimpleNamespace(name="nt", path=desktop.os.path))
    monkeypatch.setattr(desktop, "psutil", SimpleNamespace(Process=lambda pid: SimpleNamespace(pid=pid)))
    monkeypatch.setattr(desktop, "launch_context", lambda *args: (tmp_path, {}))
    monkeypatch.setattr(desktop, "subprocess", SimpleNamespace(Popen=Window, DEVNULL=-3))
    monkeypatch.setattr(desktop, "request_windows_close", close)
    monkeypatch.setattr(desktop, "ready", ready)
    monkeypatch.setattr(desktop, "check_default", Mock(return_value=("branch", "chat")))
    report = desktop.rehearse_desktop(tmp_path / "home", desktop_file, root, stage, first_launch=True)
    assert [row["exit"] for row in report] == ["abrupt", "quit"] * 3
    assert events == ["kill", "close"] * 3
