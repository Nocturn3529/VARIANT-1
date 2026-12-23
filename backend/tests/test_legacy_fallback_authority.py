import json
from pathlib import Path

import pytest

import llm_cloud_stream as cloud
from model_providers import CredentialLease, ProviderRequestError
from model_runtime.llama_server import LocalEngineError
from tests.test_provider_recovery import consume
from tests.test_recovery_destination_guard import ENDPOINT, PROVIDER, SECOND, open_router


@pytest.fixture
def host(tmp_path, monkeypatch):
    monkeypatch.setenv("VARIANT1_SECRETSTORE_KEY", str(tmp_path / "key"))
    monkeypatch.setattr("llm_router.httpx.AsyncClient", lambda *args, **kwargs: pytest.fail("unexpected connection"))
    live = open_router(tmp_path)
    live.save_custom_endpoint(ENDPOINT)
    live.set_fallback_chain([PROVIDER])
    return live


def read(live):
    return json.loads(Path(live.config_path).read_bytes())


async def intercepted(live, monkeypatch, *, action=None, primary="openai"):
    deliveries = []
    attempts = []
    normal = live._credential_leases

    def leases(provider):
        attempts.append(("lease", provider))
        if provider == primary:
            return [CredentialLease(primary, "one", "Test", "synthetic", source="environment")]
        return normal(provider)

    async def ensure(provider):
        attempts.append(("refresh", provider))
        if provider == PROVIDER and action:
            action("oauth", live)
        return True

    async def attempt(router, profile, lease, model, messages, *args, **kwargs):
        if profile.name == primary:
            if action:
                action("primary", live)
            raise ProviderRequestError(primary, "synthetic refusal", status_code=503)
        deliveries.append((profile.name, model, router.provider_base_url(profile.name, lease), bool(messages)))
        kwargs["stream_diagnostics"].note_finish_reason("stop")
        yield "ok"

    monkeypatch.setattr(live, "_credential_leases", leases)
    monkeypatch.setattr(live, "ensure_oauth_fresh", ensure)
    monkeypatch.setattr(live, "oauth_required_for_route", lambda name: False)
    monkeypatch.setattr(cloud, "call_cloud_once", attempt)
    monkeypatch.setattr(cloud, "_cloud_retry_delay", lambda *a, **kw: None)
    try:
        assert await consume(live) == ["ok"]
    except (LocalEngineError, ValueError):
        pass
    assert ("lease", primary) in attempts
    return deliveries, [step for step, p in attempts if p != primary]


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["unchanged", "moved", "missing", "changed_model", "edited_primary", "manual"])
async def test_legacy_chain_needs_matching_saved_destinations(host, tmp_path, monkeypatch, change):
    document = read(host)
    config = document["cloud"]
    if change == "moved":
        config["custom_endpoints"][0]["base_url"] = SECOND
    elif change == "missing":
        config.pop("fallback_chain_authority", None)
    elif change == "changed_model":
        config[PROVIDER + "_model"] = "replacement"
    elif change == "edited_primary":
        config["openai_model"] = "new-primary"
    elif change == "manual":
        document["provider_recovery_authority"] = "native-manual-v1"
    path = Path(host.config_path)
    path.write_text(json.dumps(document))
    before = path.read_bytes()
    current = open_router(tmp_path)
    result = await intercepted(current, monkeypatch)
    assert path.read_bytes() == before
    assert current.cfg["cloud"]["fallback_chain"] == [PROVIDER]
    if change == "unchanged":
        assert result == ([(PROVIDER, "fixture", ENDPOINT["base_url"], True)], ["refresh", "lease"])
    else:
        assert result == ([], [])


@pytest.mark.asyncio
@pytest.mark.parametrize("when", ["primary", "oauth"])
@pytest.mark.parametrize("change", ["clear", "replace", "edit_model"])
async def test_inflight_legacy_request_keeps_its_original_approval(host, monkeypatch, when, change):
    def action(phase, live):
        if phase != when:
            return
        if change == "edit_model":
            live.cfg["cloud"][PROVIDER + "_model"] = "changed"
        else:
            live.set_fallback_chain([] if change == "clear" else [PROVIDER])

    sent, steps = await intercepted(host, monkeypatch, action=action)
    assert sent == []
    assert steps == (["refresh"] if when == "oauth" else [])


def test_unverified_chain_keeps_visible_order_but_cannot_make_cloud_available(host, monkeypatch):
    from model_runtime import recovery_authority

    monkeypatch.setattr(host, "has_cloud_key", lambda name: name == PROVIDER)
    assert host.cloud_route_ready()
    host.cfg["cloud"].pop(recovery_authority.LEGACY_FIELD)
    assert host.get_fallback_chain() == [PROVIDER]
    assert not host.cloud_route_ready()
    host.set_fallback_chain([PROVIDER])
    assert host.cloud_route_ready()


@pytest.mark.asyncio
async def test_saving_modern_policy_retires_old_grant_even_when_disabled(host, tmp_path, monkeypatch):
    host.configure_provider_recovery({"enabled": False})
    current = open_router(tmp_path)
    assert current.get_fallback_chain() == [PROVIDER]
    assert await intercepted(current, monkeypatch) == ([], [])


@pytest.mark.parametrize("change", ["endpoint", "grant", "model", "selection"])
def test_stale_choice_cannot_commit_over_concurrent_edits(host, tmp_path, change):
    file = Path(host.config_path)
    original = read(host)
    current = read(host)
    if change == "grant":
        open_router(tmp_path).set_fallback_chain([PROVIDER])
    else:
        cloud_settings = current["cloud"]
        if change == "endpoint":
            cloud_settings["custom_endpoints"][0]["base_url"] = SECOND
        elif change == "model":
            cloud_settings[PROVIDER + "_model"] = "new"
        else:
            cloud_settings["provider"] = "xai"
        file.write_text(json.dumps(current))
    changed = file.read_bytes()
    with pytest.raises(ValueError, match="Review"):
        host.set_fallback_chain([PROVIDER])
    assert file.read_bytes() == changed
    assert host.cfg["cloud"] == original["cloud"]


def test_explicit_legacy_review_preserves_disjoint_settings(host):
    config = read(host)
    config["cloud"]["unrelated"] = "fixture"
    config["sampling"] = {"temperature": 0.37}
    Path(host.config_path).write_text(json.dumps(config))
    host.set_fallback_chain([PROVIDER])
    saved = read(host)
    assert saved["cloud"]["unrelated"] == "fixture"
    assert saved["sampling"] == config["sampling"]
    assert saved["cloud"]["fallback_chain_authority"] != config["cloud"]["fallback_chain_authority"]


@pytest.mark.parametrize("approved", [True, False])
def test_failed_legacy_review_leaves_old_persisted_and_live_choice_unchanged(host, monkeypatch, approved):
    if not approved:
        host.set_fallback_chain([])
    original = read(host)
    monkeypatch.setattr(host, "save_config", lambda **kw: False)
    with pytest.raises(OSError, match="not saved"):
        host.set_fallback_chain([] if approved else [PROVIDER])
    assert read(host) == original
    assert host.cfg["cloud"] == original["cloud"]


@pytest.mark.asyncio
@pytest.mark.parametrize("revoke", [False, True])
async def test_retry_of_approved_legacy_backup_rechecks_original_grant(host, monkeypatch, revoke):
    seen = []
    normal = host._credential_leases
    monkeypatch.setattr(host, "_credential_leases",
                        lambda name: [CredentialLease(name, "one", "Test", "synthetic", source="environment")]
                        if name == "openai" else normal(name))

    async def refresh(provider):
        return True

    async def attempt(router, profile, *args, **kwargs):
        seen.append(profile.name)
        if profile.name == "openai":
            raise ProviderRequestError(profile.name, "synthetic refusal", status_code=401)
        if len(seen) == 2:
            raise ProviderRequestError(profile.name, "synthetic outage", status_code=503)
        kwargs["stream_diagnostics"].note_finish_reason("stop")
        yield "ok"

    async def during_retry(_seconds):
        if revoke:
            host.set_fallback_chain([])

    monkeypatch.setattr(host, "ensure_oauth_fresh", refresh)
    monkeypatch.setattr(cloud, "call_cloud_once", attempt)
    monkeypatch.setattr(cloud.asyncio, "sleep", during_retry)
    if revoke:
        with pytest.raises(ValueError, match="Review"):
            await consume(host)
        assert seen == ["openai", PROVIDER]
    else:
        assert await consume(host) == ["ok"]
        assert seen == ["openai", PROVIDER, PROVIDER]


def test_stale_approval_does_not_resurrect_removed_profile_settings(host):
    path = Path(host.config_path)
    previous = read(host)
    path.unlink()
    with pytest.raises(ValueError, match="Review"):
        host.set_fallback_chain([PROVIDER])
    assert not path.exists()
    assert host.cfg["cloud"] == previous["cloud"]


@pytest.mark.parametrize("kind", ["manual", "enabled", "nested"])
def test_legacy_setter_cannot_upgrade_other_active_authority(host, kind):
    from contextlib import nullcontext

    scope = nullcontext()
    if kind == "enabled":
        host.configure_provider_recovery({"enabled": True})
    if kind == "manual":
        host.cfg["provider_recovery_authority"] = "native-manual-v1"
    if kind == "nested":
        scope = host.bind_model_route({"mode": "cloud", "provider": "openai", "model": "pinned"})
    previous = read(host)
    with scope, pytest.raises(ValueError, match="Review"):
        host.set_fallback_chain([PROVIDER])
    assert read(host) == previous
    host.set_fallback_chain([])
    assert read(host)["cloud"]["fallback_chain"] == []
