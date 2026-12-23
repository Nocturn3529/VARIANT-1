"""Small, offline fixtures for the manual macOS ZIP rehearsal."""

import hashlib
import importlib.util
import os
from pathlib import Path
import sys
from types import SimpleNamespace

import pytest


pytestmark = pytest.mark.skipif(sys.platform != "darwin", reason="macOS manual installation")
SCRIPT = Path(__file__).resolve().parents[2] / "scripts/test-native-macos-install.py"


@pytest.fixture
def helper(monkeypatch):
    spec = importlib.util.spec_from_file_location("mac_install", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    monkeypatch.setitem(sys.modules, spec.name, module)
    spec.loader.exec_module(module)
    return module


@pytest.mark.parametrize("options", [
    ["--candidate-zip", "/unused.zip"],
    ["--candidate-zip-sha256", "a" * 64],
    ["--candidate-zip", "/unused.zip", "--candidate-zip-sha256", "f" * 63],
])
def test_zip_options_require_a_path_and_digest(helper, monkeypatch, capsys, options):
    args = [str(SCRIPT), "--out", "/unused.json"]
    for side in ("previous", "candidate"):
        for key in ("app", "host", "record", "host-sha256", "tree-sha256"):
            args.extend([f"--{side}-{key}", "/unused"])
    monkeypatch.setattr(sys, "argv", args + options)
    with pytest.raises(SystemExit) as error:
        helper.main()
    assert error.value.code == 2
    assert "error: --candidate-zip" in capsys.readouterr().err


def test_reuse_generated_zip_and_refuse_changed_bytes(helper, tmp_path):
    root = tmp_path.resolve()
    app = root / helper.NAME
    for name in (helper.HOST, helper.WORKER, helper.LAUNCHER):
        path = app / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"synthetic file")
        path.chmod(0o700)
    (app / helper.RESOURCES / "link").symlink_to("bin/variant1-host")
    source, copy = root / "Archive Ω.zip", root / "Copy.zip"
    pin = helper.candidate_archive(source, app, None, None)
    assert hashlib.sha256(source.read_bytes()).hexdigest() == pin["sha256"]
    with pytest.raises(ValueError, match="archive_mismatch"):
        helper.candidate_archive(copy, app, source, "0" * 64)
    assert not copy.exists()
    assert helper.candidate_archive(copy, app, source, pin["sha256"]) == pin
    assert not source.samefile(copy) and copy.read_bytes() == source.read_bytes()
    verified = []
    package = SimpleNamespace(app=app, verify=verified.append)
    unpacked, _ = helper.prepare(copy, pin, root / "Unpacked", package)
    assert verified == [unpacked]
    assert (unpacked / helper.RESOURCES / "link").read_bytes() == b"synthetic file"
    copy.write_bytes(b"changed")
    with pytest.raises(ValueError, match="archive_mismatch"):
        helper.prepare(copy, pin, root / "Refused", package)
    assert not (root / "Refused").exists() and helper.archive_info(source) == pin


def test_interrupted_move_checks_the_gap_and_restores_both_trees(helper, tmp_path):
    root = tmp_path.resolve()
    live, held, waiting = root / "Live", root / "Held Ω", root / "Waiting 東京"
    for path in (live, waiting):
        path.mkdir()
        (path / "id").write_bytes(path.name.encode())
    original, pending = live.stat(), waiting.stat()
    package = SimpleNamespace(verify=lambda app: (app / "id").read_text())
    states = []

    def snapshot():
        states.append((live.exists(), held.exists()))
        return (b"saved data",)

    report = helper.interrupt(live, held, package, waiting, package, snapshot)
    assert states == [(True, False), (False, True), (True, False)]
    assert report == {"child_exit": 23, "live_absent_after_interrupt": True,
                      "restored": live.name, "waiting": waiting.name, "profiles_checked": 1}
    assert os.path.samestat(original, live.stat()) and os.path.samestat(pending, waiting.stat())
    with pytest.raises(AssertionError):
        helper.interrupt(live, held, package, waiting, package, lambda: (live.exists(),))
    assert held.exists() and not live.exists()


@pytest.mark.parametrize("occupied", [False, True])
def test_failed_second_move_restores_only_a_vacant_path(helper, tmp_path, monkeypatch, occupied):
    root = tmp_path.resolve()
    live, held, waiting = root / "Live", root / "Retained", root / "Waiting"
    live.mkdir()
    waiting.mkdir()
    original = live.stat()
    move = helper.move

    def fail_second(source, destination):
        if source == waiting:
            if occupied:
                destination.mkdir()
                (destination / "marker").write_bytes(b"occupied")
            raise OSError("second move failed")
        move(source, destination)

    monkeypatch.setattr(helper, "move", fail_second)
    with pytest.raises(OSError, match="second move failed"):
        helper.replace_app(live, held, waiting)
    assert waiting.is_dir()
    assert os.path.samestat(original, (held if occupied else live).stat())
    if occupied:
        assert (live / "marker").read_bytes() == b"occupied"
    else:
        assert not held.exists()
