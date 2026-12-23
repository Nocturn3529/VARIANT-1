import os
import subprocess

import pytest

from tests.host.test_host import BINARY, ROOT, environment, running


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def command(profile, mode, record):
    env = environment(profile, os.getpid())
    args = [BINARY, "--app-root", str(ROOT)]
    if mode:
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


@pytest.mark.parametrize("owner", [None, "native"])
def test_second_host_cannot_repair_or_publish_against_live_profile(tmp_path, owner):
    with running(tmp_path, mode=owner) as host:
        original = host.record.read_bytes()
        config = tmp_path / "config/tools.json"
        if config.exists():
            config.rename(tmp_path / "config/original-tools.json")
        for contender in [None, "native"]:
            refused(tmp_path, contender)
            assert not config.exists()
            assert host.record.read_bytes() == original
            assert host.call("GET", "/health").json()["ready"]
        host.shutdown()
    with running(tmp_path, mode="native") as successor:
        assert config.is_file()
        successor.shutdown()


def test_crashed_host_does_not_require_deleting_a_stale_lock(tmp_path):
    with running(tmp_path, mode="native") as host:
        locks = [tmp_path / "data" / f".host-{kind}.lock" for kind in ("writer", "lifecycle")]
        previous = [path.stat() for path in locks]
        host.proc.kill()
        host.proc.wait(timeout=10)
    with running(tmp_path, mode=None) as replacement:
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
        for mode in (None, "native"):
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
    for mode in (None, "native"):
        refused(profile, mode)
    assert secret.read_text() == "unrelated"
    assert list(other.iterdir()) == [secret]
