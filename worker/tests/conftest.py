"""Shared pytest configuration for VARIANT-1 integration tests."""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
from pathlib import Path

# Pytest creates tmp_path directories with mode 0o700. Some managed Windows
# environments then deny the creating process access, so relax only that mode.
if os.name == "nt":
    try:
        import _pytest.pathlib as _pytest_pathlib

        _orig_mkdir = _pytest_pathlib.os.mkdir

        def _mkdir_readable(path, mode=0o777, *args, **kwargs):
            if mode == 0o700:
                mode = 0o755
            return _orig_mkdir(path, mode, *args, **kwargs)

        _pytest_pathlib.os.mkdir = _mkdir_readable
    except Exception:
        pass

# The worker imports its modules as top-level modules.
_WORKER_ROOT = Path(__file__).resolve().parent.parent
_PROJECT = _WORKER_ROOT.parent
if str(_WORKER_ROOT) not in sys.path:
    sys.path.insert(0, str(_WORKER_ROOT))


# Construct an isolated data/config root before test collection.
# The Node runner and direct pytest invocations both
# use a system-temp root outside source-control/indexer reach.
_supplied_test_root = str(os.environ.get("VARIANT1_TEST_RUNTIME_ROOT") or "").strip()
_owns_test_root = not bool(_supplied_test_root)
_TEST_RUNTIME_ROOT = Path(
    _supplied_test_root
    or tempfile.mkdtemp(prefix="variant1-pytest-runtime-")
).resolve()
_TEST_DATA_DIR = (_TEST_RUNTIME_ROOT / "variant1-data").resolve()
_TEST_CONFIG_DIR = (_TEST_DATA_DIR / "config").resolve()
if (not _TEST_DATA_DIR.is_relative_to(_TEST_RUNTIME_ROOT)
        or not _TEST_CONFIG_DIR.is_relative_to(_TEST_DATA_DIR)):
    raise RuntimeError("pytest data or config resolves outside its test runtime root")

_PATH_OVERRIDE_VARS = (
    "VARIANT1_AGENT_SNAPSHOT_DB",
    "VARIANT1_AGENT_SNAPSHOT_DIR",
    "VARIANT1_AUTOMATIONS",
    "VARIANT1_BROWSER_FABRIC_DB",
    "VARIANT1_BROWSER_PROFILE_ROOT",
    "VARIANT1_CODING_DB",
    "VARIANT1_CODING_WORKTREE_ROOT",
    "VARIANT1_CONVERSATION_DB",
    "VARIANT1_DESKTOP_FABRIC_DB",
    "VARIANT1_EXECUTION_DB",
    "VARIANT1_MESSAGING_CONFIG",
    "VARIANT1_PATCH_JOURNAL_DIR",
    "VARIANT1_TOOLS_CONFIG",
    "VARIANT1_TRACE_PATH",
    "VARIANT1_WORK_DB",
    "VARIANT1_WORKSPACE_DB",
)
for _name in _PATH_OVERRIDE_VARS:
    os.environ.pop(_name, None)
os.environ["VARIANT1_TEST_RUNTIME_ROOT"] = str(_TEST_RUNTIME_ROOT)
os.environ["VARIANT1_DATA_DIR"] = str(_TEST_DATA_DIR)
os.environ["VARIANT1_CONFIG"] = str(_TEST_CONFIG_DIR)

# R2.c: never touch the developer secretstore key during pytest.
_TEST_SECRETSTORE_KEY = (_TEST_RUNTIME_ROOT / "secretstore.key").resolve()
os.environ["VARIANT1_SECRETSTORE_KEY"] = str(_TEST_SECRETSTORE_KEY)


def _contains(parent: Path, child: Path) -> bool:
    try:
        child.relative_to(parent)
        return True
    except ValueError:
        return False


for _protected in (
    (_PROJECT / "data").resolve(),
    (_WORKER_ROOT / "data").resolve(),
    (_PROJECT / "config").resolve(),
):
    if _contains(_protected, _TEST_DATA_DIR) or _contains(
        _protected, _TEST_CONFIG_DIR
    ):
        raise RuntimeError(
            "pytest VARIANT-1 runtime root overlaps development state: "
            f"{_protected}"
        )

_SHIPPED_SETTINGS = _PROJECT / "config" / "llm_config.default.json"
_TEST_CONFIG_DIR.mkdir(parents=True, exist_ok=True)
_TEST_SETTINGS = _TEST_CONFIG_DIR / "llm_config.json"
if _TEST_SETTINGS.resolve().parent != _TEST_CONFIG_DIR:
    raise RuntimeError("pytest LLM settings must be inside the test config directory")
if _TEST_SETTINGS.exists() and _TEST_SETTINGS.samefile(_SHIPPED_SETTINGS):
    raise RuntimeError("pytest cannot use the shipped settings as its writable config")
# Node seeds the fresh directory before starting Python. Direct pytest uses
# the same defaults, including when its caller reuses a disposable test root.
if not _TEST_SETTINGS.is_file() or _TEST_SETTINGS.read_bytes() != _SHIPPED_SETTINGS.read_bytes():
    with tempfile.TemporaryDirectory(dir=_TEST_CONFIG_DIR) as _seed_dir:
        _seed_path = Path(_seed_dir) / "llm_config.json"
        shutil.copyfile(_SHIPPED_SETTINGS, _seed_path)
        os.replace(_seed_path, _TEST_SETTINGS)
os.environ["VARIANT1_LLM_CONFIG"] = str(_TEST_SETTINGS)


def pytest_sessionfinish(session, exitstatus):
    del session, exitstatus
    if _owns_test_root:
        shutil.rmtree(_TEST_RUNTIME_ROOT, ignore_errors=True)

FIXTURES = Path(__file__).resolve().parent / "fixtures"


def load_fixture(*parts: str) -> str:
    """Read a UTF-8 fixture under tests/fixtures/."""
    return FIXTURES.joinpath(*parts).read_text(encoding="utf-8")
