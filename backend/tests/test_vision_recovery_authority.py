from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from chat_session import ConnectionSession
from host_ports import build_task_turn_ports
from model_providers import ProviderRequestError
from tests.test_host_ports_stream import _host_with_stream
from model_runtime.image_fallback import describe_for_text_retry
from tests.test_image_fallback import _image
from tests.test_recovery_destination_guard import ENDPOINT, TARGET, open_router


LOCAL = {"mode": "local", "provider": "local", "model": "fixture.gguf"}


@pytest.mark.asyncio
@pytest.mark.parametrize("origin", ["tool_result", "current_user"])
async def test_local_pixel_rejection_cannot_cross_into_unrelated_cloud_account(tmp_path, monkeypatch, origin):
    router = open_router(tmp_path)
    router.save_custom_endpoint({**ENDPOINT, "make_default": True})
    router.engine.model = LOCAL["model"]
    image = {**_image(), "origin": origin}
    calls = []

    async def intercept(messages, **options):
        calls.append((router.mode, router.cloud_provider, options.get("image_b64") == image["data_b64"]))
        yield "unapproved"

    monkeypatch.setattr(router, "_stream_selected", intercept)
    monkeypatch.setattr("llm_router.httpx.AsyncClient", lambda *_a, **_kw: pytest.fail("unexpected request"))
    with router.bind_model_route(LOCAL):
        assert router.cloud_route_ready(require_vision=True)
        answer = await describe_for_text_retry(router, [image], rejected_route=router.mode)
    assert not calls
    assert answer == ""
    assert "_variant1_visual_description" not in image


def fixture(tmp_path, monkeypatch, *, vision=True):
    live = open_router(tmp_path)
    live.save_custom_endpoint({**ENDPOINT, "make_default": True})
    live.save_custom_endpoint({**ENDPOINT, "id": "custom-other", "base_url": "http://127.0.0.1:9918/v1"})
    live.engine.model = LOCAL["model"]
    live.engine.ready = True
    monkeypatch.setattr("llm_recovery.context_limit_tokens", lambda *_: 8192)
    monkeypatch.setattr("llm_router.httpx.AsyncClient", lambda *_a, **_kw: pytest.fail("unexpected request"))
    policy = {"enabled": True, "fallback_routes": [{"mode": "cloud", "provider": "custom-other", "model": "fixture"}]}
    if vision:
        policy["auxiliary_routes"] = {"vision": [TARGET]}
    live.configure_provider_recovery(policy)
    return live


@pytest.mark.asyncio
@pytest.mark.parametrize("case", ["missing", "disabled", "stale", "revoked", "manual", "opt_out",
                                  "same_model", "unbound", "cancelled", "wrong_mode", "approved"])
async def test_only_explicit_current_vision_choice_can_receive_pixels(tmp_path, monkeypatch, case):
    live = fixture(tmp_path, monkeypatch, vision=case != "missing")
    image = _image()
    calls = []

    async def selected(messages, **options):
        calls.append((live.bound_model_route(), options.get("image_b64") == image["data_b64"]))
        options["stream_diagnostics"].note_finish_reason("stop")
        yield "fixture-only description"

    monkeypatch.setattr(live, "_stream_selected", selected)
    if case == "manual":
        live.cfg["provider_recovery_authority"] = "native-manual-v1"
    if case == "disabled":
        live.configure_provider_recovery({"enabled": False, "auxiliary_routes": {"vision": [TARGET]}})
    if case == "stale":
        live.cfg["cloud"]["custom_endpoints"][0]["base_url"] = "http://127.0.0.1:9917/v1"
    if case == "same_model":
        live.configure_provider_recovery({"enabled": True, "auxiliary_routes": {"vision": [LOCAL]}})
    if case == "unbound":
        answer = await describe_for_text_retry(live, image, rejected_route="local")
    else:
        with live.bind_model_route(LOCAL, allow_recovery=case != "opt_out"):
            if case == "revoked":
                live.configure_provider_recovery(live.provider_recovery_policy())
            answer = await describe_for_text_retry(
                live, image, rejected_route="cloud" if case == "wrong_mode" else "local",
                should_stop=lambda: case == "cancelled",
            )
            assert live.bound_model_route() == LOCAL
    if case == "approved":
        assert calls == [(TARGET, True)]
        assert answer.endswith("fixture-only description")
    else:
        assert not calls
        assert not answer


@pytest.mark.asyncio
@pytest.mark.parametrize("case", ["none", "approved", "failed", "partial", "interrupted", "incomplete", "truncated", "unconfirmed"])
async def test_host_retry_needs_a_complete_approved_description_and_no_prior_effect(tmp_path, monkeypatch, case):
    live = fixture(tmp_path, monkeypatch, vision=case != "none")
    host = _host_with_stream([])
    host.router = live
    sid = "synthetic-chat"
    session = ConnectionSession(viewed_session_id=sid)
    session.active.runtime_chat_id = sid
    session.active.turn_session_id = sid
    owner = SimpleNamespace(send_json=AsyncMock())
    seen = []
    images = [_image()] * (2 if case == "incomplete" else 1)
    images = [dict(item) for item in images]

    async def selected(messages, **options):
        pixels = bool(options.get("image_b64"))
        selected = live.bound_model_route()
        seen.append((selected, pixels))
        if selected == LOCAL:
            if pixels:
                error = ProviderRequestError("local", "model does not support image input", status_code=400)
                error.model_output_observed = case == "partial"
                raise error
            assert "fixture description" in messages[-1]["content"]
            yield "answer"
        else:
            if case == "failed" or (case == "incomplete" and len(seen) > 2):
                raise ProviderRequestError(selected["provider"], "synthetic denial", status_code=403)
            if case == "interrupted":
                session.interrupt = True
            if case != "unconfirmed":
                options["stream_diagnostics"].note_finish_reason("length" if case == "truncated" else "stop")
            yield "fixture description"

    monkeypatch.setattr(live, "_stream_selected", selected)
    ports = build_task_turn_ports(host, owner, session)
    with live.bind_model_route(LOCAL):
        if case == "approved":
            turn = await ports.loop.stream([{"role": "user", "content": "fixture"}], 128, images)
            assert turn.text == "answer"
            assert seen == [(LOCAL, True), (TARGET, True), (LOCAL, False)]
        else:
            with pytest.raises(ProviderRequestError, match="does not support"):
                await ports.loop.stream([{"role": "user", "content": "fixture"}], 128, images)
            expected = [(LOCAL, True)]
            if case in {"failed", "interrupted", "incomplete", "truncated", "unconfirmed"}:
                expected.append((TARGET, True))
            if case == "incomplete":
                expected.append((TARGET, True))
            assert seen == expected
        assert live.bound_model_route() == LOCAL


@pytest.mark.asyncio
@pytest.mark.parametrize("case", ["revoked", "edited", "replaced", "original_route"])
async def test_late_vision_result_cannot_approve_a_second_image(tmp_path, monkeypatch, case):
    live = fixture(tmp_path, monkeypatch)
    images = [_image(), _image()]
    seen = []

    async def selected(_messages, **_options):
        seen.append(live.bound_model_route())
        if case == "revoked":
            live.configure_provider_recovery({"enabled": False})
        elif case == "edited":
            live.cfg["cloud"]["custom_endpoints"][0]["base_url"] = "http://127.0.0.1:9071"
        elif case == "original_route":
            live.engine.port += 1
        else:
            images[0]["data_b64"] = "bW9kaWZpZWQ="
        _options["stream_diagnostics"].note_finish_reason("stop")
        yield "late result"

    monkeypatch.setattr(live, "_stream_selected", selected)
    with live.bind_model_route(LOCAL):
        assert await describe_for_text_retry(live, images, rejected_route="local") == ""
    assert seen == [TARGET]
    assert all("_variant1_visual_description" not in image for image in images)


@pytest.mark.asyncio
async def test_cached_description_cannot_float_across_images_or_new_approvals(tmp_path, monkeypatch):
    live = fixture(tmp_path, monkeypatch)
    image = _image()
    seen = []

    async def selected(_messages, **_options):
        seen.append(live.bound_model_route())
        _options["stream_diagnostics"].note_finish_reason("stop")
        yield f"synthetic reply {len(seen)}"

    monkeypatch.setattr(live, "_stream_selected", selected)
    with live.bind_model_route(LOCAL):
        for _ in range(2):
            assert (await describe_for_text_retry(live, image, rejected_route="local")).endswith("reply 1")
        image["data_b64"] = "bW9kaWZpZWQ="
        assert (await describe_for_text_retry(live, image, rejected_route="local")).endswith("reply 2")
    live.configure_provider_recovery(live.provider_recovery_policy())
    with live.bind_model_route(LOCAL):
        assert (await describe_for_text_retry(live, image, rejected_route="local")).endswith("reply 3")
    assert seen == [TARGET] * 3


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [400, 404, 413, 415, 422])
async def test_modality_failure_is_never_a_generic_provider_failure(tmp_path, monkeypatch, status):
    from tests.test_provider_recovery import consume

    live = fixture(tmp_path, monkeypatch, vision=False)
    seen = []

    async def selected(_messages, **options):
        seen.append(live.bound_model_route())
        if live.mode == "local":
            raise ProviderRequestError("local", "unsupported image input", status_code=status)
        yield "wrong recipient"

    monkeypatch.setattr(live, "_stream_selected", selected)
    with live.bind_model_route(LOCAL):
        with pytest.raises(ProviderRequestError, match="unsupported image input"):
            await consume(live, image_b64=[_image()])
    assert seen == [LOCAL]


@pytest.mark.asyncio
async def test_review_does_not_override_direct_user_attachment_to_selected_cloud(tmp_path, monkeypatch):
    from tests.test_provider_recovery import consume

    live = fixture(tmp_path, monkeypatch)
    image = {**_image(), "origin": "current_user"}
    sent = []

    async def selected(_messages, **options):
        sent.append((live.bound_model_route(), options["image_b64"]))
        yield "direct"

    monkeypatch.setattr(live, "_stream_selected", selected)
    with live.bind_model_route(TARGET):
        assert await consume(live, image_b64=[image]) == ["direct"]
    assert sent == [(TARGET, [image])]


@pytest.mark.asyncio
async def test_auto_vision_does_not_switch_local_to_cloud_on_its_own(tmp_path, monkeypatch):
    from model_runtime import vision

    live = fixture(tmp_path, monkeypatch, vision=False)
    monkeypatch.setattr(live, "_stream_selected", lambda *a, **kw: pytest.fail("unexpected model call"))
    with live.bind_model_route(LOCAL):
        assert live.cloud_route_ready(require_vision=True)
        with pytest.raises(vision.VisionUnavailable, match="No configured"):
            await vision.describe(live, b"synthetic")


@pytest.mark.asyncio
@pytest.mark.parametrize("replaced", ["earlier", "later"])
async def test_image_set_is_bound_through_last_vision_result(tmp_path, monkeypatch, replaced):
    live = fixture(tmp_path, monkeypatch)
    images = [_image(), _image()]
    original = images[0]["data_b64"]
    calls = []

    async def selected(_messages, **options):
        calls.append(options["image_b64"])
        if replaced == "later" and len(calls) == 1:
            images[1]["data_b64"] = "bW9kaWZpZWQ="
        if replaced == "earlier" and len(calls) == 2:
            images[0]["data_b64"] = "bW9kaWZpZWQ="
        options["stream_diagnostics"].note_finish_reason("stop")
        yield "old image"

    monkeypatch.setattr(live, "_stream_selected", selected)
    with live.bind_model_route(LOCAL):
        assert await describe_for_text_retry(live, images, rejected_route="local") == ""
    assert calls == [original] * (2 if replaced == "earlier" else 1)
    assert all("_variant1_visual_description" not in image for image in images)
