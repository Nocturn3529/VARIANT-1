from __future__ import annotations

import asyncio
import base64
import hashlib
import json
import time
from urllib.parse import parse_qs, urlencode, urlsplit

import httpx
import pytest

import google_ai_oauth as oauth


PROJECT = 'fixture-project'
CLIENT = oauth.DesktopClient('fixture.apps.googleusercontent.com', 'fixture-client-secret')
MODEL = {'name': 'models/gemini-fixture', 'supportedGenerationMethods': ['generateContent'], 'inputTokenLimit': 8192}


@pytest.fixture(autouse=True)
def isolate_oauth_client(monkeypatch):
    monkeypatch.setattr(oauth, 'CLIENT_ID', '')
    monkeypatch.setattr(oauth, 'CLIENT_SECRET', '')


def test_client_configuration_and_project_are_validated():
    with pytest.raises(oauth.GoogleOAuthError, match='Desktop OAuth client'):
        oauth.DesktopClient.from_settings()
    with pytest.raises(oauth.GoogleOAuthError):
        oauth.DesktopClient.from_settings({'client_id': 'unrelated', 'client_secret': 's'})
    assert oauth.DesktopClient.from_settings({'client_id': CLIENT.client_id, 'client_secret': CLIENT.client_secret}) == CLIENT
    assert CLIENT.client_secret not in repr(CLIENT)
    for invalid in ('', '123fixture', 'abc', 'test-project-', 'project.invalid', 'a' * 31):
        with pytest.raises(oauth.GoogleOAuthError, match='Cloud project ID'):
            oauth.project_id(invalid)


async def callback(params, *, client_factory, wrong=False, declined=False):
    async with client_factory(trust_env=False) as browser:
        redirect = params['redirect_uri'][0]
        if wrong:
            response = await browser.get(redirect, params={'code': 'wrong', 'state': 'unrelated-state'})
            assert response.status_code == 400
        result = {'error': 'access_denied'} if declined else {'code': 'code-fixture'}
        response = await browser.get(redirect, params={**result, 'state': params['state'][0]})
        assert response.status_code == 200


@pytest.mark.asyncio
async def test_cancel_closes_callback_listener():
    ready = asyncio.Event()
    authorization = {}
    async def announce(url):
        authorization.update(parse_qs(urlsplit(url).query))
        ready.set()
    task = asyncio.create_task(oauth.login(PROJECT, CLIENT, on_authorize_url=announce, open_browser=False, callback_port=0))
    await ready.wait()
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    address = urlsplit(authorization['redirect_uri'][0])
    with pytest.raises(OSError):
        await asyncio.open_connection(address.hostname, address.port)


@pytest.mark.asyncio
async def test_refresh_and_paginated_model_discovery():
    seen = []
    def respond(request):
        if request.url == oauth.TOKEN_URL:
            form = parse_qs(request.content.decode())
            assert form['refresh_token'] == ['stored-refresh']
            assert form['client_id'] == [CLIENT.client_id]
            return httpx.Response(200, json={'access_token': 'new-access', 'expires_in': 900})
        assert request.method == 'GET' and str(request.url.copy_with(query=None)) == oauth.BASE_URL + '/models'
        assert request.headers['authorization'] == 'Bearer new-access' and request.headers['x-goog-user-project'] == PROJECT
        page = request.url.params.get('pageToken')
        seen.append(page)
        if page is None:
            return httpx.Response(200, json={'models': [MODEL], 'nextPageToken': 'next'})
        return httpx.Response(200, json={'models': [MODEL, {'name': 'models/gemini-embedding', 'supportedGenerationMethods': ['embedContent']}]})
    async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
        tokens = await oauth.refresh('stored-refresh', CLIENT, client=client)
        assert tokens.refresh_token == 'stored-refresh' and 'new-access' not in repr(tokens)
        assert await oauth.list_models(tokens.access_token, PROJECT, client=client) == [MODEL]
    assert seen == [None, 'next']


@pytest.mark.asyncio
@pytest.mark.parametrize('denied', [True, False])
async def test_declined_consent_or_project_access_fails(denied):
    requests = []
    def upstream(request):
        requests.append(request.url.host)
        if request.url == oauth.TOKEN_URL:
            return httpx.Response(200, json={'access_token': 'access-fixture', 'refresh_token': 'refresh-fixture', 'expires_in': 900})
        return httpx.Response(403, json={'error': {'message': 'private upstream response'}})
    async def on_authorize(url):
        await callback(parse_qs(urlsplit(url).query), client_factory=httpx.AsyncClient, declined=denied)
    async with httpx.AsyncClient(transport=httpx.MockTransport(upstream)) as client:
        with pytest.raises(oauth.GoogleOAuthError, match='declined' if denied else 'HTTP 403') as raised:
            await oauth.login(PROJECT, CLIENT, open_browser=False, client=client, on_authorize_url=on_authorize)
    assert requests == ([] if denied else ['oauth2.googleapis.com', 'generativelanguage.googleapis.com'])
    assert 'private upstream response' not in str(raised.value)


@pytest.mark.asyncio
async def test_gemini_api_oauth_retains_python_call_signature_usage_and_manifest(monkeypatch):
    import llm_cloud_stream as cloud
    from model_providers.registry import ProviderRegistry
    from model_runtime.prompt_cache import resolve_prompt_cache_identity
    from session_catalog.service import IPYTHON_PROVIDER_SPEC
    from tests.test_model_request_adapter_hooks import _Router, _install_transport, _assert_receipt_matches_wire
    from tool_calling import ToolCallAccumulator
    event = {'candidates': [{'content': {'parts': [
        {'text': 'Working'}, {'functionCall': {'name': 'ipython', 'args': {'category': 'Build', 'code': 'x = 7'}}, 'thoughtSignature': 'opaque-signature'}]},
        'finishReason': 'STOP'}], 'usageMetadata': {'promptTokenCount': 12, 'candidatesTokenCount': 4,
                                                  'cachedContentTokenCount': 8, 'totalTokenCount': 16}}
    captured = _install_transport(monkeypatch, cloud, 'data: ' + json.dumps(event) + '\n\n')
    router = _Router()
    profile = ProviderRegistry().get(oauth.PROVIDER)
    sink = ToolCallAccumulator()
    result = [piece async for piece in cloud.call_gemini(router, [{'role': 'user', 'content': 'Use Python'}],
        {'max_tokens': 64}, 'bearer-fixture', profile=profile, model='gemini-fixture', quota_project=PROJECT,
        tools=[IPYTHON_PROVIDER_SPEC], tool_call_sink=sink,
        prompt_cache_identity=resolve_prompt_cache_identity('chat-fixture'))]
    assert result == ['Working']
    manifest, payload = _assert_receipt_matches_wire(router, captured, adapter='gemini.generate_content')
    assert captured[0].headers['x-goog-user-project'] == PROJECT
    assert payload['contents'][0]['parts'][0]['text'] == 'Use Python'
    assert captured[0].headers['authorization'] == 'Bearer bearer-fixture'
    assert 'key=' not in str(captured[0].url)
    assert manifest['tools']['rendered'][0]['name'] == 'ipython'
    assert manifest['messages']['rendered']['count'] == 1
    assert router.usage[-1][1]['raw_usage']['cachedContentTokenCount'] == 8
    calls = sink.actions()
    assert calls[0]['tool'] == 'ipython'
    assert calls[0]['provider_replay']['gemini']['thought_signature'] == 'opaque-signature'


def test_oauth_save_failure_restores_the_previous_account(tmp_path, monkeypatch):
    from tests.test_provider_parity_hunt import _router
    router = _router(tmp_path)
    router.set_oauth_tokens(oauth.PROVIDER, access_token='old', refresh_token='old-refresh',
                            expires_at=int(time.time()) + 900, project_id='old-project')
    old = dict(router._oauth_rec(oauth.PROVIDER))
    monkeypatch.setattr(router, 'save_config', lambda: False)
    with pytest.raises(OSError, match='could not be saved'):
        router.set_oauth_tokens(oauth.PROVIDER, access_token='new', project_id='new-project', replace=True)
    assert router._oauth_rec(oauth.PROVIDER) == old
    assert router.oauth_required_for_route(oauth.PROVIDER)


def test_connected_native_oauth_route_follows_saved_account_and_explicit_revocation(tmp_path, monkeypatch):
    from tests.test_provider_parity_hunt import _router
    from session_catalog.profiles import ACTION_SURFACE
    from session_catalog.support import UnsupportedModelRoute
    router = _router(tmp_path)
    route = dict(profile=ACTION_SURFACE, provider=oauth.PROVIDER,
                 model='gemini-fixture', adapter='gemini.generate_content')
    with pytest.raises(UnsupportedModelRoute):
        router._support_matrix.validate(**route)
    save = router.save_config
    monkeypatch.setattr(router, 'save_config', lambda: False)
    with pytest.raises(OSError):
        router.set_oauth_tokens(oauth.PROVIDER, access_token='fixture', project_id=PROJECT)
    with pytest.raises(UnsupportedModelRoute):
        router._support_matrix.validate(**route)
    monkeypatch.setattr(router, 'save_config', save)
    router.set_oauth_tokens(oauth.PROVIDER, access_token='fixture', project_id=PROJECT)
    assert router._support_matrix.validate(**route).status == 'developer'
    monkeypatch.setattr(router, 'save_config', lambda: False)
    with pytest.raises(OSError):
        router.clear_oauth(oauth.PROVIDER)
    assert router._oauth_rec(oauth.PROVIDER)['access_token']
    assert router._support_matrix.validate(**route).status == 'developer'
    monkeypatch.setattr(router, 'save_config', save)
    router.replace_support_matrix([{**route, 'status': 'revoked'}])
    with pytest.raises(UnsupportedModelRoute, match='revoked'):
        router._support_matrix.validate(**route)
    router.replace_support_matrix([])
    router.clear_oauth(oauth.PROVIDER)
    with pytest.raises(UnsupportedModelRoute):
        router._support_matrix.validate(**route)


def test_oauth_encryption_failure_does_not_publish_partial_account(tmp_path, monkeypatch):
    from tests.test_provider_parity_hunt import _router
    import security.secretstore as secrets
    router = _router(tmp_path)
    router.set_oauth_tokens(oauth.PROVIDER, access_token='old', project_id='old-project')
    old = dict(router._oauth_rec(oauth.PROVIDER))
    revision = dict(router._oauth_revisions)
    def failed_encrypt(_):
        raise OSError('encryption unavailable')
    monkeypatch.setattr(secrets, 'encrypt', failed_encrypt)
    with pytest.raises(OSError, match='encryption unavailable'):
        router.set_oauth_tokens(oauth.PROVIDER, access_token='new', replace=True)
    assert router._oauth_rec(oauth.PROVIDER) == old
    assert router._oauth_revisions == revision


@pytest.mark.asyncio
async def test_project_sign_in_to_native_tool_call_and_disconnect(tmp_path, monkeypatch):
    from llm_router import LLMRouter
    from session_catalog.service import IPYTHON_PROVIDER_SPEC
    from tests.test_provider_parity_hunt import _router
    from tests.test_ws_oauth_lifecycle import Server, Socket, handlers
    from tool_calling import ToolCallAccumulator

    authorization = {}
    browser_client = httpx.AsyncClient
    class ConsentSocket(Socket):
        async def send_json(self, payload):
            await super().send_json(payload)
            if payload['type'] == 'cloud:oauth:pending':
                assert payload['request_id'] == 'google-flow'
                url = urlsplit(payload['verification_url'])
                assert url.hostname == 'accounts.google.com'
                authorization.update(parse_qs(url.query))
                assert authorization['client_id'] == [CLIENT.client_id]
                assert authorization['scope'] == [oauth.SCOPES]
                assert authorization['code_challenge_method'] == ['S256']
                await callback(authorization, client_factory=browser_client, wrong=True)

    streamed = []
    def upstream(request):
        if request.url == oauth.TOKEN_URL:
            form = parse_qs(request.content.decode())
            assert form['client_id'] == [CLIENT.client_id] and form['client_secret'] == [CLIENT.client_secret]
            verifier = form['code_verifier'][0].encode()
            challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier).digest()).decode().rstrip('=')
            assert challenge == authorization['code_challenge'][0]
            assert form['code'] == ['code-fixture'] and form['redirect_uri'] == authorization['redirect_uri']
            return httpx.Response(200, json={'access_token': 'synthetic-google-access', 'refresh_token': 'synthetic-google-refresh', 'expires_in': 3600})
        assert request.url.host == 'generativelanguage.googleapis.com'
        assert request.headers['authorization'] == 'Bearer synthetic-google-access'
        assert request.headers['x-goog-user-project'] == PROJECT and 'x-goog-api-key' not in request.headers
        if request.method == 'GET':
            assert request.url.path == '/v1beta/models'
            return httpx.Response(200, json={'models': [MODEL]})
        assert request.url.path == '/v1beta/models/gemini-fixture:streamGenerateContent'
        assert dict(request.url.params) == {'alt': 'sse'}
        body = json.loads(request.content)
        assert body['tools'][0]['functionDeclarations'][0]['name'] == 'ipython'
        streamed.append(body)
        event = {'candidates': [{'content': {'parts': [{'text': 'Using Python'}, {'functionCall': {'name': 'ipython', 'args': {'code': '7 * 6'}}}]}, 'finishReason': 'STOP'}]}
        return httpx.Response(200, text='data: ' + json.dumps(event) + '\n\n')

    monkeypatch.setattr(httpx, 'AsyncClient', lambda *args, **kwargs: browser_client(*args, transport=httpx.MockTransport(upstream), **kwargs))
    server, socket = Server(), ConsentSocket()
    api = handlers()
    server.router = _router(tmp_path)
    await api['cloud:oauth:start'](server, socket, None, {'provider': oauth.PROVIDER, 'request_id': 'google-flow',
        'project_id': PROJECT, 'open_browser': False, 'desktop_client': {'client_id': CLIENT.client_id, 'client_secret': CLIENT.client_secret}})
    await server._oauth_attempts[oauth.PROVIDER]['task']
    assert socket.sent[-1]['type'] == 'cloud:oauth:complete', socket.sent[-1]
    status = socket.sent[-1]['status']
    assert status['connected'] and status['project_id'] == PROJECT and status['desktop_client_configured']
    listen = urlsplit(authorization['redirect_uri'][0])
    with pytest.raises(OSError):
        await asyncio.open_connection(listen.hostname, listen.port)
    saved = (tmp_path / 'llm.json').read_text()
    for secret in (CLIENT.client_secret, 'synthetic-google-access', 'synthetic-google-refresh'):
        assert secret not in saved and secret not in json.dumps(socket.sent)
    config = json.loads(saved)
    router = LLMRouter(config, str(tmp_path), config_path=str(tmp_path / 'llm.json'), data_dir=str(tmp_path))
    server.router = router
    assert oauth.DesktopClient.from_saved(router._oauth_rec(oauth.PROVIDER)) == CLIENT
    assert await router.list_cloud_models(oauth.PROVIDER) == ['gemini-fixture']
    sink = ToolCallAccumulator()
    route = {'mode': 'cloud', 'provider': oauth.PROVIDER, 'model': 'gemini-fixture'}
    with router.bind_model_route(route):
        pieces = [item async for item in router.stream([{'role': 'user', 'content': 'Calculate 7 * 6'}],
            tools=[IPYTHON_PROVIDER_SPEC], tool_call_sink=sink)]
    assert pieces == ['Using Python'] and len(streamed) == 1
    assert sink.actions()[0]['tool'] == 'ipython'
    await api['cloud:oauth:disconnect'](server, socket, None, {'provider': oauth.PROVIDER})
    assert not router.has_oauth(oauth.PROVIDER) and socket.sent[-1]['type'] == 'cloud:oauth:disconnected'
    await router._manifest_bus.stop()


@pytest.mark.asyncio
@pytest.mark.parametrize('alias', ['google-antigravity', 'google-ai', 'antigravity'])
async def test_retired_subscription_cannot_be_selected_or_reused(alias, tmp_path):
    from llm_cloud_stream import call_cloud
    from model_runtime.llama_server import LocalEngineError
    from tests.test_provider_parity_hunt import _router
    from tests.test_ws_oauth_lifecycle import Server, Socket, handlers

    server, socket = Server(), Socket()
    router = server.router = _router(tmp_path)
    router.set_oauth_tokens('google-antigravity', access_token='old-fixture')
    router.cfg['cloud'].update(provider=alias, fallback_chain=['anthropic'])
    assert router.oauth_status(alias) == {'provider': 'google-antigravity', 'stored': True, 'connected': False}
    assert not router.has_oauth(alias) and not router.has_oauth(oauth.PROVIDER) and not router._credential_leases(alias)
    catalog = {row['name']: row for row in router.list_provider_info()}
    assert alias not in catalog and catalog['anthropic']['auth_methods'] == ['api_key']
    assert catalog[oauth.PROVIDER]['auth_methods'] == ['oauth'] and catalog['gemini']['auth_methods'] == ['api_key']
    with pytest.raises(LocalEngineError, match='Choose a model'):
        router.push_model_route({'mode': 'cloud', 'provider': alias, 'model': 'claude-fixture'})
    with pytest.raises(LocalEngineError, match='Choose a model'):
        _ = [item async for item in call_cloud(router, [], {})]
    api = handlers()
    await api['cloud:oauth:start'](server, socket, None, {'provider': alias, 'request_id': 'removed', 'open_browser': False})
    assert socket.sent[-1]['type'] == 'cloud:oauth:error'
    await api['cloud:oauth:disconnect'](server, socket, None, {'provider': alias})
    assert not router.oauth_status(alias)['stored']
