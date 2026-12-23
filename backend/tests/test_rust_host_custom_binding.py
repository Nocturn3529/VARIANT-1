"""An imported custom credential must name the destination it authorizes."""

import json

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_credentials import FIRST, command, selected
from tests.test_rust_host_endpoints import discovery, send
from tests.test_rust_host_service_settings import check


pytestmark = pytest.mark.skipif(not BINARY, reason="requires a native Rust host")
NAME = "custom-fixture"


@pytest.mark.parametrize("record", ["unchanged", "moved", "unbound", "legacy", "mixed"])
def test_imported_custom_key_is_never_sent_to_a_changed_service(tmp_path, provider, discovery, selected, record):
    path = tmp_path / "config/llm_config.json"
    doc = json.loads(path.read_bytes())
    original = doc["cloud"]["custom_endpoints"][0]
    original["discover_models"] = True
    if record != "moved":
        original["base_url"] = discovery.base
    path.write_text(json.dumps(doc))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        command(ws, "set", "auth", NAME, key=FIRST)
        host.shutdown()
    doc = json.loads(path.read_bytes())
    cloud = doc["cloud"]
    rows = cloud["credential_pools"][NAME]
    assert rows[0]["base_url"] == original["base_url"]
    if record == "unbound":
        rows[0]["base_url"] = ""
    elif record == "moved":
        cloud["custom_endpoints"][0]["base_url"] = discovery.base
    elif record == "legacy":
        cloud.setdefault("keys", {})[NAME] = rows[0]["secret"]
        del cloud["credential_pools"][NAME]
    elif record == "mixed":
        rows.append({**rows[0], "id": "legacy-unbound", "base_url": ""})
    path.write_text(json.dumps(doc))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        assert not discovery.calls and not discovery.posts
        connection = check(ws, NAME)
        saved = next(r for r in send(ws, "list", "saved") if r["id"] == NAME)
        probe = send(ws, "validate", "check", endpoint=saved)
        submit(ws, sid, "trial", "synthetic request")
        if record == "unchanged":
            assert connection["state"] == "ready" and probe["ok"]
            assert finish(ws, sid, "trial") == "OK"
            assert discovery.calls == [("/v1/models", "Bearer " + FIRST, None, None)] * 2
            assert discovery.posts == ["Bearer " + FIRST]
        else:
            assert not discovery.calls and not discovery.posts
            assert connection["state"] == "unavailable" and not probe["ok"]
            frame(ws, "chat:rejected", ticket_id="trial")
        host.shutdown()
    assert path.read_bytes() == before and not provider.calls
    if record != "unchanged":
        assert not discovery.calls and not discovery.posts
