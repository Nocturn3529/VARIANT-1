"""A pending browser session must retain its original service key."""

import json
import os

import pytest

from tests.test_rust_host import BINARY, native_session, provider, running
from tests.test_rust_host_credentials import FIRST, SECOND, selected
from tests.test_rust_host_managed_browser import choose
from tests.test_rust_host_service_key_review import EXA, HUB, apply, get
from tests.test_rust_host_service_settings import change, settings
from tests.test_rust_host_web import disabled


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")

BROWSER = ("browser", "browserbase")
SECOND_BROWSER = ("browser", "browser-use")
THIRD_BROWSER = ("browser", "firecrawl")


@pytest.mark.skipif(os.environ.get("VARIANT1_RUST_TEST_BROWSER") != "1", reason="needs the browser catalog")
def test_confirmed_cloud_selection_prevents_edits_until_released(tmp_path, provider, selected, disabled):
    _, config = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        first = get(ws, sid)
        before = config.read_bytes()
        cloud = {"mode": "cloud", "cloud_provider": SECOND_BROWSER[1]}
        assert choose(ws, sid, 0, selection=cloud)["ok"]
        apply(ws, first, SECOND_BROWSER, ok=False)
        assert config.read_bytes() == before
        _, available = get(ws, sid)
        assert SECOND_BROWSER not in available and BROWSER in available
        assert choose(ws, sid, 1, "local", {"mode": "embedded"})["ok"]
        apply(ws, get(ws, sid), SECOND_BROWSER)
        assert not (tmp_path / "data/browser/profiles").exists()
        assert not provider.calls and not provider.searches
        host.shutdown()


def receipt(root, native):
    path = root / "data/browser/profiles"
    if native:
        path = path / "native" / ("a" * 64) / "profiles" / ("b" * 64)
    else:
        path = path / ("profile_" + "4" * 32)
    path.mkdir(parents=True)
    return path / "cloud-lease.json"


@pytest.mark.parametrize("native", [False, True])
def test_compatibility_editor_respects_an_outstanding_cloud_lease(tmp_path, provider, selected, disabled, native):
    _, config = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        row = change(ws, settings(ws)["browser:browserbase"], FIRST)
        before = config.read_bytes()
        path = receipt(tmp_path, native)
        path.write_text(json.dumps({"provider": BROWSER[1], "state": "active", "id": "abc123"}))
        assert not settings(ws)["browser:browserbase"]["editable"]
        change(ws, row, None if native else SECOND, error="revision_conflict")
        assert config.read_bytes() == before and not provider.calls and not provider.searches
        host.shutdown()


def test_python_and_native_hosts_preserve_the_key_for_a_saved_native_lease(tmp_path, provider, selected, disabled):
    _, config = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        apply(ws, get(ws, sid), BROWSER)
        host.shutdown()
    path = receipt(tmp_path, True)
    path.write_text(json.dumps({"provider": BROWSER[1], "state": "active", "id": "abc123"}))
    original = path.read_bytes()
    def record():
        return json.loads(config.read_bytes())["cloud"]["credential_pools"]["service-browser-browserbase"]
    before = record()
    for mode in ("adapter", "native"):
        with running(tmp_path, mode=mode) as host, host.ws() as ws:
            if mode == "native":
                native_session(ws)
            inventory = settings(ws)
            row = inventory["browser:browserbase"]
            assert not row["editable"] and inventory["browser:firecrawl"]["editable"]
            change(ws, row, None, error="revision_conflict")
            host.shutdown()
        assert path.read_bytes() == original and record() == before
    assert not provider.calls and not provider.searches


@pytest.mark.parametrize("target", [BROWSER, SECOND_BROWSER, THIRD_BROWSER])
def test_idle_cloud_provider_accepts_only_a_reviewed_dedicated_key(tmp_path, provider, selected, disabled, target):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        first = get(ws, sid)
        assert not first[1][target]["active"]
        apply(ws, first, target)
        assert settings(ws)[":".join(target)]["stored"]
        if target == THIRD_BROWSER:
            assert not settings(ws)["web:firecrawl"]["stored"]
        apply(ws, get(ws, sid), target, None, "clear")
        assert not settings(ws)[":".join(target)]["stored"]
        assert not provider.calls and not provider.searches
        host.shutdown()


@pytest.mark.parametrize("native", [False, True])
@pytest.mark.parametrize("lease", [
    {"state": "active", "id": "abc123"},
    {"state": "creating"},
    {"state": "unknown"},
])
def test_browser_receipt_revokes_pending_review_and_protects_only_its_provider(
        tmp_path, provider, selected, disabled, native, lease):
    _, config = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        apply(ws, get(ws, sid), BROWSER)
        current = get(ws, sid)
        assert current[1][BROWSER]["stored"]
        before = config.read_bytes()
        path = receipt(tmp_path, native)
        path.write_text(json.dumps({"provider": BROWSER[1], **lease}))
        original = path.read_bytes()
        apply(ws, current, BROWSER, None if native else SECOND, "changed", ok=False)
        _, rows = get(ws, sid)
        assert BROWSER not in rows and {HUB, EXA, SECOND_BROWSER, THIRD_BROWSER} <= rows.keys()
        assert path.read_bytes() == original
        assert config.read_bytes() == before and not provider.calls
        path.write_text(json.dumps({"provider": BROWSER[1], "state": "closed"}))
        apply(ws, get(ws, sid), BROWSER, None, "after-release")
        assert not provider.calls and not provider.searches
        host.shutdown()


@pytest.mark.parametrize("native", [False, True])
def test_unreadable_receipt_hides_browser_controls_alone(tmp_path, provider, selected, disabled, native):
    path = receipt(tmp_path, native)
    path.write_bytes(b"unreadable")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        _, rows = get(ws, native_session(ws))
        assert not any(service == "browser" for service, _ in rows)
        assert HUB in rows and EXA in rows
        assert path.read_bytes() == b"unreadable" and not provider.calls
        host.shutdown()
