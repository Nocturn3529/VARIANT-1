"""Native runtime dependencies and persisted snapshot compatibility."""

from __future__ import annotations

import ast
from contextlib import closing
import json
from pathlib import Path
from runpy import run_path
import subprocess
import sys
import zlib

from packaging.utils import canonicalize_name


ROOT = Path(__file__).resolve().parents[2]
BACKEND = ROOT / "backend"
LOCK_GENERATOR = ROOT / "scripts" / "generate_backend_lock.py"
declared_requirements = run_path(str(LOCK_GENERATOR))["declared_requirements"]

REMOVED_FRAMEWORKS = {
    "langgraph", "langgraph-checkpoint", "langgraph-prebuilt", "langgraph-sdk",
    "langchain-core", "langchain-protocol", "langsmith",
}
KERNEL_DEPENDENCIES = {
    "ipython", "ipykernel", "jupyter-client", "jupyter-core", "pyzmq", "debugpy",
}
EXCLUDED_RUNTIME_DEPENDENCIES = KERNEL_DEPENDENCIES | {
    "traitlets", "comm", "nest-asyncio", "tornado", "matplotlib-inline",
    "jedi", "parso", "prompt-toolkit",
}


def _distribution_names(path):
    return {canonicalize_name(req.name) for req in declared_requirements(path)}


def test_removed_dependencies_are_absent_from_declared_inputs_and_locks():
    runtime = [BACKEND / "requirements.txt", BACKEND / "requirements.lock"]
    for path in runtime:
        names = _distribution_names(path)
        assert names and names.isdisjoint(REMOVED_FRAMEWORKS | EXCLUDED_RUNTIME_DEPENDENCIES), path
    for path in sorted(BACKEND.glob("requirements*.lock")):
        names = _distribution_names(path)
        assert names and names.isdisjoint(REMOVED_FRAMEWORKS | KERNEL_DEPENDENCIES), path


def test_requirements_guard_reads_package_names_and_ignores_prose(tmp_path):
    path = tmp_path / "requirements.txt"
    path.write_text(
        "# An ordinary comment mentioning IPython.\n"
        "LangGraph\nlangchain_core[example] >= 1\n"
        "sample @ https://fixture.invalid/example.whl#sha256=abc\n"
        'communication-kit; python_version >= "3.10"  # not comm\n',
        encoding="utf-8",
    )
    names = _distribution_names(path)
    assert names == {"langgraph", "langchain-core", "sample", "communication-kit"}
    assert names & REMOVED_FRAMEWORKS == {"langgraph", "langchain-core"}


def test_generator_emits_only_the_requested_distribution_closure(tmp_path):
    requirements = tmp_path / "requirements.txt"
    lock = tmp_path / "generated.lock"
    requirements.write_text("packaging\n", encoding="utf-8")
    subprocess.run(
        [sys.executable, str(LOCK_GENERATOR), "--requirements", str(requirements), "--output", str(lock)],
        check=True, capture_output=True, text=True, timeout=30,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    assert _distribution_names(lock) == {"packaging"}


def _framework_imports(source):
    names = set()
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.Import):
            names.update(alias.name.split(".")[0] for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
            names.add(node.module.split(".")[0])
    return {
        name for name in names
        if canonicalize_name(name) in REMOVED_FRAMEWORKS | {"langchain"}
        or name.startswith(("langchain_", "langgraph_"))
    }


def test_native_agent_engine_uses_no_removed_framework_imports():
    for path in sorted((BACKEND / "agent_engine").rglob("*.py")):
        assert not _framework_imports(path.read_text(encoding="utf-8-sig")), path


def test_framework_import_guard_distinguishes_imports_from_examples():
    source = (
        '# from langgraph import StateGraph\nexample = "import langchain"\n'
        "import json, langgraph.checkpoint as cp\n"
        "from langchain_core import messages\nfrom . import local_helper\n"
    )
    assert _framework_imports(source) == {"langgraph", "langchain_core"}


async def test_native_snapshot_api_persists_a_compressed_state_in_sqlite(tmp_path):
    from agent_engine import SnapshotBoundaryCommitter, SQLiteRunSnapshotStore
    from agent_engine.state import new_run_state

    store = SQLiteRunSnapshotStore(str(tmp_path / "snapshots.db"))
    state = new_run_state(source="chat", title="test", goal="persist", thread_id="thread", run_id="run")
    commit = SnapshotBoundaryCommitter(store)
    await commit("init", "prepare", state)
    assert store.load_head_sync("thread").cursor == commit.cursor
    with closing(store._connect()) as conn:
        assert conn.execute("PRAGMA journal_mode").fetchone()[0] == "wal"
        assert conn.execute("PRAGMA synchronous").fetchone()[0] == 2
        blob = conn.execute("SELECT state_blob FROM agent_snapshots WHERE thread_id = ?", ("thread",)).fetchone()[0]
    assert json.loads(zlib.decompress(blob)) == state
