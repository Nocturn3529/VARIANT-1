"""A stopped profile copy must not populate an automatic launch location."""

import json
import os
import shutil
import subprocess
import sys

import pytest

from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import snapshot
from tests.test_rust_host_profile_payloads import conversation
from tests.test_rust_host_trial_roots import layout

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host")
COPY = ("--copy-profile", "--copy-electron-profile", "--copy-development-profile")


@pytest.fixture
def folders(tmp_path):
    home = tmp_path / "home Ω"
    home.mkdir(mode=0o700)
    native, apps = layout(home)
    source = tmp_path / "original"
    (source / "config").mkdir(parents=True)
    (source / "config/llm_config.json").write_bytes(b"{}")
    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR") if k in os.environ}
    env.update(HOME=str(home), USERPROFILE=str(home), APPDATA=str(home / "Roaming"),
               LOCALAPPDATA=str(home / "Local"), XDG_CONFIG_HOME=str(home / "preferences"),
               TMPDIR=str(tmp_path), TEMP=str(tmp_path), TMP=str(tmp_path))
    return source, env, (native, apps / "VARIANT-1", apps / "variant1")


def invoke(source, env, flag, *args, code):
    before = snapshot(source)
    proc = subprocess.run(
        [BINARY, flag, source, *args], cwd=source.parent, env=env, timeout=20,
        stdin=subprocess.DEVNULL, capture_output=True, text=True,
    )
    assert proc.returncode == code, proc.stdout
    assert not proc.stderr and str(source.parent) not in proc.stdout
    assert snapshot(source) == before
    return json.loads(proc.stdout)


def blocked(folders, destination, flag="--copy-profile"):
    source, env, _ = folders
    destination.parent.mkdir(parents=True, exist_ok=True)
    assert not os.path.lexists(destination)
    before = snapshot(source.parent)
    changed = destination.parent.stat().st_mtime_ns
    assert invoke(source, env, flag, destination, code=1) == {
        "schema": "variant1.profile-copy.v1", "status": "blocked", "reason": "copy_destination_unavailable",
    }
    assert destination.parent.stat().st_mtime_ns == changed
    assert snapshot(source.parent) == before


@pytest.mark.parametrize("flag", COPY)
@pytest.mark.parametrize("index", range(3))
def test_absent_default_is_reserved_before_staging(folders, flag, index):
    blocked(folders, folders[2][index], flag)


@pytest.mark.parametrize("index", range(3))
def test_copy_cannot_contain_a_future_profile_or_land_inside_one(folders, index):
    regular = folders[2][index]
    blocked(folders, regular.parent)
    blocked(folders, regular / "new copy")


@pytest.mark.parametrize("index", range(3))
def test_same_prefix_sibling_remains_available(folders, index):
    source, env, roots = folders
    destination = roots[index].with_name(roots[index].name + " backup")
    destination.parent.mkdir(parents=True, exist_ok=True)
    report = invoke(source, env, COPY[index], destination, code=0)
    assert report["created"] and report["verified_copy"]["files"] == 1
    assert (destination / "config/llm_config.json").read_bytes() == b"{}"


@pytest.mark.skipif(sys.platform not in {"darwin", "win32"}, reason="case-insensitive profile names")
@pytest.mark.parametrize("index", range(3))
def test_ascii_case_variants_of_absent_defaults_are_reserved(folders, index):
    regular = folders[2][index]
    blocked(folders, regular.with_name(regular.name.swapcase()))


@pytest.mark.skipif(os.name != "nt", reason="Windows profile layout")
def test_windows_userprofile_without_appdata(folders, tmp_path):
    _, env, _ = folders
    for key in ("HOME", "APPDATA", "LOCALAPPDATA"):
        del env[key]
    parent = tmp_path / "home Ω/AppData"
    blocked(folders, parent / "Local/VARIANT-1 Native")
    blocked(folders, parent / "Roaming/VARIANT-1")
    blocked(folders, parent / "Roaming/variant1")


@pytest.mark.skipif(sys.platform != "linux", reason="XDG profile layout")
def test_linux_relative_xdg_uses_the_home_default(folders, tmp_path):
    folders[1]["XDG_CONFIG_HOME"] = "relative"
    blocked(folders, tmp_path / "home Ω/.config/VARIANT-1")


@pytest.mark.skipif(os.name != "posix", reason="directory symlinks")
def test_profile_alias_cannot_receive_a_nested_copy(folders, tmp_path):
    regular = folders[2][0]
    physical = tmp_path / "physical profile"
    physical.mkdir()
    regular.parent.mkdir(parents=True)
    regular.symlink_to(physical, target_is_directory=True)
    blocked(folders, physical / "new copy")


def test_existing_default_can_still_be_compared(folders, monkeypatch):
    source, env, roots = folders
    monkeypatch.delenv("VARIANT1_CONVERSATION_DB", raising=False)
    conversation(source)
    regular = roots[0]
    shutil.copytree(source, regular)
    before = snapshot(regular)
    for flag, key in (("--verify-copy", "verified_copy"), ("--verify-history", "verified_history")):
        assert key in invoke(source, env, "--check-profile", flag, regular, code=0)
        assert snapshot(regular) == before
