"""Native web search controls, isolated credential pools and live revocation."""

import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Event, Thread
from types import SimpleNamespace

import pytest

from tests.storage_fixture import locked_file
from tests.host.test_host import (
    BINARY, finish, frame, native_session, provider, running, submit, worker_reply,
)
from tests.integrations.test_speech import options as selected


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
KEY = "local-fixture-do-not-publish-key"
POOL = "service-web-tavily"


def safe(value):
    assert KEY not in json.dumps(value)
    return value


def tools(ws):
    ws.send('{"type":"tools:get","request_id":"snapshot"}')
    return safe(frame(ws, "tools", request_id="snapshot"))


def command(ws, action, request, *, denied=False, **options):
    kind = "web_search:" + action
    ws.send(json.dumps({"type": kind, "request_id": request, **options}))
    ack = safe(frame(ws, "tools:rejected" if denied else "tools:accepted",
                     operation=kind.replace(":", "."), request_id=request))
    if denied:
        assert ack["error"]
        return ack
    assert "error" not in ack
    return safe(frame(ws, "tools"))["web_search"]


def row(search, name):
    [selected_row] = [item for item in search["providers"] if item["id"] == name]
    return selected_row


@pytest.fixture
def disabled(tmp_path, provider):
    settings = tmp_path / "config/llm_config.json"
    search = tmp_path / "config/tools.json"
    search.write_text(json.dumps({"desktop": {"other": 3}, "other": ["preserved"]}))
    yield search, settings
    for path in (tmp_path / "host.log", settings, search):
        if path.is_file():
            assert KEY.encode() not in path.read_bytes()


@pytest.mark.parametrize("initial,expected", [
    ({"provider": "disabled"}, "disabled"),
    ({"provider": "variant1"}, "variant1"),
    ({"provider": " SearXNG ", "enabled": False}, "disabled"),
])
def test_inactive_invalid_searxng_settings_keep_host_and_other_providers_available(
    tmp_path, provider, disabled, initial, expected,
):
    path, settings = disabled
    stale = {"container_name": "invalid private name", "managed": True, "autostart": True}
    saved = {"web_search": {**initial, "searxng": stale}, "other": ["keep"]}
    path.write_text(json.dumps(saved))
    before = path.read_bytes(), settings.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            search = tools(ws)["web_search"]
            assert search["provider"] == expected and row(search, "variant1")["available"]
            assert not row(search, "searxng")["available"]
            assert search["searxng"]["error"] and not search["searxng"]["managed"]
            assert not search["searxng"]["autostart"] and "invalid private name" not in json.dumps(search)
            ws.send('{"type":"searxng:status","request_id":"state"}')
            unavailable = frame(ws, "searxng:status", request_id="state")
            assert unavailable["error"] and not unavailable["ready"]
            command(ws, "set", "unsafe", provider="searxng", denied=True)
            assert (path.read_bytes(), settings.read_bytes()) == before
            changed = command(ws, "set", "other", provider="variant1", variant1={"engines": "bing"})
            assert changed["variant1"]["engines"] == ["bing"]
            assert not row(changed, "searxng")["available"]
        host.shutdown()
    after = json.loads(path.read_bytes())
    assert after["web_search"]["searxng"] == stale and after["other"] == ["keep"]
    assert not provider.calls and not provider.searches


def test_explicit_repair_of_inactive_searxng_survives_restart(tmp_path, provider, disabled):
    path, _ = disabled
    stale = {"base_url": "file:///private-source", "managed": False, "autostart": False}
    path.write_text(json.dumps({"web_search": {"provider": "disabled", "searxng": stale}}))
    repaired = provider.origin + "/instance"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            search = tools(ws)["web_search"]
            assert "private-source" not in json.dumps(search)
            assert not row(search, "searxng")["available"]
            current = command(ws, "set", "repair", searxng_base_url=repaired)
            assert current["provider"] == "disabled" and row(current, "searxng")["available"]
            assert current["searxng"]["base_url"] == repaired and not current["searxng"]["error"]
            before = path.read_bytes()
            command(ws, "set", "conflict", denied=True, searxng={
                "base_url": "http://127.0.0.1:18001", "port": 18002,
            })
            assert path.read_bytes() == before and tools(ws)["web_search"] == current
            command(ws, "set", "select", provider="searxng")
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            current = tools(ws)["web_search"]
            assert current["provider"] == "searxng" and current["searxng"]["base_url"] == repaired
        host.shutdown()
    assert not provider.calls and not provider.searches


def test_search_is_disabled_until_selected_and_offline_edits_survive_restart(tmp_path, provider, disabled):
    path, settings = disabled
    before = settings.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as observer:
            sid = native_session(ws)
            frame(observer, "hello")
            initial = tools(ws)
            search = initial["web_search"]
            assert search["provider"] == "disabled"
            assert row(search, "searxng")["available"]
            assert not row(search, "brave-free")["available"]
            [tool] = [r for r in initial["items"] if r["name"] == "web_search"]
            assert not tool["available"]
            local = provider.origin + "/instance"
            status = command(ws, "set", "base", searxng_base_url=local + "/",
                             searxng_autostart=False, searxng_managed=False)
            assert status["provider"] == "disabled"
            assert status["searxng"]["base_url"] == local
            notice = safe(frame(observer, "tools"))
            assert notice["web_search"] == status and "skills" not in notice
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                command(detached, "set", "denied", provider="searxng", denied=True)
            command(ws, "set", "engines", variant1={"engines": "DDG, ddg"})
            status = command(ws, "set", "provider", provider="searxng",
                             options={"language": "en", "engines": "bing,duckduckgo"})
            assert status["provider"] == "searxng" and row(status, "searxng")["active"]
            assert status["variant1"]["engines"] == ["ddg"]
            assert row(status, "searxng")["config"]["language"] == "en"
            assert not provider.calls and not provider.searches
        host.shutdown()
    persisted = json.loads(path.read_bytes())
    assert persisted["desktop"] == {"other": 3} and persisted["other"] == ["preserved"]
    assert persisted["web_search"]["variant1"]["engines"] == ["ddg"]
    assert settings.read_bytes() == before
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            assert tools(ws)["web_search"]["provider"] == "searxng"
            provider.tool = {"category": "explore", "code": "print(tools.web_search(query='one & two'))"}
            submit(ws, sid, "first", "search")
            finish(ws, sid, "first")
            assert "検索 fixture" in worker_reply(provider)["text"]
            [(url, auth)] = provider.searches
            assert "q=one+%26+two" in url and "engines=bing%2Cduckduckgo" in url and auth is None
            assert command(ws, "set", "stop", provider="disabled")["provider"] == "disabled"
            submit(ws, sid, "second", "search")
            finish(ws, sid, "second")
            assert "disabled" in worker_reply(provider)["text"]
            assert len(provider.searches) == 1
        host.shutdown()


def test_service_key_is_sealed_separate_and_clearable_without_switching(tmp_path, provider, disabled, selected):
    path, settings = disabled
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                command(detached, "credential:set", "other", denied=True, provider="tavily", key=KEY)
            status = command(ws, "credential:set", "save", provider="tavily", key=KEY)
            assert status["provider"] == "disabled"
            assert status["tavily"]["has_api_key"] and not status["brave"]["has_api_key"]
            assert row(status, "tavily")["configured"] and not row(status, "exa")["configured"]
            assert not row(status, "tavily")["active"] and path.read_bytes() == before
            command(ws, "set", "redirect", provider="tavily", denied=True,
                    options={"base_url": provider.origin + "/trusted"})
        host.shutdown()
    document = json.loads(settings.read_bytes())
    [record] = document["cloud"]["credential_pools"][POOL]
    assert record["base_url"] == "https://api.tavily.com"
    if os.name == "nt":
        assert record["secret"].startswith("dpapi:")
    else:
        from cryptography.fernet import Fernet
        assert record["secret"].startswith("fernet:")
        assert Fernet(selected.read_bytes()).decrypt(record["secret"][7:].encode()) == KEY.encode()
    assert document["cloud"]["credential_revisions"][POOL] == 1
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert row(tools(ws)["web_search"], "tavily")["configured"]
            updated = command(ws, "credential:clear", "remove", provider="tavily")
            assert not updated["tavily"]["has_api_key"]
            assert not row(updated, "tavily")["configured"] and row(updated, "tavily")["available"]
        host.shutdown()
    cloud = json.loads(settings.read_bytes())["cloud"]
    assert cloud["credential_revisions"][POOL] == 2
    assert POOL not in cloud["credential_pools"]
    assert path.read_bytes() == before and not provider.calls and not provider.searches


@pytest.mark.skipif(os.name == "nt", reason="uses the Python Fernet envelope")
def test_encrypted_legacy_key_uses_only_the_known_service_and_destination(tmp_path, provider, disabled, selected):
    from cryptography.fernet import Fernet

    path, settings = disabled
    document = json.loads(settings.read_bytes())
    cloud = document["cloud"]
    token = "fernet:" + Fernet(selected.read_bytes()).encrypt(KEY.encode()).decode()
    cloud.setdefault("credential_pools", {})[POOL] = [{
        "id": "legacy-web", "label": "Tavily", "base_url": "", "enabled": True,
        "secret": token, "status": "ready", "cooldown_until": 0, "priority": 0,
    }]
    cloud["credential_pools"]["service-web-exa"] = [
        {"id": "disabled", "secret": token, "enabled": False},
    ]
    cloud["credential_pools"]["service-web-brave-free"] = [
        {"id": "wrong", "secret": token, "base_url": "https://api.tavily.com"},
    ]
    cloud["credential_pools"]["service-web-firecrawl"] = [
        {"id": "expired", "secret": token, "expires_at": 1},
    ]
    cloud["credential_pools"]["service-web-parallel"] = [
        {"id": "disabled", "secret": token, "base_url": "https://api.parallel.ai"},
    ]
    cloud.setdefault("provider_options", {})["service-web-parallel"] = {"enabled": False}
    settings.write_text(json.dumps(document))
    before = settings.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            initial = tools(ws)["web_search"]
            assert row(initial, "tavily")["configured"]
            for name in ["brave-free", "exa", "firecrawl", "parallel"]:
                assert not row(initial, name)["available"] and not row(initial, name)["configured"]
            command(ws, "set", "retarget", provider="tavily", denied=True,
                    options={"base_url": provider.origin + "/instance"})
            assert not provider.searches and not provider.calls
        host.shutdown()
    path.write_text(json.dumps({"web_search": {"provider": "disabled", "tavily": {"base_url": provider.origin}}}))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            updated = tools(ws)["web_search"]
            assert not row(updated, "tavily")["configured"] and not row(updated, "tavily")["available"]
            assert settings.read_bytes() == before
        host.shutdown()


def test_rejection_is_correlated_and_configuration_never_contains_secrets(tmp_path, provider, disabled):
    path, settings = disabled
    before = (path.read_bytes(), settings.read_bytes())
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            cases = [
                ("credential:set", {"provider": "brave-free", "key": KEY}),
                ("credential:clear", {"provider": "brave-free"}),
                ("set", {"provider": "unknown"}),
                ("set", {"provider": "brave"}),
                ("set", {"provider": "tavily", "options": {"api_key": KEY}}),
                ("set", {"provider": "disabled", "session_id": "wrong"}),
                ("set", {"provider": "searxng", "options": {"base_url": provider.origin + "/?token=" + KEY}}),
                ("set", {"searxng": {"base_url": "https://u:pw@fixture.invalid/v1"}}),
                ("set", {"variant1": {"engines": ["not-an-engine"]}}),
            ]
            for index, (action, fields) in enumerate(cases):
                command(ws, action, f"reject-{index}", denied=True, **fields)
            ws.send('{"type":"web_search:set","provider":"searxng"}')
            safe(frame(ws, "tools:rejected", request_id=""))
            ws.send(json.dumps({"type": "web_search:credential:set", "request_id": KEY, "provider": "tavily", "key": KEY}))
            safe(frame(ws, "tools:rejected", request_id=""))
            ws.send(json.dumps({"type": "web_search:set", "request_id": KEY, "provider": "tavily", "options": {"api_key": KEY}}))
            safe(frame(ws, "tools:rejected", request_id=""))
            assert tools(ws)["web_search"]["provider"] == "disabled"
            assert (path.read_bytes(), settings.read_bytes()) == before
            assert not provider.calls and not provider.searches
        host.shutdown()


def test_external_locks_and_conflicting_files_cannot_overwrite_other_changes(tmp_path, disabled, selected):
    path, settings = disabled
    before = (path.read_bytes(), settings.read_bytes())
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            for file in [path, settings]:
                with locked_file(str(file) + ".lock"):
                    command(ws, "set", "locked-options", provider="disabled", denied=True)
                    command(ws, "credential:set", "locked-key", provider="brave-free", key=KEY, denied=True)
                assert (path.read_bytes(), settings.read_bytes()) == before
            document = json.loads(settings.read_bytes())
            document["other"] = "unrelated edit"
            settings.write_text(json.dumps(document))
            status = command(ws, "credential:set", "save", provider="brave", key=KEY)
            assert status["brave"]["has_api_key"] and row(status, "brave-free")["configured"]
            document = json.loads(settings.read_bytes())
            assert document["other"] == "unrelated edit"
            document["cloud"]["credential_revisions"]["service-web-brave-free"] += 1
            settings.write_text(json.dumps(document))
            edited = settings.read_bytes()
            command(ws, "credential:clear", "revision", provider="brave-free", denied=True)
            assert settings.read_bytes() == edited
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            for replacement in [b'{"changed":true}', b"[", b" " * (4 * 1024 * 1024 + 1)]:
                path.write_bytes(replacement)
                command(ws, "set", "stale", provider="disabled", denied=True)
                command(ws, "credential:clear", "stale-key", provider="brave-free", denied=True)
                assert path.read_bytes() == replacement and settings.read_bytes() == edited
            if os.name != "nt":
                other = tmp_path / "elsewhere"
                other.write_bytes(before[0])
                path.unlink()
                path.symlink_to(other)
                command(ws, "set", "symlink", provider="disabled", denied=True)
                assert path.is_symlink() and other.read_bytes() == before[0]
                path.unlink()
                os.link(other, path)
                command(ws, "set", "linked", provider="disabled", denied=True)
                assert other.read_bytes() == before[0] and path.stat().st_nlink == 2
                path.unlink()
            path.write_bytes(before[0])
            command(ws, "credential:clear", "recover", provider="brave-free")
        host.shutdown()


def test_changed_credential_binding_cannot_send_or_fall_back_to_keyless(tmp_path, provider, disabled, selected):
    path, settings = disabled
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            command(ws, "credential:set", "store", provider="tavily", key=KEY)
        host.shutdown()
    document = json.loads(settings.read_bytes())
    [record] = document["cloud"]["credential_pools"][POOL]
    record["base_url"] = provider.origin
    settings.write_text(json.dumps(document))
    path.write_text(json.dumps({"web_search": {"provider": "tavily", "tavily": {"base_url": provider.origin}}}))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            chosen = row(tools(ws)["web_search"], "tavily")
            assert not chosen["available"] and not chosen["configured"]
            command(ws, "credential:set", "retarget", provider="tavily", key=KEY, denied=True)
            provider.tool = {"category": "explore", "code": "print(tools.web_search(query='probe'))"}
            submit(ws, sid, "blocked", "test binding")
            finish(ws, sid, "blocked")
            assert "credential" in safe(worker_reply(provider))["text"].lower()
            command(ws, "credential:clear", "remove", provider="tavily")
        host.shutdown()


@pytest.fixture
def pending():
    state = SimpleNamespace(entered=Event(), closed=Event(), calls=[])

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            state.calls.append((self.path, self.headers.get("Authorization")))
            state.entered.set()
            self.connection.settimeout(8)
            try:
                if self.connection.recv(1) == b"":
                    state.closed.set()
            except ConnectionResetError:
                state.closed.set()
            except TimeoutError:
                pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as local:
        state.url = f"http://127.0.0.1:{local.server_port}"
        thread = Thread(target=local.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        try:
            yield state
        finally:
            local.shutdown()
            thread.join(3)


@pytest.mark.parametrize("trigger", ["switch", "clear"])
def test_live_search_revocation_across_windows(tmp_path, provider, disabled, selected, pending, trigger):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as control:
            sid = native_session(ws)
            frame(control, "hello")
            command(control, "credential:set", "key", provider="tavily", key=KEY)
            command(control, "set", "search", provider="searxng", options={"base_url": pending.url})
            assert not pending.calls
            provider.tool = {"category": "explore", "code": "print(tools.web_search(query='pending'))"}
            submit(ws, sid, "pending", "search")
            assert pending.entered.wait(6)
            if trigger == "clear":
                command(control, "credential:clear", "removed", provider="tavily")
            else:
                command(control, "set", "disabled", provider="disabled")
            assert pending.closed.wait(3)
            finish(ws, sid, "pending")
            assert "cancel" in safe(worker_reply(provider))["text"].lower()
            [(url, auth)] = pending.calls
            assert "q=pending" in url and auth is None
        host.shutdown()
