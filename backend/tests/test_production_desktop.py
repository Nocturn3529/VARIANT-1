"""Exercise the optional launch check without opening a window."""

import json
from types import SimpleNamespace

import psutil
import pytest

from tests.production_desktop import connected, environment, matches, record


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
