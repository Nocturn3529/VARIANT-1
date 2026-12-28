"""Main-window review and guarded editing of fixed custom model destinations."""

import json
import re

import pytest

from tests.host.test_host import BINARY, frame, native_session, provider, running
from tests.host.test_credentials import FIRST, SECOND, PROVISION, command, options, safe, selected
from tests.models.test_endpoints import configure, discovery, new_chat, send


pytestmark = pytest.mark.skipif(not BINARY, reason="requires native Rust host")
PREFIX = "cloud:custom-endpoint:"
BASE = "https://models.example.invalid/rack/v1"
FORM = dict(name="Studio Rack", base_url=BASE, model="rack-model", context_length=8192)


def request(ws, name, kind, rid, data=None, *, refuse=False):
    ws.send(json.dumps({"type": PREFIX + name, "request_id": rid, **(data or {})}))
    reply = safe(frame(ws, PREFIX + ("error" if refuse else kind), request_id=rid, operation=name))
    if refuse:
        assert set(reply) == {"type", "operation", "request_id", "error"} and reply["error"]
    return reply


def review(ws):
    result = request(ws, "review", "reviewed", "inspect")
    assert result["guarded_controls"] is True
    assert re.fullmatch("[a-f0-9]{64}", result["revision"])
    return result


def change(ws, view, action, rid="change", *, refuse=False, **data):
    message = dict(expected_revision=view["revision"], approved=True, action=action)
    message.update(data)
    reply = request(ws, "apply", "applied", rid, message, refuse=refuse)
    if not refuse:
        assert reply["action"] == action and set(reply) == {
            "type", "operation", "request_id", "id", "base_url", "action"
        }
        safe(frame(ws, "config"))
    return reply


def item(view, name):
    return next(row for row in view["items"] if row["id"] == name)


def test_discovery_rejects_stale_credential_and_wrong_owner_before_contact(tmp_path, selected, provider, discovery):
    path, _ = configure(tmp_path, provider)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            native_session(ws)
            native_session(other)
            form = {**FORM, "base_url": discovery.base}
            ident = change(ws, review(ws), "create", endpoint=form)["id"]
            target = dict(id=ident, base_url=discovery.base)
            change(ws, review(ws), "set_key", **target, key=FIRST)
            view = review(ws)
            assert item(view, ident)["guarded_discovery"]
            endpoint = dict(**target, name=form["name"], model=form["model"], discover_models=True)
            approved = dict(endpoint=endpoint, approved=True, expected_revision=view["revision"])
            before = path.read_bytes()
            for sock, rid, payload in (
                (other, "owner", approved),
                (ws, "decline", {**approved, "approved": False}),
                (ws, "model", {**approved, "endpoint": {**endpoint, "model": "rack-small"}}),
                (ws, "secret", {**approved, "endpoint": {**endpoint, "api_key": SECOND}}),
            ):
                reply = send(sock, "validate", rid, **payload)
                assert not reply["ok"] and "latency_ms" not in reply and not discovery.calls
            assert path.read_bytes() == before
            change(ws, view, "set_key", **target, key=SECOND)
            after = path.read_bytes()
            reply = send(ws, "validate", "stale", **approved)
            assert not reply["ok"] and "latency_ms" not in reply and not discovery.calls
            assert path.read_bytes() == after and not provider.calls
        host.shutdown()


def test_custom_destination_and_key_are_reviewed_separately(tmp_path, selected, provider):
    path, _ = configure(tmp_path, provider)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            sid = native_session(ws)
            native_session(other)
            default = options(ws, sid)["default"]
            before = path.read_bytes()
            first = review(ws)
            assert first["can_store_key"]
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as passive:
                frame(passive, "hello")
                request(passive, "review", "reviewed", "pinned", refuse=True)
                change(passive, first, "create", endpoint=FORM, refuse=True)
            change(other, first, "create", endpoint=FORM, refuse=True)
            change(ws, first, "create", approved=False, endpoint=FORM, refuse=True)
            for field, value in [("api_key", FIRST), ("make_default", True), ("discover_models", True),
                                 ("headers", {}), ("api_style", "gemini"), ("models", [])]:
                change(ws, first, "create", endpoint={**FORM, field: value}, refuse=True)
            assert before == path.read_bytes()
            saved = change(ws, first, "create", endpoint=FORM)
            ident = saved["id"]
            assert ident == "custom-studio-rack" and saved["base_url"] == BASE
            change(ws, first, "create", endpoint=FORM, refuse=True)
            view = review(ws)
            info = item(view, ident)
            assert info["editable"] and info["can_remove"] and info["can_replace_key"]
            assert info["protocol"] == "openai.chat_completions" and not info["in_use"]
            assert not info["has_api_key"] and not info["discover_models"] and info["models"] == []
            target = dict(id=ident, base_url=BASE)
            before = path.read_bytes()
            change(ws, view, "set_key", id=ident, base_url=BASE + "/elsewhere", key=FIRST, refuse=True)
            change(ws, view, "clear_key", **target, refuse=True)
            change(ws, view, "edit", endpoint={**FORM, "id": ident, "base_url": BASE + "/other"}, refuse=True)
            assert path.read_bytes() == before
            change(ws, view, "set_key", **target, key=FIRST)
            current = review(ws)
            info = item(current, ident)
            assert info["credential_count"] == 1 and not info["can_remove"]
            change(ws, current, "remove", **target, refuse=True)
            change(ws, view, "set_key", **target, key=SECOND, refuse=True)
            change(ws, current, "set_key", **target, key=SECOND)
            assert options(ws, sid)["default"] == default and not provider.calls
            stale = review(ws)
        host.shutdown()
    selected.pop(PROVISION)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            change(ws, stale, "clear_key", **target, refuse=True)
            change(ws, review(ws), "clear_key", **target)
            change(ws, review(ws), "remove", **target)
            assert not any(row["id"] == ident for row in review(ws)["items"])
            assert change(ws, review(ws), "create", endpoint=FORM)["id"] == ident + "-2"
            assert options(ws, sid)["default"] == default and not provider.calls
        host.shutdown()


def test_edit_preserves_other_models_and_refuses_saved_routes(tmp_path, provider):
    path, row = configure(tmp_path, provider)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            first = send(ws, "save", "previous", endpoint=row)["endpoint"]
            name = first["id"]
            target = dict(id=name, base_url=first["base_url"])
            draft = {**FORM, **target, "model": "rack-small"}
            view = review(ws)
            assert not view["can_store_key"] and not item(view, name)["can_replace_key"]
            change(ws, view, "set_key", key=FIRST, **target, refuse=True)
            change(ws, view, "edit", endpoint=draft)
            edited = item(review(ws), name)
            assert edited["models"] == first["models"] and edited["model"] == "rack-small"
            assert edited["context_length"] == 8192
            stale = review(ws)
            send(ws, "activate", "activate", id=name)
            before = path.read_bytes()
            change(ws, stale, "remove", **target, refuse=True)
            current = review(ws)
            assert item(current, name)["in_use"] and not item(current, name)["editable"]
            change(ws, current, "edit", endpoint={**draft, "model": "rack-model"}, refuse=True)
            assert path.read_bytes() == before
            sid = new_chat(ws, "new")
            send(ws, "activate", "switch-back", id="custom-fixture")
            current = review(ws)
            assert not item(current, name)["is_current"] and item(current, name)["in_use"]
            assert not item(current, name)["can_remove"]
            change(ws, current, "remove", **target, refuse=True)
            assert options(ws, sid)["current"]["provider"] == name and not provider.calls
        host.shutdown()


def test_legacy_pool_change_invalidates_key_review_and_guards_siblings(tmp_path, selected, provider):
    path, row = configure(tmp_path, provider)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            saved = send(ws, "save", "offline", endpoint={**row, "api_key": FIRST})["endpoint"]
            name = saved["id"]
            target = dict(id=name, base_url=saved["base_url"])
            before = review(ws)
            assert item(before, name)["can_replace_key"]
            command(ws, "add", "second", name, key=SECOND)
            pair = review(ws)
            info = item(pair, name)
            assert info["credential_count"] == 2 and not info["can_replace_key"]
            assert pair["revision"] != before["revision"]
            stable = path.read_bytes()
            for snapshot in (before, pair):
                change(ws, snapshot, "set_key", **target, key=FIRST, refuse=True)
                change(ws, snapshot, "clear_key", **target, refuse=True)
                change(ws, snapshot, "remove", **target, refuse=True)
            assert path.read_bytes() == stable and not provider.calls
        host.shutdown()


def test_reject_noncanonical_targets_and_unreviewed_protocols(tmp_path, provider):
    path, row = configure(tmp_path, provider)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            before = path.read_bytes()
            first = review(ws)
            for address in ("https://host", "http://localhost:1234", "https://a.b:0", "file:///tmp",
                            "http://example.invalid", "https://alice@a.b", "https://a.b/?token=masked",
                            "https://a.b/#frag", BASE + "/", BASE + "//a", BASE + "/%2f", BASE + "/.."):
                change(ws, first, "create", endpoint={**FORM, "base_url": address}, refuse=True)
            for extra in ({"name": "bad\u202evalue"}, {"model": " has spaces"}, {"context_length": True},
                          {"context_length": 1023}, {"model": "a" * 301}):
                change(ws, first, "create", endpoint={**FORM, **extra}, refuse=True)
            assert path.read_bytes() == before
            legacy = send(ws, "save", "legacy", endpoint={**row, "api_style": "responses"})["endpoint"]
            view = review(ws)
            info = item(view, legacy["id"])
            assert info["protocol"] == "other"
            assert not any(info[k] for k in ("can_replace_key", "editable", "can_remove"))
            change(ws, view, "remove", id=info["id"], base_url=info["base_url"], refuse=True)
            assert not provider.calls
        host.shutdown()


def test_reviewed_model_list_uses_only_the_saved_key_and_one_local_get(tmp_path, selected, provider, discovery):
    path, _ = configure(tmp_path, provider)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            form = {**FORM, "base_url": discovery.base}
            ident = change(ws, review(ws), "create", endpoint=form)["id"]
            target = dict(id=ident, base_url=discovery.base)
            change(ws, review(ws), "set_key", **target, key=FIRST)
            view = review(ws)
            before = path.read_bytes()
            assert item(view, ident)["guarded_discovery"] and not discovery.calls
            endpoint = dict(**target, name=form["name"], model=form["model"], discover_models=True)
            result = send(ws, "validate", "reviewed", endpoint=endpoint, approved=True,
                          expected_revision=view["revision"])
            assert result["ok"] and result["models"] == ["rack-model", "rack-small", "β"]
            assert discovery.calls == [("/v1/models", "Bearer " + FIRST, None, None)]
            assert not discovery.posts and not provider.calls and path.read_bytes() == before
        host.shutdown()


def test_manual_id_default_choice_and_anonymous_preview(tmp_path, provider, discovery):
    path, _ = configure(tmp_path, provider)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        current = review(ws)
        assert current["endpoint_options"] is True
        preview = dict(approved=True, draft=True, expected_revision=current["revision"],
                       endpoint=dict(name="Studio", base_url=discovery.base, discover_models=True))
        before = path.read_bytes()
        discovery.mode = "lots"
        for key in ["id", "api_key", "model", "make_default"]:
            bad = {**preview, "endpoint": {**preview["endpoint"], key: "custom-invalid"}}
            assert not request(ws, "validate", "validated", "bad", bad)["ok"]
        assert discovery.calls == []
        response = request(ws, "validate", "validated", "draft", preview)
        assert response["ok"] and response["models"] and path.read_bytes() == before
        assert discovery.calls == [("/v1/models", None, None, None)] and not discovery.posts
        form = {**FORM, "base_url": provider.origin + "/v1"}
        settings = dict(discover_models=True, provider_id="custom-studio-rack-alt")
        change(ws, current, "create", endpoint=form, options={**settings, "provider_id": "openai"}, refuse=True)
        result = change(ws, current, "create", endpoint=form, options=settings)
        target = dict(id=result["id"], base_url=form["base_url"])
        assert result["id"] == settings["provider_id"]
        saved = review(ws)
        assert item(saved, result["id"])["discover_models"] is True
        change(ws, saved, "create", endpoint=form, options=settings, refuse=True)
        change(ws, saved, "edit", endpoint={**form, **target}, options={"discover_models": False})
        latest = review(ws)
        assert not item(latest, result["id"])["discover_models"]
        change(ws, saved, "activate", **target, refuse=True)
        change(ws, latest, "activate", **target)
        assert item(review(ws), result["id"])["is_current"] is True
        second = dict(discover_models=False, provider_id="custom-studio-rack-next")
        change(ws, review(ws), "create_default", options=second, endpoint=form)
        assert item(review(ws), second["provider_id"])["is_current"] is True
        assert not provider.calls
