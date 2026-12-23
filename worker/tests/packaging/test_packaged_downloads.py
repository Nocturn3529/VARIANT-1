import importlib.util
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

import pytest

from tests.host.test_host import ROOT, native_session, provider, running
from tests.browser.test_browser_settings import register
from tests.browser.test_managed_browser import choose, pytestmark, tool
from tests.browser.test_managed_downloads import reports
from tests.packaging.test_native_stage import stage, verify
from tests.packaging.test_packaged import SUFFIX, WORKER, bundle, copy_package
from tests.packaging.test_release_handoff import use_host


@pytest.mark.skipif(not os.environ.get("VARIANT1_RUST_TEST_WORKER"), reason="requires a packaged worker")
def test_frozen_worker_bound_page_artifact(tmp_path, provider, reports, bundle):
    app, _, worker = bundle
    copy_package(worker)
    module = importlib.util.find_spec("playwright")
    node = shutil.which("node")
    assert module and module.origin and node
    driver = Path(module.origin).parent / "driver"
    subprocess.run([
        node, ROOT / "scripts/packaging/stage-native-playwright.js", "--app-root", app,
        "--driver", driver, "--browsers", ROOT / "worker/.playwright-browsers",
    ], check=True, timeout=120)
    check_download(tmp_path, provider, reports, app, worker)


@pytest.mark.skipif(not WORKER, reason="requires a packaged worker")
def test_native_stage_preserves_download_binding_after_move(tmp_path, provider, reports, tmp_path_factory):
    with TemporaryDirectory(prefix="browser-", dir=tmp_path_factory.getbasetemp()) as staging:
        home = Path(staging)
        desktop = home / ("test desktop" + SUFFIX)
        desktop.write_bytes(b"test only, never launched")
        desktop.chmod(0o700)
        before = home / "Original.app"
        result = stage(home, desktop, WORKER, before, 0, "--managed-browser-from", ROOT)
        record = home / "stage.json"
        record.write_text(json.dumps(result), encoding="utf-8")
        moved = before.rename(home / "Moved Ω.app")
        checked = verify(home, moved, record)
        assert checked["managed_browser_sha256"] == result["managed_browser_sha256"]
        app = moved / "Contents/Resources" if sys.platform == "darwin" else moved
        host = app / "bin" / ("variant1-host" + SUFFIX)
        worker = app / "bin" / ("variant1-worker" + SUFFIX)
        with use_host(host, app):
            check_download(tmp_path, provider, reports, app, worker)
        assert verify(home, moved, record) == checked


def check_download(tmp_path, provider, reports, app, worker):
    assert not (app / "worker").exists()
    assert not (app / "backend").exists()
    url, calls = reports
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        assert choose(ws, chat, 0)["ok"]
        out = tool(ws, provider, chat, "file-tab-frozen", f"""
import sys
assert getattr(sys, 'frozen', False)
from pathlib import Path
assert Path(sys.executable).samefile({str(worker)!r})
page = browser.new_page(url={url + '/file?private-marker'!r})
assert isinstance(page.metadata['download']['artifact'], dict)
blob = page.download['artifact']
expected = b'\\x00test-file-only\\xff'
assert blob.read_bytes() == expected
assert blob.ref == page['downloads'][0]['artifact'].ref
assert page.observe().download['artifact'].read_bytes() == expected
print('exact-file')
""")
        assert "exact-file" in out, out
        assert calls == ["/file?private-marker"]
        host.shutdown()
