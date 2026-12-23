import hashlib
import json
import os
import subprocess
import sys
import time

import httpx
import pytest

from tests.host.test_host import BINARY, ROOT, environment, running


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def recovery(record, digest):
    return [BINARY, "--app-root", str(ROOT), "--port-file", str(record),
            "--port", "0", "--recover-record", digest]


def retired(profile):
    with running(profile, mode="native") as host:
        host.proc.kill()
        host.proc.wait(timeout=12)
        return host.record, host.record.read_bytes()


@pytest.mark.parametrize("mode", ["native", None])
def test_recover_dead_host_by_exact_record_keeps_owner_checks(tmp_path, mode):
    record, original = retired(tmp_path)
    env = environment(tmp_path, os.getpid())
    if mode:
        env["VARIANT1_RUST_HOST_MODE"] = mode
    command = recovery(record, hashlib.sha256(original).hexdigest())
    with subprocess.Popen(command, env=env, cwd=tmp_path, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as child:
        try:
            with httpx.Client(trust_env=False, timeout=4) as client:
                deadline = time.monotonic() + 35
                while child.poll() is None and time.monotonic() < deadline:
                    data = json.loads(record.read_bytes())
                    if data["pid"] == child.pid:
                        assert data["instance_id"] == env["VARIANT1_BACKEND_INSTANCE_ID"]
                        assert data["token"] != json.loads(original)["token"]
                        base = f"http://127.0.0.1:{data['port']}"
                        try:
                            health = client.get(base + "/health")
                        except httpx.TransportError:
                            pass
                        else:
                            if health.status_code == 200 and health.json()["ready"]:
                                break
                    time.sleep(.05)
                else:
                    pytest.fail("host failed to recover its own connection record")
                probe = subprocess.run([BINARY, "--check-backend-owner", str(child.pid),
                                        str(data["process_started_at"]), data["instance_id"], str(record)],
                                       timeout=5, capture_output=True, check=True)
                assert json.loads(probe.stdout) == {"ui_pid": os.getpid(), "ui_alive": True}
                headers = {"Authorization": "Bearer " + data["token"]}
                assert client.post(base + "/shutdown", headers=headers).status_code == 202
                assert child.wait(timeout=15) == 0
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)
    assert not record.exists()


def test_previous_record_check_rejects_changes_live_processes_and_unrelated_paths(tmp_path):
    record, original = retired(tmp_path)
    proven = hashlib.sha256(original).hexdigest()
    env = environment(tmp_path, os.getpid())
    env["VARIANT1_RUST_HOST_MODE"] = "native"
    previous = json.loads(original)
    with subprocess.Popen([sys.executable, "-IB", "-c", "import sys; sys.stdin.read()"],
                          stdin=subprocess.PIPE) as ui:
        try:
            active = json.dumps({**previous, "process_started_at": previous["process_started_at"] + 60,
                                 "ui_pid": ui.pid}).encode()
            live_host = json.dumps({**previous, "pid": os.getpid()}).encode()
            for path, contents, expected in [
                (record, original + b" ", proven),
                (record, active, None),
                (record, live_host, None),
                (record, b"{}", None),
                (record, b'{"pid":2,' + original[1:], None),
                (tmp_path / "foreign.json", original, proven),
            ]:
                path.write_bytes(contents)
                path.chmod(0o600)
                digest = expected or hashlib.sha256(contents).hexdigest()
                result = subprocess.run(recovery(path, digest), env=env, cwd=tmp_path,
                                        timeout=8, capture_output=True)
                assert result.returncode != 0
                assert previous["token"].encode() not in result.stderr
                assert path.read_bytes() == contents
                assert ui.poll() is None
        finally:
            ui.communicate(timeout=8)
