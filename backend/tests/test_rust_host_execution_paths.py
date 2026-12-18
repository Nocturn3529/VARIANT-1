from contextlib import closing
import json
from pathlib import Path
import sys

import psutil
import pytest

from artifacts import ContentAddressedArtifactStore
from coding import CodingRepository
from execution_hosts import ExecutionRepository
from execution_hosts.storage_ownership import StorageOwnership
from tests import test_rust_host as native


pytestmark = pytest.mark.skipif(not native.BINARY, reason="requires the Rust host executable")


def test_execution_paths_and_explicit_cwd_after_project_removal(tmp_path, monkeypatch):
    project = tmp_path / "former project"
    alternate = tmp_path / "new project"
    project.mkdir()
    alternate.mkdir()
    selectors = {
        "VARIANT1_EXECUTION_DB": str(tmp_path / "selected" / "run.db"),
        "VARIANT1_CODING_DB": str(tmp_path / "other" / "coding.db"),
        "VARIANT1_CODING_WORKTREE_ROOT": str(tmp_path / "trees"),
    }
    original = native.environment
    monkeypatch.setattr(native, "environment", lambda profile, owner: {
        **original(profile, owner), **selectors,
    })
    with native.running(tmp_path, mode="native") as host:
        with pytest.raises(OSError):
            StorageOwnership(*selectors.values())
        assert not (tmp_path / "data/execution/execution.sqlite3").exists()
        assert not (tmp_path / "data/coding/coding.sqlite3").exists()
        with host.ws() as ws:
            chat = native.native_session(ws)
            ws.send(json.dumps({"type": "chat:project:set", "chat_id": chat,
                                "root": str(project), "request_id": "choose"}))
            native.frame(ws, "chat:project:result", chat_id=chat, request_id="choose", ok=True)
            project.rmdir()
            command = [sys.executable, "-I", "-c", "import time;time.sleep(30)"]
            for kind, args in (("process:start", {"command": command}),
                               ("terminal:open", {"argv": command, "force_pipe_fallback": True})):
                for cwd in ("", "../new project"):
                    result = native.execution(ws, chat, kind, cwd=cwd, outcome="rejected", **args)
                    assert result["reason_code"] == "execution_project_unavailable"
            attempt = {key: str(tmp_path / "untrusted" / key) for key in selectors}
            process = native.execution(ws, chat, "process:start", command=command, cwd=str(alternate),
                                       environment=attempt)
            terminal = native.execution(ws, chat, "terminal:open", argv=command, cwd=str(alternate),
                                        force_pipe_fallback=True)
            assert Path(process["recipe"]["cwd"]).samefile(alternate)
            assert Path(terminal["cwd"]).samefile(alternate)
            children = [psutil.Process(row["pid"]) for row in (process, terminal)]
        host.shutdown()
    assert all(not child.is_running() for child in children)
    assert not (tmp_path / "untrusted").exists()
    with closing(StorageOwnership(*selectors.values())) as paths:
        artifacts = ContentAddressedArtifactStore(str(tmp_path / "test-artifacts"))
        db = ExecutionRepository(path=paths.execution, artifact_store=artifacts)
        assert not db.get_process(process["id"]).live
        assert not db.get_terminal(terminal["id"]).live
        assert not CodingRepository(path=paths.coding).list_repositories()
