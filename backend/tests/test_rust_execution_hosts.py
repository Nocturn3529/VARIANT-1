from __future__ import annotations

from functools import cache
import os
from pathlib import Path
import sys
import threading
from types import SimpleNamespace

import psutil
import pytest

from execution_hosts import local, native
from test_kernel_runtime import kernel_stack  # noqa: F401


@pytest.fixture
def selector(monkeypatch):
    choose = cache(native.selected_library.__wrapped__)
    monkeypatch.setattr(native, "selected_library", choose)
    return choose


@pytest.mark.parametrize("name", ["", "relative", "missing", "invalid", "directory"])
def test_selector_fails_before_host_takes_ownership(tmp_path, selector, monkeypatch, name):
    from host_bootstrap import bootstrap_app_host

    invalid = tmp_path / "invalid"
    invalid.write_bytes(b"invalid library")
    setting = {"missing": tmp_path / "absent", "invalid": invalid, "directory": tmp_path}
    monkeypatch.setenv(native.SELECTOR, str(setting.get(name, name)))
    root = tmp_path / "data"
    with pytest.raises(RuntimeError, match=native.SELECTOR):
        bootstrap_app_host(data_dir=str(root))
    assert not root.exists()


@pytest.mark.parametrize("missing", ["abi", "pty_available", "spawn", "read", "write", "control", "run"])
def test_selector_requires_matching_complete_library(selector, monkeypatch, missing):
    def version():
        return 0 if missing == "abi" else 1

    lib = SimpleNamespace(variant1_execution_abi=version)
    for name in ("pty_available", "spawn", "read", "write", "control", "run"):
        if name != missing:
            setattr(lib, "variant1_execution_" + name, lambda: 0)
    monkeypatch.setattr(native.c, "CDLL", lambda path: lib)
    monkeypatch.setenv(native.SELECTOR, str(Path(__file__).resolve()))
    with pytest.raises(RuntimeError, match=native.SELECTOR):
        selector()


def test_execution_path_is_pinned_independently_of_other_switches(selector, monkeypatch):
    monkeypatch.delenv(native.SELECTOR, raising=False)
    monkeypatch.setenv("VARIANT1_RUST_HOST_SERVICES", "irrelevant")
    assert selector() is None
    monkeypatch.setenv(native.SELECTOR, "relative")
    assert selector() is None


@pytest.fixture
def rust(monkeypatch):
    if native.SELECTOR not in os.environ:
        pytest.skip("Set VARIANT1_RUST_EXECUTION_HOSTS to a built executable library")
    library = native.selected_library()
    assert library is not None

    def fallback(*args, **kwargs):
        raise AssertionError("Rust command was replayed with Python")

    for name in ("StructuredChildProcess", "PosixPtyProcess", "PipeTerminalProcess"):
        monkeypatch.setattr(local, name, fallback)
    return library


def test_bounded_binary_roundtrip_cwd_argv_and_env(rust, tmp_path):
    value = bytes(range(256)) * 4097
    argv = [
        sys.executable, "-I", "-u", "-c",
        "import os,sys\n"
        "assert os.environ['SENTINEL'] == 'a b'\n"
        "assert os.path.samefile(os.getcwd(), sys.argv[1])\n"
        "assert sys.argv[2:] == ['literal & | $TEST', '', '東京']\n"
        "assert not any(k.startswith('VARIANT1_RUST_') for k in os.environ)\n"
        "sys.stdout.buffer.write(sys.stdin.buffer.read())\n"
        "sys.stderr.buffer.write(b'err\\x00tail')\n"
        "sys.exit(42)\n",
        str(tmp_path), "literal & | $TEST", "", "東京",
    ]
    env = {**os.environ, "VARIANT1_RUST_HOST_MODE": "hidden", "SENTINEL": "a b"}
    result = local.run_bounded_child(argv, cwd=str(tmp_path), env=env, input_bytes=value)
    assert result == local.BoundedChildResult(42, value, b"err\x00tail")


def test_bounded_cancel_callback_failure_is_propagated_after_reaping(rust, tmp_path):
    marker = tmp_path / "pid"

    def cancel():
        if marker.exists() and marker.read_text().isdigit():
            raise LookupError("cancel failed")
        return False

    with pytest.raises(LookupError, match="cancel failed"):
        local.run_bounded_child(
            [sys.executable, "-c", "import os,time,pathlib; pathlib.Path('pid').write_text(str(os.getpid())); time.sleep(30)"],
            cwd=str(tmp_path), env=dict(os.environ), cancellation_requested=cancel, timeout=5,
        )
    assert not psutil.pid_exists(int(marker.read_text()))


@pytest.mark.parametrize("transport", ["pipe", "pipe_fallback", "pty"])
def test_single_owner_native_handles_do_not_target_successors(rust, tmp_path, transport):
    if transport == "pty" and not rust.pty_available():
        pytest.skip("No native PTY available")
    argv = [sys.executable, "-u", "-c", "print('ready'); input()"]
    output = bytearray()
    ready = threading.Event()

    def receive(stream, data):
        output.extend(data)
        if b"ready" in output:
            ready.set()

    def start():
        opts = dict(cwd=str(tmp_path), env=dict(os.environ), on_output=receive)
        if transport == "pipe":
            return local.spawn_process(argv, **opts, shell=False)
        return local.spawn_terminal(
            argv, **opts, cols=80, rows=30, force_pipe_fallback=transport == "pipe_fallback",
        )

    first = start()
    try:
        assert isinstance(first, native.NativeProcess)
        assert ready.wait(5)
        assert first.resize(96, 25) is (transport == "pty")
        assert first.active_process_count() >= 1
        with pytest.raises(RuntimeError, match="live owned"):
            first.close(terminate_tree=False)
        line = b"line\r" if transport == "pty" and os.name == "nt" else b"line\n"
        assert first.write(line) == len(line)
        assert first.wait(5) == 0
        assert first.join_output(3)
        assert all(item["complete"] for item in first.output_status().values())
    finally:
        first.close()
    assert first.wait(0) == 0
    assert not psutil.pid_exists(first.pid)
    output.clear()
    ready.clear()
    second = start()
    try:
        assert ready.wait(5) and second._handle != first._handle
        with pytest.raises(OSError, match="retired"):
            native._call(rust.control, first._handle, native._TERMINATE, 1, 0)
        with pytest.raises(BrokenPipeError):
            first.write(b"other\n")
        assert second.wait(0) is None
    finally:
        second.close()
    assert not psutil.pid_exists(second.pid)


def test_no_fallback_after_native_launch_failure(rust, tmp_path):
    with pytest.raises(FileNotFoundError):
        local.spawn_terminal(
            [str(tmp_path / "no-executable")], cwd=str(tmp_path), env=dict(os.environ),
            cols=100, rows=30, on_output=lambda *_: None,
        )


def test_reader_start_failure_does_not_leave_native_child(rust, tmp_path, monkeypatch):
    started = []
    start = threading.Thread.start

    def fail(thread):
        if thread.name.startswith("variant1-native-stderr-"):
            started.append(int(thread.name.rsplit("-", 1)[1]))
            raise RuntimeError("injected reader failure")
        return start(thread)

    monkeypatch.setattr(threading.Thread, "start", fail)
    with pytest.raises(RuntimeError, match="injected reader failure"):
        local.spawn_process(
            [sys.executable, "-c", "import time; time.sleep(30)"], cwd=str(tmp_path),
            env=dict(os.environ), on_output=lambda *_: None, shell=False,
        )
    assert len(started) == 1
    assert not psutil.pid_exists(started[0])


async def test_host_switches_are_not_visible_in_worker(rust, kernel_stack, monkeypatch):
    manager, runtimes, _ = kernel_stack
    for name in ("VARIANT1_RUST_HOST", "VARIANT1_RUST_MODEL_STREAM"):
        monkeypatch.setenv(name, "must-not-be-loaded")
    chat = "native-execution-child"
    runtimes.ensure_runtime(chat, is_new=True)
    manager.catalog_service.select(chat, "build")
    result = await manager.execute(
        chat_id=chat, run_id="run", outer_tool_call_id="call",
        code="import os\nassert not any(k.startswith('VARIANT1_RUST_') for k in os.environ)\nprint('ok')",
    )
    assert result.ok, result.to_dict()
    assert result.output.text().strip() == "ok"
