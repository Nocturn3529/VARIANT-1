import pytest


@pytest.mark.asyncio
@pytest.mark.parametrize(('alias', 'provider'), [
    ('google-antigravity', 'google-antigravity'), ('google-ai', 'google-antigravity'),
    ('antigravity', 'google-antigravity'), ('gemini-oauth', 'gemini-oauth'),
])
async def test_retired_google_account_cannot_be_selected_or_reused(alias, provider, tmp_path):
    from llm_cloud_stream import call_cloud
    from model_runtime.llama_server import LocalEngineError
    from tests.test_provider_parity_hunt import _router
    from tests.test_ws_oauth_lifecycle import Server, Socket, handlers

    server, socket = Server(), Socket()
    router = server.router = _router(tmp_path)
    router.set_oauth_tokens(provider, access_token='old-fixture', refresh_token='old-refresh', project_id='fixture-project')
    router.cfg['cloud'].update(provider=alias, fallback_chain=['anthropic'])
    assert router.oauth_status(alias) == {'provider': provider, 'stored': True, 'connected': False}
    assert not router.has_oauth(alias) and not await router.ensure_oauth_fresh(alias) and not router._credential_leases(alias)
    catalog = {row['name']: row for row in router.list_provider_info()}
    assert alias not in catalog and catalog['anthropic']['auth_methods'] == ['api_key']
    assert 'gemini-oauth' not in catalog and catalog['gemini']['auth_methods'] == ['api_key']
    with pytest.raises(LocalEngineError, match='Choose a model'):
        router.push_model_route({'mode': 'cloud', 'provider': alias, 'model': 'claude-fixture'})
    with pytest.raises(LocalEngineError, match='Choose a model'):
        _ = [item async for item in call_cloud(router, [], {})]
    api = handlers()
    await api['cloud:oauth:start'](server, socket, None, {'provider': alias, 'request_id': 'removed', 'open_browser': False})
    assert socket.sent[-1]['type'] == 'cloud:oauth:error'
    await api['cloud:oauth:disconnect'](server, socket, None, {'provider': alias})
    assert not router.oauth_status(alias)['stored']
