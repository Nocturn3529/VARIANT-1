from contextlib import contextmanager
import json
import os
import subprocess
import sys
import time

import httpx
import psutil
import pytest

from tests.test_rust_host import BINARY, ROOT, environment, running


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def command(profile, mode, record):
    env = environment(profile, os.getpid())
    if mode == "python":
        env.update(PYTHONUTF8="1", PYTHONIOENCODING="utf-8")
        args = [sys.executable, str(ROOT / "backend/server.py")]
    else:
        args = [BINARY, "--app-root", str(ROOT)]
        env["VARIANT1_RUST_HOST_MODE"] = mode
    return [*args, "--port-file", str(record), "--port", "0"], env


def refused(profile, mode):
    record = profile / "competitor.json"
    args, env = command(profile, mode, record)
    result = subprocess.run(args, cwd=profile, env=env, timeout=12, capture_output=True)
    assert result.returncode != 0
    assert b"existing backend" in result.stderr
    assert b"runtime:startup" not in result.stderr
    assert not record.exists()


@contextmanager
def direct(profile):
    record = profile / "python.json"
    args, env = command(profile, "python", record)
    with (profile / "python.log").open("ab") as log:
        proc = subprocess.Popen(args, env=env, cwd=profile, stdout=log, stderr=subprocess.STDOUT)
    try:
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and proc.poll() is None:
            if record.is_file():
                data = json.loads(record.read_text())
                assert data["instance_id"] == env["VARIANT1_BACKEND_INSTANCE_ID"]
                assert data["ui_pid"] == os.getpid()
                server = psutil.Process(data["pid"])
                if server.pid != proc.pid:
                    assert os.name == "nt"
                    assert psutil.Process(proc.pid) in server.parents()
                    assert args[1] in server.cmdline()
                assert abs(server.create_time() - data["process_started_at"]) < 0.01
                break
            time.sleep(.05)
        else:
            pytest.fail("Python host never published its connection record")
        with httpx.Client(trust_env=False, timeout=2) as client:
            while time.monotonic() < deadline and proc.poll() is None:
                try:
                    response = client.get(f"http://127.0.0.1:{data['port']}/health")
                    if response.status_code == 200 and response.json().get("instance_id") == data["instance_id"]:
                        break
                except httpx.TransportError:
                    pass
                time.sleep(.05)
            else:
                pytest.fail("Python host never became ready on /health")
        yield proc
        with httpx.Client(trust_env=False, timeout=5) as client:
            response = client.post(f"http://127.0.0.1:{data['port']}/shutdown",
                                   headers={"Authorization": "Bearer " + data["token"]})
            assert response.status_code in (200, 202)
        assert proc.wait(timeout=15) == 0
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)


@pytest.mark.parametrize("owner", ["native", "adapter"])
def test_second_host_cannot_repair_or_publish_against_live_profile(tmp_path, owner):
    with running(tmp_path, mode=owner) as host:
        original = host.record.read_bytes()
        config = tmp_path / "config/tools.json"
        if config.exists():
            config.rename(tmp_path / "config/original-tools.json")
        for contender in ["native", "adapter", "python"]:
            refused(tmp_path, contender)
            assert not config.exists()
            assert host.record.read_bytes() == original
            assert host.call("GET", "/health").json()["ready"]
        host.shutdown()
    with running(tmp_path, mode="native") as successor:
        assert config.is_file()
        successor.shutdown()


def test_python_blocks_both_native_modes_and_can_reopen_after_switch(tmp_path):
    with direct(tmp_path) as process:
        for contender in ["native", "adapter", "python"]:
            refused(tmp_path, contender)
            assert process.poll() is None
    with running(tmp_path, mode="native") as host:
        host.shutdown()
    with direct(tmp_path) as process:
        assert process.poll() is None


def test_crashed_host_does_not_require_deleting_a_stale_lock(tmp_path):
    with running(tmp_path, mode="native") as host:
        locks = [tmp_path / "data" / f".host-{kind}.lock" for kind in ("writer", "lifecycle")]
        previous = [path.stat() for path in locks]
        host.proc.kill()
        host.proc.wait(timeout=10)
    with running(tmp_path, mode="adapter") as replacement:
        assert all(os.path.samestat(info, path.stat()) for info, path in zip(previous, locks))
        replacement.shutdown()


@pytest.mark.parametrize("name", ["kernel-cells.sqlite3.owner.lock", "kernels.owner.lock"])
def test_pre_upgrade_kernel_owner_blocks_startup_without_changing_evidence(tmp_path, name):
    astb = tmp_path / "data/astb"
    astb.mkdir(parents=True)
    marker = astb / name
    evidence = b'\0{"instance_id":"prior-host","state":"owned"}'
    marker.write_bytes(evidence)
    with marker.open("r+b") as stream:
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(stream.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        for mode in ("native", "adapter", "python"):
            refused(tmp_path, mode)
            assert not (tmp_path / "config/tools.json").exists()
            assert list(astb.iterdir()) == [marker]
    assert marker.read_bytes() == evidence
    with running(tmp_path, mode="native") as host:
        host.shutdown()


@pytest.mark.skipif(os.name == "nt", reason="POSIX profile link fixtures")
@pytest.mark.parametrize("kind", ["directory", "symlink", "hardlink", "astb", "legacy"])
def test_owner_files_never_follow_links(tmp_path, kind):
    profile = tmp_path / "client"
    profile.mkdir()
    other = tmp_path / "other"
    other.mkdir()
    data = profile / "data"
    secret = other / "unrelated"
    secret.write_text("unrelated")
    if kind == "directory":
        data.symlink_to(other, target_is_directory=True)
    elif kind == "astb":
        data.mkdir()
        (data / "astb").symlink_to(other, target_is_directory=True)
    elif kind == "legacy":
        (data / "astb").mkdir(parents=True)
        (data / "astb/kernels.owner.lock").symlink_to(secret)
    else:
        data.mkdir()
        lock = data / ".host-writer.lock"
        if kind == "symlink":
            lock.symlink_to(secret)
        else:
            os.link(secret, lock)
    for mode in ("native", "adapter", "python"):
        refused(profile, mode)
    assert secret.read_text() == "unrelated"
    assert list(other.iterdir()) == [secret]


def test_lingering_adapter_writer_alone_still_blocks_new_launches(tmp_path):
    env = environment(tmp_path, os.getpid())
    source = """import sys
sys.path.insert(0,sys.argv[1])
from host_profile_owner import acquire
acquire(sys.argv[2],adapter=True)
print('locked',flush=True)
sys.stdin.readline()
"""
    with subprocess.Popen([sys.executable, "-IB", "-c", source, str(ROOT / "backend"), str(tmp_path)],
                          cwd=tmp_path, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        try:
            assert child.stdout.readline() == b"locked" + os.linesep.encode("ascii")
            for mode in ("native", "adapter", "python"):
                refused(tmp_path, mode)
        finally:
            child.communicate(input=b"close\n", timeout=10)
    with running(tmp_path, mode="native") as host:
        host.shutdown()
