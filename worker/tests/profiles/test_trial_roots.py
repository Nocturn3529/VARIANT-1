"""Exercise the direct trial entry with throwaway operating-system profile paths."""

import os
import subprocess
import sys

import pytest

from tests.host import test_host as hosts
from tests.packaging.test_packaged import bundle
from tests.profiles.test_profile_check import snapshot

pytestmark = pytest.mark.skipif(not hosts.BINARY, reason="requires the Rust host")


def layout(home):
    if sys.platform == "darwin":
        apps = home / "Library/Application Support"
        native = apps / "VARIANT-1 Native"
    elif os.name == "nt":
        apps = home / "Roaming"
        native = home / "Local/VARIANT-1 Native"
    else:
        apps = home / "preferences"
        native = home / ".local/share/variant1-native"
    return native, apps


def reject(profile, home, package=None, *, external_record=None, checkout=None):
    (profile / "config").mkdir(parents=True, exist_ok=True)
    (profile / "config/llm_config.json").write_text("{}", encoding="utf-8")
    env = hosts.environment(profile, os.getpid())
    env.update(HOME=str(home), USERPROFILE=str(home), APPDATA=str(home / "Roaming"),
               LOCALAPPDATA=str(home / "Local"), XDG_CONFIG_HOME=str(home / "preferences"),
               VARIANT1_RUST_HOST_MODE="native-trial")
    exe, root = hosts.BINARY, checkout or hosts.ROOT
    flags = []
    if package:
        root, exe, _ = package
        env.update(VARIANT1_RUST_PACKAGED="1", VARIANT1_RUST_HOST_MODE="native")
        flags = ["--trial-profile", profile]
    before = snapshot(profile)
    record = external_record or profile / "backend.json"
    result = subprocess.run([exe, "--app-root", root, "--port-file", record, *flags],
                            cwd=profile, env=env, capture_output=True, text=True, timeout=10)
    message = "separate from the regular app profiles"
    if external_record:
        message = "trial record must belong"
    elif checkout:
        message = "separate from the checkout"
    assert result.returncode and message in result.stderr, result
    assert snapshot(profile) == before
    assert not (profile / "data").exists()


@pytest.mark.parametrize("selection", ["native", "electron", "lowercase", "child", "parent", "linked"])
def test_direct_trial_refuses_regular_paths_before_acquiring_ownership(tmp_path, selection):
    home = tmp_path / "fake home Ω"
    native, apps = layout(home)
    electron = apps / "VARIANT-1"
    if selection == "linked":
        if os.name == "nt":
            pytest.skip("symbolic link creation may require additional permissions")
        electron.mkdir(parents=True)
        link = tmp_path / "via link"
        link.symlink_to(electron, target_is_directory=True)
        profile = link / "trial"
    else:
        profile = {"native": native, "electron": electron, "lowercase": apps / "variant1",
                   "child": native / "copy", "parent": apps}[selection]
    reject(profile, home)


def test_package_trial_checks_location_before_opening_the_worker(bundle, tmp_path):
    home = tmp_path / "disposable home"
    native, _ = layout(home)
    reject(native, home, bundle)


def test_direct_trial_cannot_publish_a_port_in_a_different_profile(tmp_path):
    home = tmp_path / "disposable home"
    native, _ = layout(home)
    native.mkdir(parents=True)
    reject(tmp_path / "copy", home, external_record=native / "backend.json")
    assert not list(native.iterdir())


@pytest.mark.parametrize("inside", [True, False])
def test_direct_trial_cannot_overlap_a_checkout(tmp_path, inside):
    outer = tmp_path / "outer"
    inner = outer / "inner"
    checkout, profile = (outer, inner) if inside else (inner, outer)
    (checkout / "worker/kernel_runtime").mkdir(parents=True)
    (checkout / "worker/kernel_runtime/worker_main.py").write_bytes(b"")
    reject(profile, tmp_path / "home", checkout=checkout)
