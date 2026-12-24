"""Exercise the public Python browser signatures on a disposable local page."""

import json

import pytest

from tests.host.test_host import finish, native_session, provider, running, submit
from tests.browser.test_browser_settings import register
from tests.browser.test_managed_browser import choose, pytestmark
from tests.browser.test_managed_observations import forms


def image_count(messages):
    return sum(part.get("type") == "image_url" for msg in messages
               if isinstance(msg["content"], list) for part in msg["content"])


def execute(tmp_path, provider, url, code, *, image=False):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        assert choose(ws, chat, 0)["ok"]
        tool = {"category": "explore", "code": "site=" + repr(url) + "\n" + code}
        provider.tool = lambda prompt: tool if len(provider.calls) == 1 else None
        submit(ws, chat, "check", "check")
        finish(ws, chat, "check")
        assert len(provider.calls) == 2
        messages = provider.calls[-1]["messages"]
        assert image_count(messages) == int(image)
        result, = (json.loads(row["content"]) for row in messages if row["role"] == "tool")
        assert result["status"] == "ok" and result["text"].strip() == "verified", result["text"]
        if image:
            provider.tool = None
            submit(ws, chat, "next", "continue")
            finish(ws, chat, "next")
            assert len(provider.calls) == 3
            assert image_count(provider.calls[-1]["messages"]) == 0
        host.shutdown()


@pytest.mark.parametrize("command", [
    "browser.click(button, None, True)",
    "browser.navigate(site + '/draft', None, None, None, None, None, None, True)",
])
def test_old_browser_constraints_never_request_images(tmp_path, provider, forms, command):
    site, visits = forms
    click = command.startswith("browser.click")
    execute(tmp_path, provider, site, f"""
page = browser.new_page(url=site + '/block')
initial = page.observe()
button = initial.elements[1]
session = initial.session
prior = session.history('operations')
try:
    result = {command}
except Exception as exc:
    assert {click!r} and exc.receipt['status'] == 'failed', str(exc)
    assert session.history('operations') == prior
else:
    assert not {click!r}
    assert result.get('image') is None and not result.snapshot.get('screenshot_artifact_ref')
    ops = session.history('operations')
    assert ops[1:] == prior
    assert ops[0]['kind'] == 'navigate' and ops[0]['state'] == 'committed'
    assert ops[0]['operation_id'] == result.operation_id
print('verified')
""")
    assert visits == (["/block"] if click else ["/block", "/draft"])


def test_browser_positional_read_fill_and_click(tmp_path, provider, forms):
    site, visits = forms
    execute(tmp_path, provider, site, """
draft = browser.navigate(site + '/draft')
view = browser.read(1200, 20, False, False)
browser.fill(view.elements[0], 'bounded', False)
assert 'bounded' in browser.read().text
page = browser.new_page(url=site + '/block')
button = page.observe().elements[1]
browser.click(button, None, False, None, None, False)
browser.click(page.observe().elements[0])
assert 'dispatched' in page.observe().text
print('verified')
""")
    assert visits == ["/draft", "/block"]


def test_browser_constraints_checked_before_dispatch(tmp_path, provider, forms):
    site, visits = forms
    execute(tmp_path, provider, site, """
initial = browser.navigate(site + '/block', kind='managed', profile_id='external',
                           headless=True, persistent_profile=True, metadata={})
button = initial.elements[1]
session = initial.session
prior = session.history('operations')
def rejected(op, *args, **options):
    try:
        op(*args, include_screenshot=True, **options)
    except Exception:
        return
    raise AssertionError('unexpected browser dispatch')

for options in ({'kind':'embedded'}, {'profile_id':'builtin'}, {'profile_name':'other'},
                {'persistent_profile':False}, {'headless':False}, {'metadata':{'mode':'other'}},
                {'headless':1}, {'persistent_profile':1}, {'session_id':'other'}):
    rejected(browser.navigate, site + '/draft', **options)
for options in ({'force':True}, {'position':{'x':0, 'y':1}}, {'timeout_ms':80}, {'timeout':30}):
    rejected(browser.click, button, **options)
assert session.history('operations') == prior
print('verified')
""")
    assert visits == ["/block"]


@pytest.mark.parametrize("command", [
    "browser.read(1000, 5, False, True)",
    "browser.fill(field, 'hello', True)",
    "browser.click(field, None, False, None, None, True)",
    "browser.navigate(site + '/block', None, None, None, 'managed', None, None, True, True, False, True)",
    "browser.read(include_screenshot=True)",
    "view.page.observe(1200, 20, False, True)",
    "view.page.observe(1200, 20, True, True)",
    "view.page.observe(include_screenshot=True)",
    "view.page.navigate(site + '/block', '', True)",
    "view.page.fill(field, 'local', True)",
    "view.page.wait('input', state='attached', timeout_ms=1000, include_screenshot=True)",
    "field.click(True)",
    "field.fill('local', True)",
    "field.hover(True)",
    "field.keys('End', True)",
])
def test_reviewed_browser_image_reaches_only_next_request(tmp_path, provider, forms, command):
    site, visits = forms
    execute(tmp_path, provider, site, f"""
view = browser.navigate(site + '/draft')
field = view.elements[0]
result = {command}
rows = view.session.history('operations', operation_id=result.operation_id)
assert len(rows) == 1 and rows[0]['state'] == 'committed'
print('verified')
""", image=True)
    assert visits == (["/draft", "/block"] if "navigate" in command else ["/draft"])


def test_page_observe_html_flag_cannot_request_an_image(tmp_path, provider, forms):
    site, visits = forms
    execute(tmp_path, provider, site, """
page = browser.new_page(site + '/draft')
view = page.observe(1200, 20, True)
assert view.snapshot['html_sanitized'] and view.html_ref
assert not view.get('image') and not view.snapshot.get('screenshot_artifact_ref')
print('verified')
""")
    assert visits == ["/draft"]


def test_optional_null_target_keeps_the_selected_page_but_invalid_ids_still_fail(tmp_path, provider, forms):
    site, visits = forms
    execute(tmp_path, provider, site, """
view = browser.navigate(site + '/draft')
assert browser.read(target_id=None).page.id == view.page.id
try:
    browser.navigate(site + '/block', target_id='')
except Exception as exc:
    assert exc.receipt['status'] == 'failed'
else:
    raise AssertionError('An empty target is not the default page')
print('verified')
""")
    assert visits == ["/draft"]
