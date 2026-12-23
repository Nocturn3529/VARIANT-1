"""Native source startup and CPython worker dependency boundaries."""

import ast
from importlib.util import resolve_name
from pathlib import Path
from runpy import run_path
import sys

from packaging.requirements import Requirement
from packaging.utils import canonicalize_name
import pytest

from kernel_runtime.runtime_profile import DATA_RUNTIME_PROFILE, runtime_profile

from tests import REPO_ROOT as ROOT, WORKER_ROOT


LOCKS = ("requirements-build.lock", "requirements-worker-build.lock")
GENERATOR = run_path(str(ROOT / "scripts/dev/generate_worker_lock.py"))
PROFILE = runtime_profile(DATA_RUNTIME_PROFILE)


def _active(requirements, platform):
    selected = {}
    for req in requirements:
        if req.marker and not req.marker.evaluate({"sys_platform": platform}):
            continue
        name = canonicalize_name(req.name)
        assert not req.url and name not in selected
        selected[name] = req
    return selected


def _source_pins(platform):
    raw = (WORKER_ROOT / "requirements-native-source.txt").read_text(encoding="utf-8")
    lines = [s.strip() for s in raw.splitlines() if s.strip() and not s.startswith("#")]
    assert lines[:2] == [f"-c {lock}" for lock in LOCKS]
    deps = _active(map(Requirement, lines[2:]), platform)
    assert all(not r.specifier and not r.extras for r in deps.values())
    pins = _active(
        (r for lock in LOCKS for r in GENERATOR["declared_requirements"](WORKER_ROOT / lock)),
        platform,
    )
    result = {}
    for name in deps:
        assert name in pins, f"Missing constraint for {name} on {platform}"
        assert len(pins[name].specifier) == 1
        (pin,) = pins[name].specifier
        assert pin.operator == "==" and "*" not in pin.version
        result[name] = pin.version
    return result


@pytest.mark.parametrize("platform, lock", [
    ("darwin", "requirements-macos-arm64.lock"),
    ("linux", "requirements-linux-x86_64.lock"),
    ("win32", "requirements.lock"),
])
def test_source_dependencies_are_pinned_for_each_platform(platform, lock):
    source = _source_pins(platform)
    for profile in (runtime_profile(), PROFILE):
        assert profile.packages.items() <= source.items()
    assert ("tzdata" in source) == (platform == "win32")
    assert set(source) - {"tzdata"} == set(_source_pins("linux"))
    full = _active(GENERATOR["declared_requirements"](WORKER_ROOT / lock), platform)
    assert source.keys() <= full.keys()
    for name, version in source.items():
        assert str(full[name].specifier) == f"=={version}"
    browser = GENERATOR["declared_requirements"](WORKER_ROOT / "requirements-native-browser.txt")
    for name, req in _active(browser, platform).items():
        assert str(req.specifier) == str(full[name].specifier)
    assert {"playwright", "edge-tts"}.isdisjoint(source)


def test_browser_requirements_match_the_playwright_dependency_tree():
    declared = GENERATOR["declared_requirements"](WORKER_ROOT / "requirements-native-browser.txt")
    browser = _active(declared, sys.platform)
    resolved = GENERATOR["resolve_installed"]([Requirement("playwright")])
    assert browser.keys() == resolved.keys()
    for name, (version, _) in resolved.items():
        assert str(browser[name].specifier) == f"=={version}"
        assert not browser[name].extras and not browser[name].marker


def test_edge_dependencies_are_pinned_by_the_worker_constraints():
    declared = GENERATOR["declared_requirements"](WORKER_ROOT / "requirements-worker-build.lock")
    worker = _active(declared, sys.platform)
    resolved = GENERATOR["resolve_installed"]([Requirement("edge-tts")])
    for name, (version, _) in resolved.items():
        assert str(worker[name].specifier) == f"=={version}"


def test_source_dependencies_match_the_data_profile_closure():
    direct = [Requirement(f"{name}=={pin}") for name, pin in PROFILE.packages.items()]
    resolved = GENERATOR["resolve_installed"](direct)
    assert _source_pins(sys.platform) == {name: version for name, (version, _) in resolved.items()}


def _imports(path, package):
    for node in ast.walk(ast.parse(path.read_text(encoding="utf-8-sig"))):
        if isinstance(node, ast.Import):
            yield from (alias.name for alias in node.names)
        elif isinstance(node, ast.ImportFrom):
            module = resolve_name("." * node.level + (node.module or ""), package)
            if module == "kernel_runtime":
                yield from (f"{module}.{alias.name}" for alias in node.names)
            else:
                yield module


def test_worker_and_setup_imports_are_available_without_the_server():
    inputs = (WORKER_ROOT / "worker_sources.txt").read_text(encoding="utf-8").splitlines()
    files = [Path(name) for name in inputs if name.endswith(".py")]
    local = {".".join(path.with_suffix("").parts) for path in files}
    local.update({"source_manifest", "worker_entry"})
    paths = {
        WORKER_ROOT / path: path.parent.name for path in files
        if path.name not in {"worker_bundle.py", "worker_freeze.py", "worker_notices.py", "speech_worker.py"}
    }
    paths[ROOT / "rust/dev-launcher/src/worker.py"] = ""
    paths[ROOT / "scripts/ci/verify-worker-data.py"] = ""
    for path, package in paths.items():
        for module in _imports(path, package):
            if module in local or module.split(".")[0] in sys.stdlib_module_names:
                continue
            if path.name == "native_worker.py" and module == "pip._internal.cli.main":
                continue
            assert module.split(".")[0] in PROFILE.packages, (path, module)
