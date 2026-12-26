"""Provider changes reviewed in explicit, offline main-window snapshots."""

import json
import re
from uuid import uuid4

import pytest

from tests.host.test_host import BINARY, frame, native_session, provider, running
from tests.integrations.test_speech import options as selected
from tests.browser.test_web import KEY, command, disabled, safe


pytestmark = pytest.mark.skipif(not BINARY, reason="requires a native Rust host")
SCHEMA = "variant1.search-choices.v1"
PROVIDERS = {
    "disabled", "variant1", "ddgs", "searxng", "brave-free", "exa", "firecrawl",
    "keenable", "parallel", "tavily", "xai",
}


def action(ws, operation, *, denied=False, **extra):
    request = uuid4().hex
    ws.send(json.dumps({"type": "web_search:choices:" + operation,
                        "request_id": request, **extra}))
    result = safe(frame(ws, "web_search:choices", operation=operation, request_id=request))
    assert result["schema"] == SCHEMA
    assert result["ok"] is not denied, result
    if denied:
        assert result["error"] == "search_review_unavailable"
        assert set(result) == {"type", "operation", "request_id", "schema", "ok", "error"}
    return result


def read(ws):
    result = action(ws, "get")
    assert result["provider"] in PROVIDERS
    assert 0 < result["expires_in_ms"] <= 120_000
    assert re.fullmatch("[0-9a-f]{64}", result["review_id"])
    rows = result["choices"]
    assert len(rows) == len(PROVIDERS)
    assert {row["provider"] for row in rows} == PROVIDERS
    for row in rows:
        assert set(row) == {"provider", "access", "origins", "managed", "autostart"}
        assert row["access"] in {"disabled", "unavailable", "anonymous", "saved"}
        assert isinstance(row["managed"], bool) and isinstance(row["autostart"], bool)
        assert bool(row["origins"]) == (row["access"] in {"anonymous", "saved"})
        assert all(re.fullmatch(r"https?://[^/@?#]+", origin) for origin in row["origins"])
    return result


def item(state, name):
    [row] = [row for row in state["choices"] if row["provider"] == name]
    return row


def select(ws, review, name, *, denied=False, **changes):
    payload = {"provider": name, "review_id": review["review_id"], "confirmed": True}
    result = action(ws, "select", denied=denied, **(payload | changes))
    if not denied:
        assert result["provider"] == name and result["review_id"] == review["review_id"]
        assert set(result) == {"type", "operation", "request_id", "schema", "ok",
                               "provider", "review_id"}


def test_operator_choices_are_passive_and_keep_existing_settings(tmp_path, provider, disabled):
    tools, llm = disabled
    saved = json.loads(tools.read_bytes())
    address = provider.origin + "/private-sentinel"
    saved["web_search"] = {
        "provider": "ddgs", "enabled": False,
        "searxng": {"base_url": address, "managed": False, "autostart": False},
        "variant1": {"engines": ["bing", "ddg"]},
    }
    tools.write_text(json.dumps(saved))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as observer:
            assert frame(ws, "hello")["web_search_choices"] is True
            sid = native_session(observer)
            before = tools.read_bytes(), llm.read_bytes()
            state = read(ws)
            assert state["provider"] == "disabled"
            # Only the main window's endpoint editor receives the saved path.
            assert state["searxng_config"] == {"base_url": address, "autostart": False}
            assert "private-sentinel" not in json.dumps({k: v for k, v in state.items() if k != "searxng_config"})
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                assert not frame(detached, "hello").get("web_search_choices")
                assert "private-sentinel" not in json.dumps(action(detached, "get", denied=True))
            assert item(state, "disabled")["access"] == "disabled"
            assert item(state, "searxng")["origins"] == [provider.origin]
            assert item(state, "variant1")["origins"] == [
                "https://www.bing.com", "https://html.duckduckgo.com"]
            assert item(state, "exa")["origins"] == ["https://mcp.exa.ai"]
            assert item(state, "parallel")["origins"] == ["https://search.parallel.ai"]
            assert item(state, "brave-free")["access"] == "unavailable"
            assert before == (tools.read_bytes(), llm.read_bytes())
            select(ws, state, "searxng")
            assert frame(observer, "tools")["web_search"]["provider"] == "searxng"
            assert read(ws)["provider"] == "searxng"
            expected = saved["web_search"]
            expected.pop("enabled")
            expected["provider"] = "searxng"
            expected["native_choice"] = item(state, "searxng")
            assert json.loads(tools.read_bytes()) == saved
            assert llm.read_bytes() == before[1]
            select(ws, read(ws), "disabled")
            assert read(ws)["provider"] == "disabled"
            assert "native_choice" not in json.loads(tools.read_bytes())["web_search"]
        host.shutdown()
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        frame(ws, "hello", trial_profile=True)
        trial = read(ws)
        assert "searxng_config" not in trial and "searxng_running" not in trial
        assert "private-sentinel" not in json.dumps(trial)
        assert item(trial, "searxng")["origins"] == [provider.origin]
    assert not provider.searches and not provider.calls


def test_settings_change_and_return_retire_search_choices(tmp_path, provider, disabled):
    tools, _ = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        assert frame(ws, "hello")["web_search_choices"]
        frame(other, "hello")
        command(other, "set", "initial", provider="ddgs", searxng_base_url=provider.origin)
        first = read(ws)
        command(other, "set", "changed", searxng_base_url="http://127.0.0.1:8276")
        before = tools.read_bytes()
        select(ws, first, "searxng", denied=True)
        assert tools.read_bytes() == before
        second = read(ws)
        command(other, "set", "away", provider="variant1")
        command(other, "set", "back", provider="ddgs")
        assert tools.read_bytes() == before
        select(ws, second, "searxng", denied=True)
        assert tools.read_bytes() == before
        assert not provider.searches and not provider.calls


def test_changed_saved_instance_does_not_receive_a_query_on_native_reopen(tmp_path, provider, disabled):
    from tests.host.test_host import finish, submit, worker_reply

    path, _ = disabled
    origin = "http://127.0.0.1:1"
    path.write_text(json.dumps({"web_search": {"provider": "disabled", "searxng": {
        "base_url": origin, "managed": False, "autostart": False,
    }}}))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        state = read(ws)
        assert item(state, "searxng")["origins"] == [origin]
        select(ws, state, "searxng")
        host.shutdown()
    saved = json.loads(path.read_bytes())
    saved["web_search"]["searxng"]["base_url"] = provider.origin + "/instance"
    path.write_text(json.dumps(saved))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        provider.tool = {"category": "explore", "code": "print(tools.web_search(query='synthetic review'))"}
        submit(ws, sid, "stale", "search")
        finish(ws, sid, "stale")
        assert not provider.searches
        assert "disabled" in worker_reply(provider)["text"]
        assert path.read_bytes() == before
        reviewed = read(ws)
        assert reviewed["provider"] == "disabled"
        assert item(reviewed, "searxng")["origins"] == [provider.origin]
        select(ws, reviewed, "searxng")
        submit(ws, sid, "now", "search")
        finish(ws, sid, "now")
        assert "検索 fixture" in worker_reply(provider)["text"]
        assert len(provider.searches) == 1
        host.shutdown()


@pytest.mark.parametrize("saved", [False, True])
def test_current_search_does_not_switch_between_public_and_api_origins(
    tmp_path, provider, disabled, selected, saved,
):
    tools, _ = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        if saved:
            command(ws, "credential:set", "key", provider="exa", key=KEY)
        first = read(ws)
        previous = item(first, "exa")
        assert previous["access"] == ("saved" if saved else "anonymous")
        select(ws, first, "exa")
        before = tools.read_bytes()
        if saved:
            command(ws, "credential:clear", "forget", provider="exa")
        else:
            command(ws, "credential:set", "add", provider="exa", key=KEY)
        active = item(read(ws), "exa")
        assert active["access"] == ("unavailable" if saved else "anonymous")
        if not saved:
            assert active["origins"] == previous["origins"]
        assert tools.read_bytes() == before
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        now = read(ws)
        assert now["provider"] == "exa" and item(now, "exa") == active
        select(ws, now, "disabled")
        changed = read(ws)
        assert item(changed, "exa")["access"] == ("anonymous" if saved else "saved")
        assert item(changed, "exa")["origins"] != previous["origins"]
        select(ws, changed, "exa")
        host.shutdown()
    assert not provider.calls and not provider.searches


def test_saved_autostart_and_normalized_origin_match_the_choice(tmp_path, provider, disabled):
    tools, _ = disabled
    tools.write_text(json.dumps({"web_search": {"provider": "disabled", "searxng": {
        "base_url": "http://127.0.0.1:8888", "port": 8282, "managed": True, "autostart": True,
    }}}))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert frame(ws, "hello")["web_search_choices"]
        state = read(ws)
        assert item(state, "searxng") == {
            "provider": "searxng", "origins": ["http://127.0.0.1:8282"],
            "managed": True, "autostart": True, "access": "anonymous",
        }
        select(ws, state, "ddgs")
        assert read(ws)["provider"] == "ddgs"
        assert not provider.searches and not provider.calls


def test_changed_file_cannot_be_overwritten_by_any_prior_review(tmp_path, provider, disabled):
    tools, _ = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert frame(ws, "hello")["web_search_choices"]
        current = read(ws)
        replacement = json.dumps({"web_search": {"provider": "disabled", "tavily": {
            "base_url": provider.origin + "/private-sentinel",
        }}}).encode()
        tools.write_bytes(replacement)
        select(ws, current, "tavily", denied=True)
        action(ws, "get", denied=True)
        assert tools.read_bytes() == replacement
        assert not provider.searches and not provider.calls


def test_credential_change_invalidates_even_anonymous_choice(tmp_path, provider, disabled, selected):
    tools, _ = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        assert frame(ws, "hello")["web_search_choices"]
        frame(other, "hello")
        first = read(ws)
        assert item(first, "exa")["access"] == "anonymous"
        before = tools.read_bytes()
        command(other, "credential:set", "key", provider="exa", key=KEY)
        select(ws, first, "exa", denied=True)
        assert tools.read_bytes() == before
        second = read(ws)
        assert item(second, "exa")["access"] == "saved"
        assert item(second, "exa")["origins"] == ["https://api.exa.ai"]
        select(ws, second, "exa")
        third = read(ws)
        command(other, "credential:clear", "clear", provider="exa")
        select(ws, third, "ddgs", denied=True)
        assert read(ws)["provider"] == "exa"
        assert not provider.searches and not provider.calls


def test_review_is_bound_to_one_view_and_consumed_by_any_attempt(tmp_path, provider, disabled):
    tools, _ = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        sid = native_session(ws)
        assert frame(other, "hello")["web_search_choices"]
        before = tools.read_bytes()
        state = read(ws)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            assert not frame(detached, "hello").get("web_search_choices")
            action(detached, "get", denied=True)
            select(detached, state, "ddgs", denied=True)
        select(other, state, "ddgs", denied=True)
        for change in ({"confirmed": False}, {"confirmed": 1}, {"key": KEY},
                       {"review_id": "0" * 64}, {"options": {}}, {"request": "other"}):
            current = read(ws)
            select(ws, current, "ddgs", denied=True, **change)
            select(ws, current, "ddgs", denied=True)
        prior = read(ws)
        read(ws)
        select(ws, prior, "ddgs", denied=True)
        for name in ("brave-free", "xai", "ddg", "unlisted", "disabled", " ddgs"):
            select(ws, read(ws), name, denied=True)
        prior = read(ws)
        ws.send('{"type":"chat:session:new","request_id":"next"}')
        assert frame(ws, "chat:session")["session"]["id"] != sid
        select(ws, prior, "ddgs", denied=True)
        assert tools.read_bytes() == before
        current = read(ws)
        select(ws, current, "ddgs")
        select(ws, current, "ddgs", denied=True)
        assert read(ws)["provider"] == "ddgs"
        assert not provider.calls and not provider.searches
