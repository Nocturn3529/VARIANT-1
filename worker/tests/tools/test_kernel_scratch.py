"""A worker must never write to or remove a substituted scratch directory."""

import os

import psutil
import pytest


from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit, worker_reply


def redirect(path, target):
    try:
        path.symlink_to(target, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"directory symlinks unavailable: {exc}")


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def move(path):
    try:
        path.rename(path.with_name("original-" + path.name))
    except PermissionError:
        if os.name == "nt":
            pytest.skip("OS holds the scratch directory against replacement")
        raise


def calculation(ws, sid, provider):
    provider.tool = {"category": "operate", "code": "print(6*7)"}
    submit(ws, sid, "scratch-1", "one inert calculation")
    finish(ws, sid, "scratch-1")
    assert len(provider.calls) == 2
    return worker_reply(provider)


@pytest.mark.parametrize("redirected", [True, False])
def test_previous_root_cannot_be_replaced_before_first_cell(tmp_path, provider, redirected):
    root = tmp_path / "data" / "astb" / "kernels"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            assert root.is_dir() and not list(root.iterdir())
            move(root)
            if redirected:
                outside = tmp_path / "unrelated"
                outside.mkdir()
                redirect(root, outside)
            else:
                root.mkdir()
            provider.tool = {"category": "operate", "code": "print(6*7)"}
            submit(ws, sid, "scratch-1", "one inert calculation")
            start = frame(ws, "start", session_id=sid, ticket_id="scratch-1")
            done = frame(ws, "done", run_id=start["run_id"])
            assert done["status"] == "error" and done["durable"] is True
            frame(ws, "run:settled", run_id=start["run_id"], status="error", durable=True)
            assert len(provider.calls) == 1
            assert not list(root.iterdir())
            assert not psutil.Process(host.proc.pid).children(recursive=True)
        host.shutdown()
    assert not list(root.iterdir())


@pytest.mark.parametrize("replacement", ["none", "redirect", "generation"])
def test_worker_cleanup_verifies_scratch_identity(tmp_path, provider, replacement):
    root = tmp_path / "data" / "astb" / "kernels"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            result = calculation(ws, sid, provider)
            assert result["status"] == "ok" and result["text"].strip() == "42"
            [generation] = root.iterdir()
            assert generation.name.startswith("worker-")
            if replacement == "redirect":
                outside = tmp_path / "unrelated"
                outside.mkdir()
                move(root)
                redirect(root, outside)
            elif replacement == "generation":
                move(generation)
            if replacement != "none":
                generation.mkdir()
                marker = generation / "capabilities.json"
                marker.write_bytes(b"retain this unrelated fixture")
        host.shutdown()
    if replacement == "none":
        assert not list(root.iterdir())
    else:
        assert marker.read_bytes() == b"retain this unrelated fixture"
