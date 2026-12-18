"""A transferred project blocks delivery until the user chooses a local folder."""

import pytest

from tests.test_rust_host import BINARY, finish, frame, provider, running, submit
from tests.test_rust_host_project_rebind import choose, seed
from tests.test_rust_host_release_handoff import current


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_foreign_project_rejects_a_turn_without_delivery_or_implicit_resend(tmp_path, provider, mode):
    sid = seed(tmp_path)
    local = tmp_path / "New local folder"
    local.mkdir()
    with running(tmp_path, mode=mode) as host, host.ws() as ws:
        before = current(ws)
        assert before["id"] == sid
        message = "Keep this draft for a later decision"
        submit(ws, sid, "blocked", message)
        reply = frame(ws, "chat:rejected", ticket_id="blocked", session_id=sid)
        assert reply["error"] == "project_rebind_required"
        assert reply["text"] == "Choose a local folder in Manage chat before sending a message."
        assert current(ws)["messages"] == before["messages"]
        assert not provider.calls

        assert choose(ws, sid, local, expected_project_revision=1)["ok"]
        after = current(ws)
        assert after["project_revision"] == 2 and after["messages"] == before["messages"]
        assert not provider.calls

        submit(ws, sid, "explicit", message)
        assert finish(ws, sid, "explicit") == "Answer from test-A"
        assert len(provider.calls) == 1
        assert [row["text"] for row in current(ws)["messages"] if row["role"] == "user"] == [message]
        host.shutdown()
