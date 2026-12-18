"""An authorized quit can allow extra time for a live notebook to finish saving."""

from time import monotonic, sleep

import pytest

from tests.test_rust_host import inventory, native_session, provider, running
from tests.test_rust_host_continuity import command, execute, pytestmark


DRAIN = "X-Variant1-Kernel-Drain"


def rejected_requests(host):
    for method, headers, status in (
        ("GET", host.auth, 405),
        ("POST", {}, 401),
        ("POST", {"Authorization": "invalid"}, 401),
        ("POST", {"Authorization": "Bearer fixture-wrong"}, 401),
        ("POST", list(host.auth.items()) * 2, 401),
    ):
        response = host.call(method, "/shutdown", headers=headers)
        assert response.status_code == status
        assert DRAIN not in response.headers
        assert host.proc.poll() is None


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_empty_shutdown_has_no_drain_hint_even_if_requested(tmp_path, mode):
    with running(tmp_path, mode=mode) as host:
        rejected_requests(host)
        response = host.call("POST", "/shutdown", headers={**host.auth, DRAIN: "pending"})
        assert response.status_code == 202 and response.json() == {"ok": True}
        assert DRAIN not in response.headers
        assert host.proc.wait(timeout=12) == 0


def delayed_cell(root):
    return f"""
import pathlib as _pathlib, platform as _platform, sys as _sys, time as _time
def _version(original=_platform.python_version, root=_pathlib.Path({str(root)!r})):
    if (root / 'armed').is_file() and _sys._getframe(1).f_code.co_name == 'capture':
        _platform.python_version = original
        (root / 'saving').touch()
        deadline = _time.monotonic() + 12
        while not (root / 'release').exists():
            if _time.monotonic() > deadline:
                raise RuntimeError("checkpoint gate timed out")
            _time.sleep(.01)
    return original()
_platform.python_version = _version
with open({str(root / 'effect')!r}, 'a') as _out:
    _out.write('x')
answer = 42
print(answer)
"""


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_pending_shutdown_preserves_checkpoint_without_replay(tmp_path, provider, mode):
    with running(tmp_path, mode=mode) as host:
        with host.ws() as ws:
            chat = native_session(ws)
            command(ws, chat, "continuity.set", restore_on_boot=True, expected_revision=0)
            assert execute(ws, provider, chat, "seed", delayed_cell(tmp_path)) == "42"
            first, = inventory(ws)
        rejected_requests(host)
        assert not (tmp_path / "saving").exists()
        (tmp_path / "armed").touch()
        try:
            response = host.call("POST", "/shutdown", headers=host.auth)
            assert response.status_code == 202 and response.json() == {"ok": True}
            assert response.headers.get_list(DRAIN) == ["pending"]
            deadline = monotonic() + 6
            while not (tmp_path / "saving").exists():
                assert monotonic() < deadline and host.proc.poll() is None
                sleep(.01)
            assert host.proc.poll() is None
        finally:
            (tmp_path / "release").touch()
        assert host.proc.wait(timeout=12) == 0
        assert not host.record.exists()

    with running(tmp_path, mode=mode) as host:
        with host.ws() as ws:
            assert native_session(ws) == chat
            saved = command(ws, chat, "continuity.get")["latest_checkpoint"]
            assert saved["status"] == "captured" and saved["boundary"] == "backend_shutdown"
            assert saved["kernel_generation"] == first["generation"]
            assert not inventory(ws) and len(provider.calls) == 2
            assert execute(ws, provider, chat, "check", "print(answer)") == "42"
            restored = command(ws, chat, "continuity.get")["latest_auto_restore"]
            assert restored["status"] == "restored"
            assert restored["capsule_ref"] == saved["capsule_ref"]
            assert restored["kernel_generation"] > first["generation"]
        host.shutdown()
    assert len(provider.calls) == 4
    assert (tmp_path / "effect").read_text() == "x"
