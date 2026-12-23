"""Disposable Rust host, owned headless pages, and a synthetic loopback model."""

import json
import os
from pathlib import Path
import time

import psutil
import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_browser_settings import request
from tests.test_rust_host_managed_browser import choose, site, state, tool
from tests.test_rust_host_media import saved


requires_native_browser = pytest.mark.skipif(
    not BINARY or os.environ.get("VARIANT1_RUST_TEST_BROWSER") != "1",
    reason="requires the native host and an explicit local Playwright fixture",
)


def register(ws):
    request(ws, "register", "host:register", selection_recovery=True)
    frame(ws, "browser:host:registered", available=True)


def wait_settled(ws, run_id, *, timeout=35.0, clock=time.monotonic):
    deadline = clock() + timeout
    while True:
        remaining = deadline - clock()
        if remaining <= 0:
            raise TimeoutError(f"timed out in {timeout:.1f}s")
        msg = json.loads(ws.recv(timeout=remaining))
        assert msg["type"] != "browser:host:command", msg
        if msg["type"] == "run:settled" and msg.get("run_id") == run_id:
            return msg


def _process_names(process):
    names = []
    try:
        if not process.is_running():
            return names
        names.append(process.name().lower())
    except psutil.Error:
        return names
    try:
        names.append(Path(process.exe()).name.lower())
    except (OSError, psutil.Error):
        pass
    return names


@requires_native_browser
def test_external_element_expiry_screenshot_blob_and_capture_lifetime(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        assert choose(ws, chat, 0)["ok"]
        provider.tool = {"category": "explore", "code": f"""
import hashlib
page = browser.new_page(url={url!r})
first = page.observe().elements[0]
page.navigate({url!r})
try:
    first.fill("incorrect")
except Exception:
    print("stale target refused")
else:
    raise AssertionError("accepted stale element")
fresh = page.observe()
fresh.elements[0].fill("Scoped fixture")
page.observe().elements[1].click()
assert "Scoped fixture" in page.observe().text
shot = page.screenshot()
raw = shot.image.read_bytes()
assert raw.startswith(b"\\x89PNG\\r\\n\\x1a\\n")
assert shot.image.size == len(raw)
print("captured", hashlib.sha256(raw).hexdigest())
page.mark(kind="handoff")
"""}
        submit(ws, chat, "capture", "read and capture the synthetic page")
        run = frame(ws, "start", ticket_id="capture")["run_id"]
        wait_settled(ws, run)
        assert len(provider.calls) == 2
        messages = provider.calls[-1]["messages"]
        result, = (json.loads(m["content"]) for m in messages if m["role"] == "tool")
        assert result["status"] == "ok", str(result.get("text", ""))[:700]
        assert "stale target refused" in result["text"] and "captured" in result["text"]
        assert visits == ["", ""]
        assert "iVBOR" not in result["text"]
        assert json.dumps(messages).count("data:image/png;base64,iVBOR") == 1
        assert "iVBOR" not in json.dumps(saved(ws, chat))
        out = tool(ws, provider, chat, "later", 'print("Retained bytes", len(shot.image.read_bytes()))')
        assert "Retained bytes" in out, out
        assert "iVBOR" not in json.dumps(provider.calls[-1])
        host.shutdown()
        assert "iVBOR" not in host.log.read_text(errors="replace")


@requires_native_browser
def test_external_native_host_exit_retires_the_owned_browser_without_replay(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        assert choose(ws, chat, 0)["ok"]
        out = tool(ws, provider, chat, "first", f"""
page = browser.new_page(url={url!r})
page.mark(kind="handoff")
print(page.observe().text)
""")
        assert "local only" in out and visits == [""]
        assert state(ws, chat, "ready")["state"] == "ready"
        descendants = psutil.Process(host.proc.pid).children(recursive=True)
        names = [name for p in descendants for name in _process_names(p)]
        assert any("node" in name for name in names)
        assert any("chrome" in name or "headless" in name for name in names)
        host.proc.kill()
        host.proc.wait(timeout=10)
        _, alive = psutil.wait_procs(descendants, timeout=10)
        assert not [p.pid for p in alive if p.is_running() and p.status() != psutil.STATUS_ZOMBIE]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        register(ws)
        assert state(ws, chat, "after")["state"] == "selection_required"
        assert visits == [""]
        assert not psutil.Process(host.proc.pid).children(recursive=True)
        host.shutdown()


class _FakeClock:
    def __init__(self, start=100.0):
        self.now = float(start)

    def __call__(self):
        return self.now

    def advance(self, seconds):
        self.now += float(seconds)


class _FakeSocket:
    def __init__(self, clock, steps):
        self._clock = clock
        self._steps = list(steps)
        self.timeouts = []

    def recv(self, *, timeout=None):
        assert timeout is not None and timeout > 0
        self.timeouts.append(timeout)
        assert self._steps, "unexpected recv after scripted steps ended"
        elapsed, outcome = self._steps.pop(0)
        self._clock.advance(elapsed)
        if isinstance(outcome, BaseException):
            raise outcome
        return json.dumps(outcome)


def test_wait_settled_shrinks_remaining_timeout_across_periodic_frames():
    clock = _FakeClock()
    ws = _FakeSocket(clock, [
        (4.0, {"type": "heartbeat"}),
        (11.5, {"type": "delta", "text": "partial"}),
        (7.0, {"type": "run:settled", "run_id": "run-1"}),
    ])
    settled = wait_settled(ws, "run-1", timeout=35.0, clock=clock)
    assert settled == {"type": "run:settled", "run_id": "run-1"}
    assert ws.timeouts == [pytest.approx(35.0), pytest.approx(31.0), pytest.approx(19.5)]
    assert clock.now == pytest.approx(122.5)


def test_wait_settled_ignores_other_run_settlements_until_matching_run():
    clock = _FakeClock()
    ws = _FakeSocket(clock, [
        (3.0, {"type": "run:settled", "run_id": "other-run"}),
        (5.0, {"type": "run:settled"}),
        (4.0, {"type": "run:settled", "run_id": "target-run"}),
    ])
    settled = wait_settled(ws, "target-run", timeout=35.0, clock=clock)
    assert settled == {"type": "run:settled", "run_id": "target-run"}
    assert ws.timeouts == [pytest.approx(35.0), pytest.approx(32.0), pytest.approx(27.0)]


def test_wait_settled_rejects_browser_host_command_immediately():
    clock = _FakeClock()
    ws = _FakeSocket(clock, [
        (1.0, {"type": "heartbeat"}),
        (1.0, {"type": "browser:host:command", "command": "navigate"}),
        (1.0, {"type": "run:settled", "run_id": "run-1"}),
    ])
    with pytest.raises(AssertionError):
        wait_settled(ws, "run-1", timeout=35.0, clock=clock)
    assert len(ws.timeouts) == 2


@pytest.mark.parametrize("last_step", [5.0, 6.5])
def test_wait_settled_enforces_single_monotonic_budget_against_periodic_noise(last_step):
    clock = _FakeClock()
    ws = _FakeSocket(clock, [
        (10.0, {"type": "heartbeat"}),
        (10.0, {"type": "run:settled", "run_id": "wrong-run"}),
        (10.0, {"type": "progress"}),
        (last_step, {"type": "heartbeat"}),
        (1.0, {"type": "run:settled", "run_id": "target-run"}),
    ])
    with pytest.raises(TimeoutError):
        wait_settled(ws, "target-run", timeout=35.0, clock=clock)
    assert ws.timeouts == [
        pytest.approx(35.0),
        pytest.approx(25.0),
        pytest.approx(15.0),
        pytest.approx(5.0),
    ]
    assert clock.now == pytest.approx(130.0 + last_step)


def test_wait_settled_propagates_socket_timeout():
    clock = _FakeClock()
    ws = _FakeSocket(clock, [
        (12.0, {"type": "heartbeat"}),
        (23.0, TimeoutError("timed out in 23.0s")),
    ])
    with pytest.raises(TimeoutError):
        wait_settled(ws, "run-1", timeout=35.0, clock=clock)
    assert ws.timeouts == [pytest.approx(35.0), pytest.approx(23.0)]
