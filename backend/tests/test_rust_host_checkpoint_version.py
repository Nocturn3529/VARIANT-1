"""Check that an incompatible interpreter never silently replays a saved notebook."""

from tests.test_rust_host import frame, inventory, native_session, provider, running, submit
from tests.test_rust_host_continuity import command, execute, pytestmark


def test_patch_change_stops_before_admission_and_explains_how_to_start_empty(tmp_path, provider):
    marker = tmp_path / "original-effect"
    seed = (
        "import platform\nplatform.python_version = lambda: '3.13.999'\n"
        f"written = open({str(marker)!r}, 'a').write('x')\nvalue = 42\nprint(value)"
    )
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        command(ws, chat, "continuity.set", restore_on_boot=True, expected_revision=0)
        assert execute(ws, provider, chat, "save", seed) == "42"
        assert marker.read_text() == "x"
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        saved = command(ws, chat, "continuity.get")["latest_checkpoint"]
        assert saved["status"] == "captured"
        provider.tool = {"code": f"open({str(marker)!r}, 'a').write('!')"}
        submit(ws, chat, "blocked", "Use the notebook.")
        run = frame(ws, "start", ticket_id="blocked")["run_id"]
        done = frame(ws, "done", run_id=run, durable=True, status="error")
        frame(ws, "run:settled", run_id=run)
        state = command(ws, chat, "continuity.get")
        failed = state["latest_auto_restore"]
        assert failed["status"] == "failed"
        assert failed["reason"] == "auto_restore_interpreter_mismatch"
        assert failed["checkpoint_evidence_ref"] == saved["evidence_ref"]
        assert state["latest_checkpoint"] == saved
        assert not state.get("restore_candidate")
        assert not inventory(ws) and marker.read_text() == "x" and len(provider.calls) == 3
        text = done["text"]
        assert "cell did not run" in text and "checkpoint" in text and "Python version" in text, text
        assert "Context → Python" in text and "automatic restore" in text
        assert "3.13.999" not in text and str(marker) not in text
        command(ws, chat, "continuity.set", checkpoint_enabled=False, restore_on_boot=False,
                expected_revision=1)
        assert execute(ws, provider, chat, "fresh", "print('value' in globals())") == "False"
        assert marker.read_text() == "x" and len(provider.calls) == 5
