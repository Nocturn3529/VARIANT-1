"""Explicit rollback database choices cannot consume the desktop's ownership files."""

import os
import subprocess
import sys

import pytest

from host_profile_owner import _check_databases
from tests.test_rust_host_profile_owner import command


WINDOW_FILES = (
    "backend.json", "desktop.lock", "desktop.window.lock", "desktop.client.lock", "desktop.ack.lock",
    *(f"desktop.{mode}.{slot}.lock" for mode in ("native", "trial", "adapter", "python")
      for slot in ("focus", "ready")),
)


@pytest.mark.parametrize("name", WINDOW_FILES)
@pytest.mark.parametrize("exists", [False, True])
def test_own_window_slots_are_never_sqlite_files(tmp_path, monkeypatch, name, exists):
    data = tmp_path / "data"
    data.mkdir()
    path = tmp_path / name
    if exists:
        path.touch(mode=0o600)
    monkeypatch.setenv("VARIANT1_WORK_DB", str(path))
    with pytest.raises(ValueError, match="reserved"):
        _check_databases(data)
    assert path.exists() is exists and not list(data.iterdir())
    if exists:
        assert path.stat().st_size == 0


@pytest.mark.parametrize("variable", ["VARIANT1_CONVERSATION_DB", "VARIANT1_AGENT_SNAPSHOT_DB",
                                      "VARIANT1_DESKTOP_FABRIC_DB", "VARIANT1_WORK_DB"])
def test_external_name_still_works_and_profile_alias_is_refused(tmp_path, monkeypatch, variable):
    data = tmp_path / "profile" / "data"
    data.mkdir(parents=True)
    separate = tmp_path / "desktop.window.lock"
    separate.touch(mode=0o600)
    monkeypatch.setenv(variable, str(separate))
    _check_databases(data)
    assert not separate.read_bytes()
    name = "desktop.window.lock"
    if sys.platform == "darwin" or os.name == "nt":
        name = name.upper()
    monkeypatch.setenv(variable, str(data / ".." / name))
    with pytest.raises(ValueError, match="reserved"):
        _check_databases(data)


def test_direct_host_refuses_before_using_a_window_slot_as_its_work_database(tmp_path):
    record = tmp_path / "python.json"
    path = tmp_path / "desktop.window.lock"
    path.touch(mode=0o600)
    args, env = command(tmp_path, "python", record)
    env["VARIANT1_WORK_DB"] = str(path)
    result = subprocess.run(args, env=env, cwd=tmp_path, capture_output=True, timeout=12)
    assert result.returncode != 0 and b"profile database" in result.stderr
    assert not path.read_bytes() and not record.exists()
    assert not any(tmp_path.rglob("*.sqlite3"))


@pytest.mark.parametrize("reserved", ["desktop.client.lock", "data/.host-lifecycle.lock", "data/.host-writer.lock"])
def test_missing_control_file_cannot_become_a_database_directory(tmp_path, monkeypatch, reserved):
    data = tmp_path / "data"
    data.mkdir()
    slot = tmp_path / reserved
    monkeypatch.setenv("VARIANT1_WORK_DB", str(slot / "not-created.sqlite3"))
    with pytest.raises(ValueError, match="reserved"):
        _check_databases(data)
    assert not slot.exists()
