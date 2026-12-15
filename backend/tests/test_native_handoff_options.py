"""Reject missing or mismatched prior release records before starting a host."""

from hashlib import sha256
import os
from pathlib import Path
import subprocess
import sys

import pytest


@pytest.mark.parametrize(("case", "expected"), [
    ("only-host", "together"),
    ("only-digest", "together"),
    ("changed-binary", "digest mismatch"),
    ("same-binary", "distinct from all current builds"),
])
def test_previous_host_requires_an_independent_digest(tmp_path, case, expected):
    script = Path(__file__).resolve().parents[2] / "scripts/test-native-handoff.py"
    out = tmp_path / "handoff.json"
    cmd = [sys.executable, "-IB", str(script), "--out", str(out)]
    inputs = {
        "host": b"current", "worker": b"worker", "bundled": b"variant1-host variant1-worker",
        "previous-host": b"current" if case == "same-binary" else b"prior",
    }
    for name, contents in inputs.items():
        path = tmp_path / (name + ".exe")
        path.write_bytes(contents)
        path.chmod(0o700)
        if name != "previous-host" or case != "only-digest":
            cmd.extend(["--" + name, str(path)])
    if case != "only-host":
        pinned = b"other" if case == "changed-binary" else inputs["previous-host"]
        cmd.extend(["--previous-host-sha256", sha256(pinned).hexdigest()])
    env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR") if k in os.environ}
    env.update(HOME=str(tmp_path), USERPROFILE=str(tmp_path))
    result = subprocess.run(cmd, cwd=tmp_path, env=env, capture_output=True, timeout=30)
    assert result.returncode == 2 and expected in result.stderr.decode(errors="replace")
    assert not out.exists()
