"""Reject missing or mismatched prior release records before starting a host."""

from hashlib import sha256
import os
from pathlib import Path
import subprocess
import sys

import pytest


@pytest.mark.parametrize(("case", "expected"), [
    ("only-host", "together"),
    ("first-without-start", "--first-launch requires --production-startup"),
    ("only-app", "together"),
    ("only-record", "together"),
    ("only-tree", "together"),
    ("wrong-tree", "installation digests"),
    ("wrong-host", "installation digests"),
    ("malformed-record", "invalid earlier staging record"),
    ("inside-record", "outside that installation"),
    ("inside-report", "outside the earlier installation"),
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
    if case == "first-without-start":
        cmd.append("--first-launch")
    if case in {"only-app", "only-record", "only-tree", "wrong-tree", "wrong-host",
                "malformed-record", "inside-record", "inside-report"}:
        app = tmp_path / "Earlier Ω.app"
        app.mkdir()
        record = (app if case == "inside-record" else tmp_path) / "stage.json"
        if case == "inside-report":
            out = app / "report.json"
            cmd[4] = str(out)
        tree = "b" * 64
        host = "c" * 64 if case == "wrong-host" else sha256(pinned).hexdigest()
        record.write_text("bad" if case == "malformed-record"
                          else f'{{"host_sha256":"{host}","tree_sha256":"{tree}"}}')
        for entry, value in (("app", str(app)), ("record", str(record)),
                             ("tree", "a" * 64 if case == "wrong-tree" else tree)):
            if case == "only-" + entry or not case.startswith("only-"):
                cmd.extend(["--previous-" + ("tree-sha256" if entry == "tree" else entry), value])
    env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR") if k in os.environ}
    env.update(HOME=str(tmp_path), USERPROFILE=str(tmp_path))
    result = subprocess.run(cmd, cwd=tmp_path, env=env, capture_output=True, timeout=30)
    assert result.returncode == 2 and expected in result.stderr.decode(errors="replace")
    assert not out.exists()
