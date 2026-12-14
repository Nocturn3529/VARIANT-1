"""Exercise the authenticated handoff from a real Python session to native tools."""

import json

import pytest

from tests.test_rust_host import frame, provider, submit
from tests.test_rust_host_continuity import command, release
from tests.test_rust_host_profile_handoff import open_profile, pytestmark


def seed(profile, provider, monkeypatch, *, close=True):
    config = profile / "config/llm_config.json"
    document = json.loads(config.read_bytes())
    document["action_surface"]["kernel"]["checkpoint"].update(enabled=True, restore_on_boot=True)
    config.write_text(json.dumps(document))
    marker = profile / "observed"
    with open_profile(profile, "adapter", monkeypatch) as (ws, session):
        sid = session["id"]
        provider.tool = {"category": "build", "code":
            f"with open({str(marker)!r},'a') as f: f.write('x')\n"
            "del f\nnumber = {'saved': 41}\nprint(number['saved'])"}
        submit(ws, sid, "seed", "Save the fixture.")
        run = frame(ws, "start", ticket_id="seed")["run_id"]
        done = frame(ws, "done", run_id=run, durable=True)
        frame(ws, "run:settled", run_id=run)
        assert done["status"] == "ok", done["text"]
        assert marker.read_text() == "x"
        if close:
            release(ws, sid, 1)
    return sid, marker


@pytest.mark.parametrize("close", [True, False], ids=["release", "shutdown"])
def test_native_sees_python_checkpoint_after_clean_close(tmp_path, provider, monkeypatch, close):
    sid, marker = seed(tmp_path, provider, monkeypatch, close=close)
    calls = len(provider.calls)
    with open_profile(tmp_path, "native", monkeypatch) as (ws, session):
        assert session["id"] == sid
        saved = command(ws, sid, "continuity.get")
        outcome = saved["latest_checkpoint"]
        assert outcome["status"] == "captured", outcome
        assert outcome["boundary"] == ("operator_release" if close else "backend_shutdown")
        assert outcome["runtime_chat_id"] == sid and outcome["kernel_generation"] == 1
        assert outcome["capsule_ref"] == saved["latest_capsule"]["capsule_ref"]
        assert saved["latest_recoverable_checkpoint"]["evidence_ref"] == outcome["evidence_ref"]
        assert marker.read_text() == "x" and len(provider.calls) == calls
