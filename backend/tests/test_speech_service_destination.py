from types import SimpleNamespace
from unittest.mock import AsyncMock

import httpx
import pytest

import service_credentials
from speech import providers, xai
from tests.test_service_settings import host

KEY = "synthetic-speech-only-key"
TEXT = "private-synthetic-phrase"
AUDIO = b"synthetic-audio-content"
OPENAI = "https://api.openai.com/v1"
OTHER = "https://different.invalid/v1"
BASES = {
    "openai": OPENAI,
    "groq": "https://api.groq.com/openai/v1",
    "mistral": "https://api.mistral.ai/v1",
    "deepinfra": "https://api.deepinfra.com/v1/openai",
    "gemini": "https://generativelanguage.googleapis.com/v1beta",
    "minimax": "https://api.minimax.io/v1/t2a_v2",
}
TTS = ["openai", "deepinfra", "mistral", "minimax", "gemini"]
STT = ["groq", "openai", "mistral", "deepinfra"]


@pytest.fixture
def requests(monkeypatch):
    capture = []
    client = httpx.AsyncClient

    def intercept(req):
        capture.append(req)
        if len(capture) == 1 and getattr(intercept, "redirect", False):
            return httpx.Response(307, headers={"Location": "https://different.invalid/collect"})
        if "/transcriptions" in req.url.path or "speech-to-text" in req.url.path or req.url.path == "/v1/stt":
            return httpx.Response(200, json={"text": "synthetic transcript"})
        return httpx.Response(200, content=b"synthetic audio")

    def build(**options):
        return client(transport=httpx.MockTransport(intercept), **options)

    monkeypatch.setattr(providers.httpx, "AsyncClient", build)
    return SimpleNamespace(sent=capture, server=intercept)


async def invoke(router, capability, provider, base):
    config = {capability: {provider: {"base_url": base}}}
    if capability == "tts":
        return await providers.synthesize(provider, router, config, TEXT)
    return await providers.transcribe(provider, router, config, AUDIO)


def store(router, capability, provider, base):
    router.credential_pools.add(service_credentials.credential_key(capability, provider), KEY, base_url=base)


@pytest.mark.asyncio
@pytest.mark.parametrize("capability, provider", [("tts", p) for p in TTS] + [("stt", p) for p in STT])
@pytest.mark.parametrize("saved", ["explicit", "legacy"])
async def test_dedicated_key_never_moves_with_a_speech_setting(host, requests, capability, provider, saved):
    store(host.router, capability, provider, BASES[provider] if saved == "explicit" else "")
    with pytest.raises(providers.SpeechProviderError):
        await invoke(host.router, capability, provider, OTHER)
    assert not requests.sent


@pytest.mark.asyncio
@pytest.mark.parametrize("provider", ["elevenlabs", "openai"])
@pytest.mark.parametrize("capability", ["tts", "stt"])
async def test_no_redirect_of_key_audio_or_text(host, requests, capability, provider):
    store(host.router, capability, provider, "")
    requests.server.redirect = True
    with pytest.raises(providers.SpeechProviderError):
        await invoke(host.router, capability, provider, "")
    assert len(requests.sent) == 1
    first, = requests.sent
    assert first.url.host in {"api.openai.com", "api.elevenlabs.io"}
    assert (TEXT.encode() if capability == "tts" else AUDIO) in first.content


@pytest.mark.asyncio
@pytest.mark.parametrize("source", ["inference", "environment", "moved-inference", "disabled"])
async def test_shared_and_environment_keys_require_the_right_speech_destination(host, monkeypatch, requests, source):
    router = host.router
    router.ensure_oauth_fresh = AsyncMock()
    router._credential_leases = lambda _: []
    monkeypatch.setenv("OPENAI_API_KEY", KEY)
    if source.endswith("inference"):
        base = OTHER if source == "moved-inference" else OPENAI
        router._credential_leases = lambda _: [SimpleNamespace(secret=KEY, base_url=base)]
        router.provider_base_url = lambda _, lease: lease.base_url
    if source == "disabled":
        store(router, "tts", "openai", OPENAI)
        router.credential_pools.cfg["cloud"]["credential_pools"]["service-tts-openai"][0]["enabled"] = False
    target = OPENAI if source in {"moved-inference", "disabled"} else OTHER
    with pytest.raises(providers.SpeechProviderError):
        await invoke(router, "tts", "openai", target)
    assert not requests.sent


@pytest.mark.asyncio
@pytest.mark.parametrize("capability", ["tts", "stt"])
@pytest.mark.parametrize("base", ["", OPENAI, "http://127.0.0.1:19090/voice", OTHER])
async def test_approved_address_stays_available(host, requests, capability, base):
    store(host.router, capability, "openai", base)
    await invoke(host.router, capability, "openai", (base or OPENAI) + "/")
    request, = requests.sent
    assert str(request.url).startswith((base or OPENAI) + "/audio/")
    assert request.headers["authorization"] == "Bearer " + KEY
    assert (TEXT.encode() if capability == "tts" else AUDIO) in request.content


@pytest.mark.asyncio
@pytest.mark.parametrize("shared", [False, True])
@pytest.mark.parametrize("failure", ["disabled", "malformed", "mixed", "invalid-enabled", "retargeted", "unreadable"])
async def test_unusable_key_record_does_not_fall_back_to_environment(host, requests, monkeypatch, shared, failure):
    router = host.router
    monkeypatch.setenv("OPENAI_API_KEY", "spare-environment-key")
    name = "openai" if shared else "service-tts-openai"
    router.credential_pools.add(name, KEY, base_url=OPENAI)
    rows = router.credential_pools.cfg["cloud"]["credential_pools"][name]
    if failure == "mixed":
        router.credential_pools.add(name, "second-key", base_url=OTHER)
    elif failure == "disabled":
        rows[0]["enabled"] = False
    elif failure == "invalid-enabled":
        rows[0]["enabled"] = "false"
    elif failure == "unreadable":
        del rows[0]["secret"]
    elif failure == "malformed":
        rows[0]["base_url"] = []
    else:
        rows[0]["base_url"] = OTHER
    router.ensure_oauth_fresh = AsyncMock()
    router._credential_leases = router.credential_pools.leases
    router.provider_base_url = lambda _, lease: lease.base_url or OPENAI
    config = {"tts": {"openai": {"base_url": OPENAI}}}
    listing = providers.catalog(router, config, local_stt_available=False)
    item = next(p for p in listing["tts_providers"] if p["id"] == "openai")
    assert not item["available"]
    assert not item["configured"]
    with pytest.raises(providers.SpeechProviderError):
        await invoke(router, "tts", "openai", OPENAI)
    assert not requests.sent


@pytest.mark.asyncio
@pytest.mark.parametrize("source", ["environment", "inference", "shared-custom", "dedicated"])
async def test_exact_address_uses_the_expected_key(host, monkeypatch, requests, source):
    router = host.router
    monkeypatch.setenv("OPENAI_API_KEY", "spare-environment-key")
    target = OTHER if source == "shared-custom" else OPENAI
    router.ensure_oauth_fresh = AsyncMock()
    router._credential_leases = router.credential_pools.leases
    router.provider_base_url = lambda _, lease: lease.base_url
    if source == "dedicated":
        router.credential_pools.add("openai", "other-inference-key", base_url=OTHER)
        store(router, "tts", "openai", OPENAI)
    elif source != "environment":
        router.credential_pools.add("openai", KEY, base_url=target)
    await invoke(router, "tts", "openai", target)
    request, = requests.sent
    assert str(request.url) == target + "/audio/speech"
    assert request.headers["authorization"] == "Bearer " + ("spare-environment-key" if source == "environment" else KEY)


@pytest.mark.asyncio
@pytest.mark.parametrize("method", ["stt", "tts", "list"])
async def test_shared_xai_key_cannot_inherit_an_unreviewed_address(host, requests, method):
    router = host.router
    router.ensure_oauth_fresh = AsyncMock()
    router._credential_leases = lambda _: [SimpleNamespace(secret=KEY, base_url="", source="pool")]
    router.provider_base_url = lambda *_: OTHER
    with pytest.raises(xai.SpeechUnavailable):
        if method == "list":
            await xai.list_voices(router)
        else:
            await invoke(router, method, "xai", "")
    assert not requests.sent


@pytest.mark.asyncio
@pytest.mark.parametrize("capability", ["stt", "tts"])
async def test_dedicated_xai_key_does_not_refresh_or_borrow_the_model_account(host, requests, capability):
    router = host.router
    router.ensure_oauth_fresh = AsyncMock()
    store(router, capability, "xai", "https://api.x.ai/v1")
    await invoke(router, capability, "xai", "")
    router.ensure_oauth_fresh.assert_not_awaited()
    request, = requests.sent
    assert str(request.url) == f"https://api.x.ai/v1/{capability}"
    assert request.headers["authorization"] == "Bearer " + KEY


@pytest.mark.asyncio
@pytest.mark.parametrize("provider", ["xai", "openai"])
async def test_key_change_while_refreshing_a_shared_account_cancels_the_request(host, requests, provider):
    router = host.router

    async def change(_):
        store(router, "tts", provider, "")

    router.ensure_oauth_fresh = change
    router._credential_leases = lambda _: [SimpleNamespace(secret="first", base_url="")]
    router.provider_base_url = lambda *_: OPENAI if provider == "openai" else "https://api.x.ai/v1"
    with pytest.raises((providers.SpeechProviderError, xai.SpeechUnavailable)):
        await invoke(router, "tts", provider, "")
    assert not requests.sent


@pytest.mark.asyncio
async def test_moving_both_model_and_voice_settings_cannot_bind_a_legacy_key(host, requests):
    router = host.router
    pool = router.credential_pools
    pool.add("openai", KEY)
    pool.cfg["cloud"]["provider_options"] = {"openai": {"base_url": OTHER}}
    router.ensure_oauth_fresh = AsyncMock()
    router._credential_leases = pool.leases
    router.provider_base_url = lambda *_: OTHER
    with pytest.raises(providers.SpeechProviderError):
        await invoke(router, "tts", "openai", OTHER)
    assert not requests.sent


@pytest.mark.asyncio
@pytest.mark.parametrize("shared", [True, False])
async def test_minimax_model_api_alias_is_only_for_shared_credentials(host, requests, shared):
    router = host.router
    base = "https://api.minimax.io/anthropic"
    router.credential_pools.add("minimax" if shared else "service-tts-minimax", KEY, base_url=base)
    router._credential_leases = router.credential_pools.leases
    router.ensure_oauth_fresh = AsyncMock()
    router.provider_base_url = lambda *_: base
    if shared:
        from speech.destination import select
        token = await select(router, "tts", providers._TTS["minimax"])
        assert token.secret == KEY
        assert token.base_url == BASES["minimax"]
    else:
        with pytest.raises(providers.SpeechProviderError):
            await invoke(router, "tts", "minimax", "")
    assert not requests.sent
