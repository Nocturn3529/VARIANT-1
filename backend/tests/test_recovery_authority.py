"""Use disposable router state and intercept every provider dispatch."""

from contextlib import asynccontextmanager
import json
from pathlib import Path

import pytest

import provider_recovery_settings as settings
from model_providers import ProviderRequestError
from tests.test_provider_recovery import consume
from tests.test_recovery_destination_guard import ENDPOINT, PRIMARY, SECOND, TARGET, open_router


LOCAL = {"mode": "local", "provider": "local", "model": "fixture"}


def setup(root, target):
    live = open_router(root)
    if target == LOCAL:
        live.cfg["inference"] = {
            "runtime": "vllm",
            "runtimes": {"vllm": {"endpoint": ENDPOINT["base_url"], "model": "fixture"}},
        }
        live.save_config(strict=True)
        live = open_router(root)
    else:
        live.save_custom_endpoint(ENDPOINT)
    current = settings.snapshot(live)
    settings.save(live, {"expected_revision": current["revision"],
                         "config": {**current["config"], "enabled": True, "max_wait_seconds": 0,
                                    "fallback_routes": [target], "auxiliary_routes": {"internal_prose": [target]}}})
    return live


def move(config, target):
    if target == LOCAL:
        config["inference"]["runtimes"]["vllm"]["endpoint"] = SECOND
    else:
        config["cloud"]["custom_endpoints"][0]["base_url"] = SECOND


def spy(live, monkeypatch, seen, on_refusal=None):
    monkeypatch.setattr("llm_recovery.context_limit_tokens", lambda *_: 8192)
    monkeypatch.setattr("llm_router.httpx.AsyncClient", lambda *_a, **_kw: pytest.fail("unexpected traffic"))
    live.engine.ready = True

    async def selected(messages, **_):
        provider = live.bound_model_route()["provider"]
        if provider == "openai":
            if on_refusal:
                on_refusal()
            raise ProviderRequestError(provider, "synthetic refusal", status_code=503)
        address = live.engine.base_url if provider == "local" else live.provider_base_url(provider)
        seen.append((address, bool(messages)))
        yield "ok"

    monkeypatch.setattr(live, "_stream_selected", selected)


@pytest.mark.asyncio
@pytest.mark.parametrize("target", [TARGET, LOCAL])
@pytest.mark.parametrize("profile", ["", "internal_prose"])
async def test_saved_recovery_has_no_implicit_authority_at_a_replacement_address(tmp_path, monkeypatch, target, profile):
    live = setup(tmp_path, target)
    seen = []
    original = open_router(tmp_path)
    spy(original, monkeypatch, seen)
    with original.bind_model_route(PRIMARY):
        assert await consume(original, recovery_profile=profile) == ["ok"]
    assert seen == [(ENDPOINT["base_url"], True)]
    seen.clear()
    file = Path(live.config_path)
    config = json.loads(file.read_bytes())
    move(config, target)
    file.write_text(json.dumps(config))
    before = file.read_bytes()
    reopened = open_router(tmp_path)
    spy(reopened, monkeypatch, seen)
    rejection = ""
    with reopened.bind_model_route(PRIMARY):
        try:
            await consume(reopened, recovery_profile=profile)
        except ValueError as exc:
            rejection = str(exc)
    assert seen == []
    assert "recovery" in rejection
    assert file.read_bytes() == before


def approve(live):
    current = settings.snapshot(live)
    return settings.save(live, {"expected_revision": current["revision"],
                                "config": {**current["config"], "enabled": True}})


@pytest.mark.asyncio
@pytest.mark.parametrize("marker,reason", [(None, "unverified"), ("native-manual-v1", "manual"),
                                         ("", "unverified"), ({"mode": "automatic"}, "unverified")])
@pytest.mark.parametrize("profile", ["", "internal_prose"])
async def test_reopening_preserves_unapproved_routes_without_dispatch(tmp_path, monkeypatch, marker, reason, profile):
    file = Path(setup(tmp_path, TARGET).config_path)
    data = json.loads(file.read_bytes())
    if marker is None:
        del data["provider_recovery_authority"]
    else:
        data["provider_recovery_authority"] = marker
    file.write_text(json.dumps(data))
    before = file.read_bytes()
    live = open_router(tmp_path)
    seen = []
    spy(live, monkeypatch, seen)
    choice = settings.snapshot(live)
    assert choice["activation"] == reason and not choice["config"]["enabled"]
    assert choice["config"]["fallback_routes"] == [TARGET]
    assert choice["config"]["auxiliary_routes"] == {"internal_prose": [TARGET]}
    with live.bind_model_route(PRIMARY):
        with pytest.raises(ValueError, match="recovery"):
            await consume(live, recovery_profile=profile)
    assert not seen and file.read_bytes() == before
    live.set_local_prewarm(True)
    assert settings.snapshot(open_router(tmp_path)) == choice
    assert approve(live)["activation"] == "automatic"
    with live.bind_model_route(PRIMARY):
        assert await consume(live, recovery_profile=profile) == ["ok"]
    assert seen == [(ENDPOINT["base_url"], True)]


@pytest.mark.asyncio
@pytest.mark.parametrize("point", ["before", "refusal", "engine_gate", "saved_only", "reference", "same_name", "wire_model"])
async def test_local_recovery_is_checked_before_and_after_scheduling(tmp_path, monkeypatch, point):
    live = setup(tmp_path, LOCAL)
    seen = []

    def change():
        if point == "reference":
            live.engine.api_key_env = "SYNTHETIC_ENVIRONMENT_REFERENCE"
        elif point == "saved_only":
            move(live.cfg, LOCAL)
        elif point == "wire_model":
            live.engine.api_model = "different"
        elif point == "same_name":
            live.engine.runtime_id = "sglang"
        else:
            live.engine.endpoint = SECOND

    @asynccontextmanager
    async def gate():
        if point == "engine_gate":
            change()
        yield

    monkeypatch.setattr(live, "_local_gate", gate, raising=False)
    spy(live, monkeypatch, seen, on_refusal=change if point == "refusal" else None)
    with live.bind_model_route(PRIMARY):
        if point not in {"refusal", "engine_gate"}:
            change()
        with pytest.raises(ValueError, match="recovery"):
            await consume(live)
    assert not seen
    assert settings.snapshot(live)["activation"] == "changed"


@pytest.mark.asyncio
@pytest.mark.parametrize("automatic", [True, False])
async def test_cooldown_and_checkpoint_promotion_depend_on_current_approval(tmp_path, monkeypatch, automatic):
    live = setup(tmp_path, TARGET)
    saved = {"schema": "variant1.model-recovery-state.v1", "effective": TARGET,
             "primary_identity": live.recovery_wire_identity(PRIMARY),
             "effective_identity": live.recovery_wire_identity(TARGET)}
    if not automatic:
        live.cfg.pop("provider_recovery_authority")
    with live.bind_model_route(PRIMARY):
        live.restore_recovery_checkpoint(saved)
        assert live.bound_model_route() == (TARGET if automatic else PRIMARY)
        assert live.recovery_scope().force_portable is not automatic
    monkeypatch.setattr(live._recovery_cooldowns, "remaining", lambda key: int(key[1] == "openai"))
    with live.bind_model_route(PRIMARY):
        assert live.bound_model_route() == (TARGET if automatic else PRIMARY)


@pytest.mark.asyncio
@pytest.mark.parametrize("case", ["reapprove", "disable", "different_address", "account"])
async def test_changed_approval_cannot_be_used_by_an_earlier_turn(tmp_path, monkeypatch, case):
    monkeypatch.setenv("VARIANT1_SECRETSTORE_KEY", str(tmp_path / "synthetic"))
    monkeypatch.delenv("VARIANT1_SECRETSTORE_DISABLED", raising=False)
    live = setup(tmp_path, TARGET)
    seen = []

    def change():
        if case == "account":
            live.replace_cloud_credential(TARGET["provider"], "synthetic-account")
        elif case == "different_address":
            move(live.cfg, TARGET)
        elif case == "disable":
            live.configure_provider_recovery({"enabled": False})
        else:
            approve(live)

    spy(live, monkeypatch, seen, on_refusal=change)
    with live.bind_model_route(PRIMARY):
        with pytest.raises(ValueError, match="recovery"):
            await consume(live)
    assert not seen


@pytest.mark.parametrize("target", [LOCAL, TARGET])
@pytest.mark.parametrize("edit", ["live", "file", "unrelated"])
def test_stale_writers_and_disjoint_settings(tmp_path, target, edit):
    live = setup(tmp_path, target)
    file = Path(live.config_path)
    current = settings.snapshot(live)
    message = {"config": {**current["config"], "max_attempts": 7}, "expected_revision": current["revision"]}
    if edit == "live":
        move(live.cfg, target)
        with pytest.raises(settings.SettingsConflict):
            settings.save(live, message)
        return
    changed = json.loads(file.read_bytes())
    if edit == "file":
        move(changed, target)
    else:
        changed["unrelated"] = {"preserved": True}
    file.write_text(json.dumps(changed))
    before = file.read_bytes()
    if edit == "file":
        with pytest.raises(settings.SettingsValidation):
            settings.save(live, message)
        assert file.read_bytes() == before
        assert settings.snapshot(live) == current
    else:
        assert settings.save(live, message)["activation"] == "automatic"
        assert json.loads(file.read_bytes())["unrelated"] == {"preserved": True}


def test_explicit_disable_after_moved_endpoint_needs_no_live_route(tmp_path):
    live = setup(tmp_path, TARGET)
    file = Path(live.config_path)
    config = json.loads(file.read_bytes())
    move(config, TARGET)
    file.write_text(json.dumps(config))
    reopened = open_router(tmp_path)
    draft = settings.snapshot(reopened)
    assert draft["activation"] == "changed" and not draft["config"]["enabled"]
    saved = settings.save(reopened, {"config": draft["config"], "expected_revision": draft["revision"]})
    assert saved["activation"] == "disabled" and saved["config"] == draft["config"]
    assert settings.snapshot(open_router(tmp_path)) == saved


def test_stale_key_target_cannot_be_approved_by_resaving_the_policy(tmp_path, monkeypatch):
    monkeypatch.setenv("VARIANT1_SECRETSTORE_KEY", str(tmp_path / "only-this-test"))
    monkeypatch.delenv("VARIANT1_SECRETSTORE_DISABLED", raising=False)
    live = setup(tmp_path, TARGET)
    live.add_cloud_credential(TARGET["provider"], "synthetic-approval-test")
    assert approve(live)["activation"] == "automatic"
    move(live.cfg, TARGET)
    with pytest.raises(settings.SettingsValidation):
        approve(live)


@pytest.mark.asyncio
@pytest.mark.parametrize("phase", ["before_key", "retry"])
async def test_account_switch_during_cloud_request_cannot_reopen_a_reviewed_chain(tmp_path, monkeypatch, phase):
    import llm_cloud_stream

    live = setup(tmp_path, TARGET)
    calls = []
    monkeypatch.setattr("llm_recovery.context_limit_tokens", lambda *_: 8192)

    async def refresh(_provider):
        if phase == "before_key":
            approve(live)
        return False

    def attempts(*_args, **_kwargs):
        if phase == "before_key":
            pytest.fail("approval changed before credential selection")
        return prior(*_args, **_kwargs)

    async def send(*_args, **_kwargs):
        calls.append("dispatch")
        raise ProviderRequestError(TARGET["provider"], "synthetic refusal", status_code=503)
        yield "never"

    async def delay(_seconds):
        approve(live)

    prior = live._credential_leases
    monkeypatch.setattr(live, "ensure_oauth_fresh", refresh)
    monkeypatch.setattr(live, "_credential_leases", attempts)
    monkeypatch.setattr(llm_cloud_stream, "call_cloud_once", send)
    monkeypatch.setattr(llm_cloud_stream.asyncio, "sleep", delay)
    if phase == "retry":
        live.configure_provider_recovery({**live.provider_recovery_policy(), "max_wait_seconds": 60})
    with live.bind_model_route(PRIMARY), pytest.raises(ValueError, match="recovery"):
        await consume(live, recovery_profile="internal_prose")
    assert calls == (["dispatch"] if phase == "retry" else [])


@pytest.mark.asyncio
async def test_an_unverified_backup_does_not_block_a_successful_primary(tmp_path, monkeypatch):
    live = setup(tmp_path, TARGET)
    live.cfg.pop("provider_recovery_authority")
    seen = []

    async def selected(*_args, **_kwargs):
        seen.append(live.bound_model_route())
        yield "primary"

    monkeypatch.setattr(live, "_stream_selected", selected)
    with live.bind_model_route(PRIMARY):
        assert await consume(live) == ["primary"]
        assert await consume(live, allow_recovery=False, recovery_profile="internal_prose") == ["primary"]
    assert seen == [PRIMARY, PRIMARY]


def test_deleted_profile_cannot_be_repopulated_with_stale_authority(tmp_path):
    live = setup(tmp_path, TARGET)
    file = Path(live.config_path)
    file.unlink()
    with pytest.raises(settings.SettingsValidation):
        approve(live)
    assert not file.exists()


def test_recovery_can_be_switched_off_when_a_saved_provider_has_been_removed(tmp_path):
    live = setup(tmp_path, TARGET)
    assert live.remove_custom_endpoint(TARGET["provider"])
    draft = settings.snapshot(live)
    assert not draft["config"]["enabled"] and draft["activation"] == "changed"
    saved = settings.save(live, {"config": draft["config"], "expected_revision": draft["revision"]})
    assert saved["activation"] == "disabled"
    assert saved["config"]["fallback_routes"] == [TARGET]
    assert settings.snapshot(open_router(tmp_path)) == saved
