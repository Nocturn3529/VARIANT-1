"""Intercept all model requests before dispatch and use only disposable configurations."""

import json
from pathlib import Path

import pytest

from llm_router import LLMRouter
from llm_router_config import load_llm_config
from model_providers import ProviderRequestError
import provider_recovery_settings as settings
from session_catalog.service import IPYTHON_PROVIDER_SPEC
from tests.support.model_config import with_test_support


PRIMARY = {"mode": "cloud", "provider": "openai", "model": "primary"}
TARGET = {"mode": "cloud", "provider": "custom-backup", "model": "fixture"}
ENDPOINT = {"id": "custom-backup", "name": "Backup", "model": "fixture",
            "base_url": "http://127.0.0.1:9911/v1", "context_length": 8192}
SECOND = "http://127.0.0.1:9912/v1"
DUMMY = "local-test-only-dummy-choice"


def open_router(root):
    path = root / "llm-config.json"
    config = load_llm_config(str(path)) if path.exists() else with_test_support({
        "mode": "cloud", "cloud": {"provider": "openai", "openai_model": "primary"}})
    return LLMRouter(config, str(root), config_path=str(path), data_dir=str(root))


@pytest.fixture
def router(tmp_path, monkeypatch):
    monkeypatch.setenv("VARIANT1_SECRETSTORE_KEY", str(tmp_path / "key"))
    monkeypatch.delenv("VARIANT1_SECRETSTORE_DISABLED", raising=False)
    monkeypatch.setattr("llm_recovery.context_limit_tokens", lambda *_: 8192)
    live = open_router(tmp_path)
    live.save_custom_endpoint({**ENDPOINT, "api_key": DUMMY})
    current = settings.snapshot(live)
    settings.save(live, {"expected_revision": current["revision"],
                         "config": {**current["config"], "enabled": True, "max_wait_seconds": 0,
                                    "fallback_routes": [TARGET], "auxiliary_routes": {"internal_prose": [TARGET]}}})
    assert DUMMY not in Path(live.config_path).read_text()
    return live


async def intercepted(live, monkeypatch, auxiliary=False):
    seen = []

    async def selected(messages, **_options):
        provider = live.bound_model_route()["provider"]
        if provider == "openai":
            raise ProviderRequestError(provider, "synthetic refusal", status_code=503)
        leases = live._credential_leases(provider)
        seen.append((live.provider_base_url(provider), bool(leases), bool(messages)))
        yield "fixture"

    monkeypatch.setattr(live, "_stream_selected", selected)
    try:
        with live.bind_model_route(PRIMARY):
            _ = [item async for item in live.stream([{"role": "user", "content": "offline fixture"}],
                                                    sampling={"max_tokens": 16}, tools=[IPYTHON_PROVIDER_SPEC],
                                                    recovery_profile="internal_prose" if auxiliary else "")]
    except ProviderRequestError as exc:
        assert exc.provider == "openai"
    return seen


@pytest.mark.asyncio
@pytest.mark.parametrize("auxiliary", [False, True])
async def test_same_provider_id_cannot_move_approved_recovery_to_a_new_destination(router, tmp_path, monkeypatch, auxiliary):
    assert await intercepted(open_router(tmp_path), monkeypatch, auxiliary) == [(ENDPOINT["base_url"], True, True)]
    file = Path(router.config_path)
    before = file.read_bytes()
    with pytest.raises(ValueError, match="new custom endpoint"):
        router.save_custom_endpoint({**ENDPOINT, "base_url": SECOND})
    assert file.read_bytes() == before
    assert await intercepted(open_router(tmp_path), monkeypatch, auxiliary) == [(ENDPOINT["base_url"], True, True)]


PROVIDER = TARGET["provider"]


def rewrite(root, alter):
    file = root / "llm-config.json"
    data = json.loads(file.read_bytes())
    cloud = data["cloud"]
    alter(cloud, cloud["credential_pools"][PROVIDER])
    file.write_text(json.dumps(data))
    return file.read_bytes()


def damage(kind):
    def change(cloud, rows):
        if kind == "moved":
            cloud["custom_endpoints"][0]["base_url"] = SECOND
        if kind == "path":
            cloud["custom_endpoints"][0]["base_url"] = ENDPOINT["base_url"] + "/sub"
        if kind == "unbound":
            rows[0]["base_url"] = ""
        if kind == "mixed":
            rows.append({**rows[0], "id": "second", "base_url": ""})
        if kind == "flat":
            cloud.setdefault("keys", {})[PROVIDER] = rows.pop()["secret"]
        if kind == "profile":
            cloud.setdefault("provider_options", {})[PROVIDER] = {"profile": {"models_url": SECOND}}
        if kind == "options":
            cloud.setdefault("provider_options", {})[PROVIDER] = {"base_url": SECOND}
        if kind == "duplicate":
            cloud["custom_endpoints"].append({**ENDPOINT, "base_url": SECOND})
        if kind == "malformed":
            rows[0]["secret"] = DUMMY
        if kind == "oauth":
            cloud.setdefault("oauth", {})[PROVIDER] = {"token": DUMMY}
    return change


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["moved", "path", "unbound", "mixed", "flat", "profile",
                                  "options", "duplicate", "malformed", "oauth"])
async def test_unusable_custom_accounts_stay_passive_after_restart(router, tmp_path, monkeypatch, kind):
    before = rewrite(tmp_path, damage(kind))
    live = open_router(tmp_path)

    def forbidden(*_args, **_kwargs):
        pytest.fail("unreviewed key read or outbound request")

    monkeypatch.setattr("llm_router.httpx.AsyncClient", forbidden)
    monkeypatch.setattr("model_providers.credentials.secretstore.decrypt", forbidden)
    assert not live.has_cloud_key(PROVIDER)
    status = next(item for item in live.list_provider_info() if item["name"] == PROVIDER)
    assert status["configured"] is False
    with pytest.raises(ValueError, match="custom endpoint"):
        live.credential_pools.leases(PROVIDER)
    with pytest.raises(ValueError, match="custom endpoint"):
        live._credential_leases(PROVIDER)
    with pytest.raises(ValueError, match="custom endpoint"):
        await live.list_cloud_models(PROVIDER)
    with pytest.raises(ValueError, match="custom endpoint"):
        await live.validate_custom_endpoint(ENDPOINT)
    assert Path(live.config_path).read_bytes() == before


@pytest.mark.parametrize("kind", ["unbound", "mixed", "flat", "moved"])
def test_explicit_replacement_restores_only_the_current_address(router, tmp_path, kind):
    rewrite(tmp_path, damage(kind))
    live = open_router(tmp_path)
    assert not live.has_cloud_key(PROVIDER)
    expected = SECOND if kind == "moved" else ENDPOINT["base_url"]
    saved = live.replace_cloud_credential(PROVIDER, "replacement-fixture")
    assert saved["base_url"] == expected
    restarted = open_router(tmp_path)
    lease, = restarted._credential_leases(PROVIDER)
    assert lease.secret == "replacement-fixture"
    assert restarted.provider_base_url(PROVIDER, lease) == expected


def test_custom_lease_and_other_destinations_are_checked_again_before_use(router):
    lease, = router._credential_leases(PROVIDER)
    assert lease.base_url == ENDPOINT["base_url"]
    with pytest.raises(ValueError, match="custom endpoint"):
        router.add_cloud_credential(PROVIDER, "dummy-two", base_url=SECOND)
    with pytest.raises(ValueError, match="new custom endpoint"):
        router.set_provider_options(PROVIDER, {"base_url": SECOND})
    second = router.add_cloud_credential(PROVIDER, "dummy-two")
    assert second["base_url"] == lease.base_url
    router.replace_cloud_credential(PROVIDER, "replacement-fixture")
    with pytest.raises(ValueError, match="custom endpoint"):
        router.provider_base_url(PROVIDER, lease)
    current, = router._credential_leases(PROVIDER)
    assert router.clear_cloud_credentials(PROVIDER)
    with pytest.raises(ValueError, match="custom endpoint"):
        router.provider_base_url(PROVIDER, current)
    anonymous, = router._credential_leases(PROVIDER)
    assert not anonymous.secret and anonymous.base_url == lease.base_url
    router.replace_cloud_credential(PROVIDER, "replacement-fixture")
    with pytest.raises(ValueError, match="custom endpoint"):
        router.provider_base_url(PROVIDER, anonymous)


@pytest.mark.asyncio
async def test_key_for_existing_endpoint_never_follows_a_draft_or_redirect(router, monkeypatch):
    import httpx

    requests = []

    class Client:
        def __init__(self, **kwargs):
            assert kwargs.get("trust_env") is False and not kwargs.get("follow_redirects")

        async def __aenter__(self):
            return self

        async def __aexit__(self, *_args):
            return None

        async def get(self, url, headers):
            requests.append((url, headers.get("Authorization") == f"Bearer {DUMMY}"))
            if len(requests) == 3:
                return httpx.Response(302, request=httpx.Request("GET", url), headers={"Location": SECOND})
            return httpx.Response(200, request=httpx.Request("GET", url), json={"data": [{"id": "fixture"}]})

    monkeypatch.setattr("llm_router.httpx.AsyncClient", Client)
    with pytest.raises(ValueError, match="custom endpoint"):
        await router.validate_custom_endpoint({**ENDPOINT, "base_url": SECOND})
    assert not requests
    assert await router.list_cloud_models(PROVIDER) == ["fixture"]
    assert (await router.validate_custom_endpoint(ENDPOINT))["ok"]
    assert not (await router.validate_custom_endpoint(ENDPOINT))["ok"]
    assert (await router.validate_custom_endpoint({**ENDPOINT, "id": "", "base_url": SECOND}))["ok"]
    assert requests == [(f"{ENDPOINT['base_url']}/models", True)] * 3 + [(f"{SECOND}/models", False)]


def test_retired_endpoint_ids_are_not_reused_for_another_account(router, tmp_path):
    assert router.remove_custom_endpoint(PROVIDER)
    live = open_router(tmp_path)
    with pytest.raises(ValueError, match="new custom endpoint"):
        live.save_custom_endpoint({**ENDPOINT, "base_url": SECOND})
    other = live.save_custom_endpoint({**ENDPOINT, "id": "", "base_url": SECOND})
    assert other["id"] == PROVIDER + "-2"
    assert not live.credential_pools.records(other["id"])


def test_other_endpoint_extensions_survive_save_and_remove(router, tmp_path):
    other = {**ENDPOINT, "id": "custom-other", "base_url": SECOND, "extension": {"legacy": True}}
    rewrite(tmp_path, lambda cloud, _: cloud["custom_endpoints"].append(other))
    live = open_router(tmp_path)
    live.save_custom_endpoint({**ENDPOINT, "name": "Renamed"})
    assert live.cfg["cloud"]["custom_endpoints"][1] == other
    assert live.remove_custom_endpoint(PROVIDER)
    assert live.cfg["cloud"]["custom_endpoints"] == [other]


@pytest.mark.parametrize("address", [
    "http://localhost:9912/v1", "http://fixture.test/v1", "https://user@fixture.test/v1",
    "https://fixture.test/v1?key=sensitive", "https://fixture.test/v1/../target",
    "https://fixture.test/v1%2fadmin", "https://fixture.test/v1#other",
    "https://fixture.test/a\\b", "https://fixture.test/" + "z" * 8192,
])
def test_reject_invalid_or_unreviewable_key_destinations(router, address):
    before = Path(router.config_path).read_bytes()
    with pytest.raises(ValueError):
        router.save_custom_endpoint({**ENDPOINT, "id": "", "base_url": address, "api_key": DUMMY})
    assert Path(router.config_path).read_bytes() == before


def test_long_paths_keep_the_complete_normalized_address(router, tmp_path):
    base = "https://fixture.test/" + "z" * 560
    saved = router.save_custom_endpoint({**ENDPOINT, "id": "", "base_url": base + "/", "api_key": DUMMY})
    lease, = open_router(tmp_path)._credential_leases(saved["id"])
    assert lease.base_url == base == saved["base_url"]


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["moved", "unbound", "flat", "mixed", "profile", "unchanged"])
async def test_bound_chat_does_not_dispatch_or_reselect_a_changed_account(router, tmp_path, monkeypatch, kind):
    import llm_cloud_stream

    rewrite(tmp_path, damage(kind))
    live = open_router(tmp_path)
    calls = []

    async def provider(_router, messages, sampling, key, *args, **kwargs):
        calls.append((kwargs["base"], key == DUMMY, bool(messages)))
        yield "ok"

    monkeypatch.setattr(llm_cloud_stream, "call_openai", provider)
    monkeypatch.setattr("llm_router.httpx.AsyncClient", lambda *_a, **_kw: pytest.fail("unmocked traffic"))
    with live.bind_model_route(TARGET):
        async def run():
            return [part async for part in live.stream(
                [{"role": "user", "content": "offline fixture"}], sampling={"max_tokens": 16},
                tools=[IPYTHON_PROVIDER_SPEC])]
        if kind == "unchanged":
            assert await run() == ["ok"]
            assert calls == [(ENDPOINT["base_url"], True, True)]
        else:
            with pytest.raises(ValueError, match="custom endpoint"):
                await run()
            assert calls == []
