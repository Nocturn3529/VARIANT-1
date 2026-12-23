"""The default pytest process must never construct services on real VARIANT-1 data."""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys

import pytest

from tests import REPO_ROOT, TEST_ROOT


def _contains(parent: Path, child: Path) -> bool:
    try:
        child.relative_to(parent)
        return True
    except ValueError:
        return False


def test_pytest_runtime_roots_are_isolated_before_collection():
    project = REPO_ROOT
    worker_root = project / "worker"
    runtime_root = Path(os.environ["VARIANT1_TEST_RUNTIME_ROOT"]).resolve()
    data_dir = Path(os.environ["VARIANT1_DATA_DIR"]).resolve()
    config_dir = Path(os.environ["VARIANT1_CONFIG"]).resolve()

    assert _contains(runtime_root, data_dir)
    assert _contains(data_dir, config_dir)
    for protected in (
        (project / "data").resolve(),
        (worker_root / "data").resolve(),
        (project / "config").resolve(),
    ):
        assert not _contains(protected, data_dir)
        assert not _contains(protected, config_dir)

    settings = Path(os.environ["VARIANT1_LLM_CONFIG"]).resolve()
    shipped = project / "config" / "llm_config.default.json"
    assert settings.parent == config_dir and not settings.samefile(shipped)
    assert settings.read_bytes() == shipped.read_bytes()


@pytest.mark.parametrize("linked_dir", ["data", "config"])
def test_supplied_root_cannot_seed_settings_through_an_external_directory_link(tmp_path, linked_dir):
    root = tmp_path / "runner"
    outside = tmp_path / "outside"
    data = root / "variant1-data"
    link = data if linked_dir == "data" else data / "config"
    settings = outside / "config" / "llm_config.json" if linked_dir == "data" else outside / "llm_config.json"
    link.parent.mkdir(parents=True)
    settings.parent.mkdir(parents=True)
    settings.write_bytes(b"keep original settings")
    try:
        link.symlink_to(outside, target_is_directory=True)
    except OSError as exc:
        if os.name != "nt":
            raise
        if exc.winerror != 1314:
            raise
        import _winapi
        _winapi.CreateJunction(str(outside), str(link))

    result = subprocess.run(
        [sys.executable, "-I", "-B", str(TEST_ROOT / "conftest.py")],
        env={**os.environ, "VARIANT1_TEST_RUNTIME_ROOT": str(root)},
        capture_output=True, text=True, timeout=10,
    )
    assert result.returncode != 0
    assert "outside its test runtime root" in result.stderr
    assert settings.read_bytes() == b"keep original settings"
