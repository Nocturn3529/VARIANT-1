from pathlib import Path
import shutil
import subprocess
import sys

import pytest

from tests import REPO_ROOT as ROOT


SCRIPT = ROOT / "scripts/ci/verify-worker-data.py"


@pytest.fixture
def fixture_check(tmp_path):
    script = tmp_path / "scripts/ci" / SCRIPT.name
    script.parent.mkdir(parents=True)
    shutil.copyfile(SCRIPT, script)
    worker_root = tmp_path / "worker"
    package = worker_root / "kernel_runtime"
    package.mkdir(parents=True)
    (package / "__init__.py").touch()
    (package / "runtime_profile.py").write_text(
        """from types import SimpleNamespace
DATA_RUNTIME_PROFILE = 'data.test'
def runtime_profile(name):
    assert name == DATA_RUNTIME_PROFILE
    return SimpleNamespace(profile_id=name, digest='fixture-digest',
        packages={'sample_b': '2', 'sample_a': '1'}, to_dict=lambda: {'profile': name})
def validate_profile_document(doc):
    assert doc == {'profile': DATA_RUNTIME_PROFILE}
    import os
    if os.environ.get("INVALID_PINS"):
        raise RuntimeError("metadata-sensitive-marker")
""", encoding="utf8")
    (worker_root / "sample_a.py").write_text(
        """from pathlib import Path
import sys, os
assert sys.flags.isolated and sys.dont_write_bytecode
assert Path.cwd().samefile(os.environ["MPLCONFIGDIR"])
assert not os.environ.get("MATPLOTLIBRC")
assert os.environ.get("MPLBACKEND") == "Agg"
__version__ = "1"
""", encoding="utf8")
    sample = worker_root / "sample_b.py"
    sample.write_text('__version__ = "2"\n', encoding="utf8")

    def run():
        return subprocess.run(
            [sys.executable, "-I", "-B", str(script)],
            cwd=tmp_path, capture_output=True, text=True, check=False,
        )

    return sample, run


def test_source_install_checks_metadata_then_imports_the_exact_roster(fixture_check, monkeypatch):
    monkeypatch.setenv("MATPLOTLIBRC", "fixture-only")
    _, verify = fixture_check
    result = verify()
    assert result.returncode == 0, result.stderr
    assert result.stdout.splitlines() == [
        "Checking data.test dependency versions",
        "Checking sample_a 1",
        "Checking sample_b 2",
        "Verified data.test fixture-digest",
    ]


def test_source_install_stops_before_loading_a_mismatched_profile(fixture_check, monkeypatch):
    monkeypatch.setenv("INVALID_PINS", "1")
    _, verify = fixture_check
    result = verify()
    assert result.returncode != 0
    assert "sample_a" not in result.stdout
    assert "metadata-sensitive-marker" not in result.stderr


@pytest.mark.parametrize("body", [
    '__version__ = "3"',
    'raise ImportError("fixture-sensitive-extension-error")',
    'pass',
])
def test_source_install_refuses_broken_packages_without_echoing_diagnostics(fixture_check, body):
    sample, verify = fixture_check
    sample.write_text(body, encoding="utf8")
    result = verify()
    assert result.returncode != 0
    assert "Checking sample_b 2" in result.stdout
    assert "Verified" not in result.stdout
    assert "fixture-sensitive-extension-error" not in result.stderr


def test_only_setup_runs_the_data_verifier_after_dependencies():
    setup = (ROOT / "scripts/dev/setup-worker.js").read_text(encoding="utf8")
    assert setup.count(SCRIPT.name) == 1
    assert setup.index("'install', '-r', depsFile") < setup.index(
        "run(venvPy, ['-I', '-B', path.join('scripts', 'ci', 'verify-worker-data.py')])"
    ) < setup.index("'playwright', 'install'")
    runner = (ROOT / "scripts/tests/test-python.js").read_text(encoding="utf8")
    assert SCRIPT.name not in runner
