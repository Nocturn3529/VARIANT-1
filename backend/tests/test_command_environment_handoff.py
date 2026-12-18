"""Host-only settings stay private when a profile returns to Python execution."""

import os
from pathlib import Path
import sys

import pytest

import shell_tool
from execution_hosts import command_environment, local, native, service
from tests.test_execution_hosts import _owner, _page_text, _runtime


PRIVATE = {
    "VARIANT1_SECRETSTORE_KEY": "synthetic-key-path",
    "Variant1_Rust_Kernel_Supervisor": "synthetic-selector",
    "VARIANT1_RUST_GOOGLE_OAUTH_CLIENT": "synthetic-client-path",
}
ORDINARY = {"TOOL_FIXTURE": "ordinary", "VARIANT1_RUSTIC": "untouched"}
CHILD = """
import os
names = {name.upper() for name in os.environ}
assert 'VARIANT1_SECRETSTORE_KEY' not in names
assert not any(name.startswith('VARIANT1_RUST_') for name in names)
assert os.environ['TOOL_FIXTURE'] == 'ordinary'
assert os.environ['VARIANT1_RUSTIC'] == 'untouched'
print('environment-ok')
"""


def test_parent_settings_and_overrides_are_filtered_at_execution_boundaries(monkeypatch):
    parent = {**PRIVATE, **ORDINARY}
    monkeypatch.setattr(os, "environ", parent)
    overrides = {"variant1_secretstore_key": "synthetic-delta", "VARIANT1_RUST_EXTRA": "extra"}
    expected = {**ORDINARY, "PYTHONIOENCODING": "utf-8"}
    assert local.inherited_environment(overrides) == expected
    assert command_environment.helper_environment() == {
        **ORDINARY, "NoDefaultCurrentDirectoryInExePath": "1",
    }
    assert native._spec(["fixture"], ".", {**parent, **overrides})["env"] == ORDINARY
    assert parent == {**PRIVATE, **ORDINARY}


def test_direct_python_child_only_sees_ordinary_variables(monkeypatch, tmp_path):
    monkeypatch.setattr(local, "selected_library", lambda: None)
    environment = {**ORDINARY, **PRIVATE}
    result = local.run_bounded_child(
        [sys.executable, "-I", "-B", "-S", "-c", CHILD],
        cwd=str(tmp_path), env=environment, timeout=10,
    )
    assert result.returncode == 0 and result.stdout.strip() == b"environment-ok"
    assert environment == {**ORDINARY, **PRIVATE}


@pytest.mark.parametrize("resolve", [shell_tool.resolve_cwd, service._cwd])
@pytest.mark.parametrize("private", list(PRIVATE))
def test_command_paths_do_not_substitute_host_only_settings(monkeypatch, tmp_path, resolve, private):
    root = tmp_path.resolve()
    monkeypatch.chdir(root)
    monkeypatch.setattr(shell_tool, "shell_cwd_candidates", lambda: [str(root)])
    monkeypatch.setattr(os, "environ", {**PRIVATE, "LOCAL_FIXTURE": str(root)})
    references = ["$" + private, "$" + "{" + private + "}"]
    if os.name == "nt":
        references.append("%" + private + "%")
    for reference in references:
        raw = os.path.join("$LOCAL_FIXTURE", reference)
        with pytest.raises((shell_tool.tools.ToolError, service.ExecutionValidationError)) as exc:
            resolve(raw)
        assert PRIVATE[private] not in str(exc.value)
        literal = root / reference
        literal.mkdir()
        assert Path(resolve(raw)) == literal


@pytest.mark.parametrize("kind", ["process", "terminal", "pipe"])
def test_legacy_execution_does_not_persist_host_overrides(monkeypatch, tmp_path, kind):
    monkeypatch.setattr(local, "selected_library", lambda: None)
    runtime = _runtime(tmp_path)
    settings = {**ORDINARY, **PRIVATE}
    argv = [sys.executable, "-I", "-B", "-S", "-u", "-c", CHILD]
    params = {"owner": _owner(), "cwd": str(tmp_path), "environment": settings}
    try:
        with monkeypatch.context() as patch:
            patch.setattr(os, "environ", {**PRIVATE, "HOST_FIXTURE": "present"})
            if kind == "process":
                start = runtime.processes.start(argv, **params)
                done = runtime.processes.wait(start.process_id, condition="exit", timeout=10)
                assert dict(done.recipe.environment) == ORDINARY
                page = runtime.processes.logs(start.process_id)
            else:
                start = runtime.terminals.open(
                    profile="custom", argv=argv, force_pipe_fallback=kind == "pipe", **params,
                )
                done = runtime.terminals.wait(start.terminal_id, timeout=10)
                page = runtime.terminals.read(start.terminal_id)
            assert not done.live and done.exit_code == 0
            text = _page_text(page).strip()
            if kind == "terminal" and os.name == "nt":
                # ConPTY emits terminal controls around the child output.
                assert "environment-ok" in text
            else:
                assert text == "environment-ok"
    finally:
        runtime.shutdown()
    assert settings == {**ORDINARY, **PRIVATE}
    databases = list((tmp_path / "runtime").rglob("*.sqlite3*"))
    assert databases
    for path in databases:
        data = path.read_bytes()
        assert all(marker.encode() not in data for marker in PRIVATE.values())


@pytest.mark.parametrize("private", list(PRIVATE))
def test_file_and_project_expansion_preserves_literal_host_names(monkeypatch, tmp_path, private):
    from file_paths import effective_path, normalize_path
    from project_context import _input_path

    root = tmp_path.resolve()
    key = "$" + "{" + private + "}"
    reference = os.path.join("$LOCAL_FIXTURE", key)
    target = root / key
    target.mkdir()
    alternate = root / PRIVATE[private]
    alternate.mkdir()
    monkeypatch.setattr(os, "environ", {**PRIVATE, "LOCAL_FIXTURE": str(root)})
    for convert in (normalize_path, effective_path, _input_path):
        assert Path(convert(reference)) == target
        assert Path(convert(str(target))) == target
        assert Path(convert("$LOCAL_FIXTURE")) == root


def test_patch_review_uses_the_same_literal_path_as_file_tools(tmp_path, monkeypatch):
    from types import SimpleNamespace
    from coding.service import CodingRuntime

    root = tmp_path.resolve()
    marker = "$VARIANT1_RUST_GOOGLE_OAUTH_CLIENT"
    target = root / marker
    target.touch()
    current = SimpleNamespace(head_oid="same", fingerprint="changed")
    runtime = SimpleNamespace(
        process=SimpleNamespace(status=lambda *args, **kwargs: current),
        review=SimpleNamespace(start=lambda repo, **options: options),
        _review_observation_token=CodingRuntime._review_observation_token,
    )
    monkeypatch.setattr(os, "environ", {**PRIVATE, "LOCAL_FIXTURE": str(root)})
    before = {"repository_id": "repo", "root": str(root), "head_oid": "same"}
    for path in (str(target), os.path.join("$LOCAL_FIXTURE", marker)):
        result = CodingRuntime.finish_review_observation_detailed(
            runtime, before, tool="apply_patch", arguments={"changes": [{"path": path}]},
        )
        assert result["review"]["paths"] == (f":(literal){marker}",)
