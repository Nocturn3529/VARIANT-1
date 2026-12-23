"""Stored folders stay unchanged until the user selects a new project."""

from pathlib import Path
from types import SimpleNamespace

import pytest

from chat_sessions import build_chat_sessions
from project_context import ProjectBindingError, chat_project_context, stored_project_binding


def test_metadata_does_not_resolve_a_stored_path(monkeypatch, tmp_path):
    import project_context

    root = str(tmp_path / "no lookup")
    with monkeypatch.context() as patch:
        patch.setattr(project_context.os.path, "realpath", lambda *_: pytest.fail("unexpected lookup"))
        record = stored_project_binding({"root": root})
    assert record == {"root": root, "name": "no lookup"}


@pytest.mark.parametrize("parent", [False, True])
def test_redirected_project_needs_a_new_selection(tmp_path, parent):
    project = tmp_path / "tree" / "sample"
    replacement = tmp_path / "other" / "sample"
    project.mkdir(parents=True)
    replacement.mkdir(parents=True)
    db = str(tmp_path / "sessions.db")
    service = build_chat_sessions(path=db)
    chat = service.create_session("Test")
    choice = service.set_project_snapshot(chat, str(project))
    root = project.parent if parent else project
    root.rename(tmp_path / "retained")
    try:
        root.symlink_to(replacement.parent if parent else replacement, target_is_directory=True)
    except OSError as exc:
        if getattr(exc, "winerror", None) != 1314:
            raise
        pytest.skip("the Windows account cannot create directory links")
    sessions = build_chat_sessions(path=db)
    host = SimpleNamespace(app_root=str(tmp_path), data_dir=str(tmp_path),
                           require_runtime=lambda: SimpleNamespace(sessions=sessions))
    saved = choice["project"]
    assert sessions.get_project(chat) == saved
    assert sessions.get_session(chat)["project"] == saved
    assert sessions.list_sessions()[0]["project"] == saved
    with pytest.raises(ProjectBindingError) as refused:
        chat_project_context(host, chat)
    assert refused.value.code == "project_root_unavailable"
    chosen = sessions.set_project_snapshot(chat, str(replacement))
    assert chosen["project_revision"] == choice["project_revision"] + 1
    assert Path(chat_project_context(host, chat).cwd).samefile(replacement)
