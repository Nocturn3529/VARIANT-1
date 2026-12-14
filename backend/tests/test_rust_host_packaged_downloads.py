import importlib.util
import os
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.test_rust_host import ROOT, native_session, provider, running
from tests.test_rust_host_browser_settings import register
from tests.test_rust_host_managed_browser import choose, pytestmark, tool
from tests.test_rust_host_managed_downloads import reports
from tests.test_rust_host_packaged import bundle, copy_package


@pytest.mark.skipif(not os.environ.get("VARIANT1_RUST_TEST_WORKER"), reason="requires a packaged worker")
def test_frozen_worker_bound_page_artifact(tmp_path, provider, reports, bundle):
    app, _, worker = bundle
    copy_package(worker)
    module = importlib.util.find_spec("playwright")
    node = shutil.which("node")
    assert module and module.origin and node
    driver = Path(module.origin).parent / "driver"
    subprocess.run([
        node, ROOT / "scripts/stage-native-playwright.js", "--app-root", app,
        "--driver", driver, "--browsers", ROOT / "backend/.playwright-browsers",
    ], check=True, timeout=120)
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
