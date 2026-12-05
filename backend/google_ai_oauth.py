from __future__ import annotations

import asyncio
import base64
from dataclasses import dataclass, field
import hashlib
import inspect
import os
import re
import secrets
import time
from urllib.parse import parse_qs, urlencode, urlsplit
import webbrowser

import httpx


PROVIDER = 'gemini-oauth'
BASE_URL = 'https://generativelanguage.googleapis.com/v1beta'
AUTH_URL = 'https://accounts.google.com/o/oauth2/v2/auth'
TOKEN_URL = 'https://oauth2.googleapis.com/token'
CLIENT_ID = os.environ.get('VARIANT1_GOOGLE_OAUTH_CLIENT_ID', '').strip()
CLIENT_SECRET = os.environ.get('VARIANT1_GOOGLE_OAUTH_CLIENT_SECRET', '').strip()
SCOPES = 'https://www.googleapis.com/auth/cloud-platform'
CALLBACK_TIMEOUT = 600


class GoogleOAuthError(RuntimeError):
    pass


def project_id(value):
    if not isinstance(value, str) or not re.fullmatch(r'[a-z][a-z0-9-]{4,28}[a-z0-9]', value):
        raise GoogleOAuthError('Enter a Google Cloud project ID (6–30 lowercase letters, digits or hyphens).')
    return value


@dataclass(frozen=True, slots=True)
class DesktopClient:
    client_id: str
    client_secret: str = field(repr=False)

    @classmethod
    def from_settings(cls, value=None):
        if value is None:
            value = {'client_id': CLIENT_ID, 'client_secret': CLIENT_SECRET}
        if not isinstance(value, dict):
            raise GoogleOAuthError('Choose a Google Desktop OAuth client file.')
        identifier = value.get('client_id')
        secret = value.get('client_secret')
        if (not isinstance(identifier, str) or len(identifier) > 256
                or not re.fullmatch(r'[A-Za-z0-9_-]+\.apps\.googleusercontent\.com', identifier)
                or not isinstance(secret, str) or not 1 <= len(secret) <= 512
                or not secret.isascii() or not secret.isprintable() or any(c.isspace() for c in secret)):
            raise GoogleOAuthError('Choose the JSON file for a Google Desktop OAuth client.')
        return cls(identifier, secret)

    @classmethod
    def from_saved(cls, record):
        if record.get('client_id') and record.get('client_secret'):
            from security.secretstore import decrypt
            return cls.from_settings({'client_id': record['client_id'], 'client_secret': decrypt(record['client_secret'])})
        return cls.from_settings()


@dataclass(frozen=True, slots=True)
class TokenSet:
    access_token: str = field(repr=False)
    refresh_token: str = field(repr=False)
    expires_at: int
    token_type: str = 'Bearer'
    scope: str = SCOPES


def headers(access_token, project):
    return {'Authorization': 'Bearer ' + access_token, 'x-goog-user-project': project_id(project)}


def _tokens(value: dict, *, previous_refresh='') -> TokenSet:
    access = value.get('access_token') if isinstance(value, dict) else None
    if not isinstance(access, str) or not access.strip():
        raise GoogleOAuthError('Google did not return an access token.')
    refresh_token = value.get('refresh_token') or previous_refresh
    token_type = value.get('token_type', 'Bearer')
    if not isinstance(refresh_token, str) or not isinstance(token_type, str) or token_type.lower() != 'bearer':
        raise GoogleOAuthError('Google returned an invalid OAuth grant.')
    try:
        expiry = int(value.get('expires_in', 0))
    except (TypeError, ValueError):
        expiry = 0
    if expiry <= 0:
        raise GoogleOAuthError('Google did not return a valid token lifetime.')
    return TokenSet(access, refresh_token, int(time.time()) + expiry, 'Bearer', str(value.get('scope') or SCOPES))


async def _request(client, method, url, **kwargs):
    response = await client.request(method, url, **kwargs)
    if response.status_code != 200:
        message = 'Google OAuth token exchange' if url == TOKEN_URL else 'Gemini API model listing'
        hint = ''
        if url != TOKEN_URL and response.status_code == 403:
            hint = ' Check that the Generative Language API is enabled and your account can use this project’s quota.'
        raise GoogleOAuthError(f'{message} returned HTTP {response.status_code}.{hint}')
    try:
        value = response.json()
    except ValueError:
        raise GoogleOAuthError('Google returned an unreadable response.') from None
    if not isinstance(value, dict):
        raise GoogleOAuthError('Google returned an invalid response.')
    return value


async def list_models(access_token, project, *, client):
    auth = headers(access_token, project)
    params = {'pageSize': 1000}
    models = {}
    seen = set()
    while True:
        page = await _request(client, 'GET', BASE_URL + '/models', headers=auth, params=params)
        if not isinstance(page.get('models', []), list):
            raise GoogleOAuthError('Google returned an invalid model catalog.')
        for row in page.get('models', []):
            if not isinstance(row, dict):
                continue
            name = row.get('name')
            methods = row.get('supportedGenerationMethods') or []
            if (isinstance(name, str) and re.fullmatch(r'models/gemini-[A-Za-z0-9._-]+', name)
                    and isinstance(methods, list) and ('generateContent' in methods or 'streamGenerateContent' in methods)):
                models[name] = row
        token = page.get('nextPageToken')
        if not token:
            return list(models.values())
        if not isinstance(token, str) or token in seen:
            raise GoogleOAuthError('Google returned an invalid catalog page token.')
        seen.add(token)
        params = {**params, 'pageToken': token}


async def login(project, desktop_client, *, on_authorize_url=None, open_browser=True, client=None, callback_port=0):
    project = project_id(project)
    verifier = secrets.token_urlsafe(64)
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip('=')
    state = secrets.token_urlsafe(32)
    future = asyncio.get_running_loop().create_future()
    handlers = set()

    async def receive(reader, writer):
        task = asyncio.current_task()
        handlers.add(task)
        status, text = '400 Bad Request', 'This sign-in callback is invalid.'
        try:
            request = await asyncio.wait_for(reader.readuntil(b'\r\n\r\n'), 10)
            line = request.split(b'\r\n', 1)[0].decode('ascii')
            method, target, _ = line.split(' ', 2)
            parsed = urlsplit(target)
            query = parse_qs(parsed.query)
            received_state = query.get('state', [''])[0]
            valid = (method == 'GET' and parsed.path == '/oauth-callback' and received_state.isascii()
                     and secrets.compare_digest(received_state, state))
            if valid and not future.done():
                if query.get('error'):
                    status, text = '200 OK', 'Sign-in cancelled. You can return to VARIANT-1.'
                    future.set_exception(GoogleOAuthError('Google sign-in was declined.'))
                elif len(query.get('code', [])) == 1:
                    future.set_result(query['code'][0])
                    status, text = '200 OK', 'Authorization received. Return to VARIANT-1 to see whether the project is connected.'
        except (OSError, ValueError, asyncio.TimeoutError, asyncio.IncompleteReadError, asyncio.LimitOverrunError):
            pass
        finally:
            body = text.encode()
            try:
                writer.write(f'HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {len(body)}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n'.encode() + body)
                await writer.drain()
            except OSError:
                pass
            writer.close()
            try:
                await writer.wait_closed()
            except OSError:
                pass
            handlers.discard(task)

    server = await asyncio.start_server(receive, '127.0.0.1', callback_port, limit=16384)
    redirect = f'http://127.0.0.1:{server.sockets[0].getsockname()[1]}/oauth-callback'
    url = AUTH_URL + '?' + urlencode({'client_id': desktop_client.client_id, 'redirect_uri': redirect, 'response_type': 'code',
        'scope': SCOPES, 'state': state, 'access_type': 'offline', 'prompt': 'consent select_account',
        'code_challenge': challenge, 'code_challenge_method': 'S256'})
    own = client is None
    client = client or httpx.AsyncClient(timeout=30, trust_env=False, follow_redirects=False)
    try:
        if on_authorize_url:
            announced = on_authorize_url(url)
            if inspect.isawaitable(announced):
                await announced
        if open_browser:
            await asyncio.to_thread(webbrowser.open, url)
        code = await asyncio.wait_for(future, CALLBACK_TIMEOUT)
        raw = await _request(client, 'POST', TOKEN_URL, data={
            'client_id': desktop_client.client_id, 'client_secret': desktop_client.client_secret, 'code': code,
            'grant_type': 'authorization_code', 'redirect_uri': redirect, 'code_verifier': verifier})
        token = _tokens(raw)
        if not token.refresh_token:
            raise GoogleOAuthError('Google did not grant offline access. Reconnect and approve access.')
        if not await list_models(token.access_token, project, client=client):
            raise GoogleOAuthError('This project returned no Gemini chat models. Check the Gemini API and project access.')
        return token
    finally:
        server.close()
        await server.wait_closed()
        for task in tuple(handlers):
            task.cancel()
        if handlers:
            await asyncio.gather(*handlers, return_exceptions=True)
        if not future.done():
            future.cancel()
        if own:
            await client.aclose()


async def refresh(refresh_token, desktop_client, *, client=None):
    own = client is None
    client = client or httpx.AsyncClient(timeout=30, trust_env=False, follow_redirects=False)
    try:
        raw = await _request(client, 'POST', TOKEN_URL, data={'grant_type': 'refresh_token',
            'refresh_token': refresh_token, 'client_id': desktop_client.client_id, 'client_secret': desktop_client.client_secret})
        return _tokens(raw, previous_refresh=refresh_token)
    finally:
        if own:
            await client.aclose()
