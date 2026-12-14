"""Native inference settings use an isolated profile and never launch a target."""

import json
import sys
import tempfile
import threading
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_inference import PRIVATE, ask, save

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@contextmanager
def local_api(*, redirect=False, wait=None):
    seen = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            seen.append((self.path, self.headers.get("Authorization")))
            if self.path == "/v1/models" and wait:
                wait[0].set()
                wait[1].wait(6)
            if self.path == "/v1/models" and redirect:
                self.send_response(302)
                self.send_header("Location", "/should-not-follow")
                self.end_headers()
                return
            value = {
                "/v1/models": {"data": [{"id": "fixture"}, {"private": PRIVATE}]},
                "/status": {"engine_ready": True, "status": "ok", "extra": PRIVATE},
                "/recipes": {"items": [{"name": "local", "id": "rc", "arguments": [PRIVATE]}]},
                "/health": {"ok": True, "auth": PRIVATE},
            }.get(self.path, [])
            data = json.dumps(value).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", seen
        finally:
            server.shutdown()
            thread.join(5)


def edit(ws, operation, category, *, removed=False, **payload):
    topic = f"inference:{operation}"
    action = "removed" if removed else "saved"
    reply = ask(ws, topic, f"inference:{category}:{action}", **payload)
    page = frame(ws, f"inference:{category}s", request_id=topic)
    assert PRIVATE not in json.dumps(page)
    return reply, page["items"]


def test_settings_merge_is_private_scoped_and_versioned(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        settings = {"name": "Demo Δ", "runtime_id": "mlx", "model": "example/model",
                    "environment": {"PRIVATE_FIXTURE": PRIVATE},
                    "arguments": ["--host", "untrusted", "--port=9", "--example", PRIVATE]}
        saved, listing = edit(ws, "recipe:save", "recipe", recipe=settings)
        original = saved["recipe"]
        assert listing == [original]
        assert original["launch_options_redacted"] and original["arguments"] == []
        assert original["endpoint"] == "http://127.0.0.1:8080"
        path = tmp_path / "data/inference/recipes.json"
        row, = json.loads(path.read_text())["items"]
        assert row["arguments"] == ["--example", PRIVATE]
        assert row["environment"] == settings["environment"]
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            native_session(detached)
            denied = ask(detached, "inference:recipe:remove", "error", id=original["id"])
            assert denied["error"] == "main_deck_required"
        updated = dict(original, name="Updated")
        saved, items = edit(ws, "recipe:save", "recipe", recipe=updated,
                            expected_updated_at=original["updated_at"])
        assert saved["recipe"]["name"] == "Updated" and len(items) == 1
        row, = json.loads(path.read_text())["items"]
        assert row["arguments"] == ["--example", PRIVATE] and row["environment"] == settings["environment"]
        before = path.read_bytes()
        assert ask(ws, "inference:recipe:save", "error", recipe=original,
                   expected_updated_at=original["updated_at"])["error"] == "inference_change_rejected"
        assert path.read_bytes() == before
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        assert ask(ws, "inference:recipes")["items"] == items
        reply, rows = edit(ws, "recipe:remove", "recipe", removed=True, id=original["id"])
        assert reply["removed"] and not rows
        assert not json.loads(path.read_text())["items"]


def test_import_uses_the_saved_node_and_prevents_dangling_references(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        saved, nodes = edit(ws, "node:save", "node", node={
            "name": "Private fixture", "base_url": "http://127.0.0.1:7/v1/",
            "api_key_env": "TEST_NODE_TOKEN"})
        node = saved["node"]
        assert nodes == [node] and node["base_url"] == "http://127.0.0.1:7"
        saved, recipes = edit(ws, "node:recipe:import", "recipe", node_id=node["id"],
                              recipe={"id": "one", "name": "Example", "model_id": "remote",
                                      "endpoint": "https://invalid.example", "environment": {"HIDDEN": PRIVATE}})
        recipe = saved["recipe"]
        assert recipes == [recipe] and recipe["remote_recipe_id"] == "one"
        assert recipe["model"] == "remote" and recipe["endpoint"] == node["base_url"]
        assert PRIVATE not in (tmp_path / "data/inference/recipes.json").read_text()
        assert ask(ws, "inference:node:remove", "error", id=node["id"])["error"] == "inference_change_rejected"
        edit(ws, "recipe:remove", "recipe", removed=True, id=recipe["id"])
        reply, empty = edit(ws, "node:remove", "node", removed=True, id=node["id"])
        assert reply["removed"] and not empty


def test_reject_ambiguous_store_and_invalid_settings_without_overwrite(tmp_path):
    path = save(tmp_path, "recipes", [{"id": "dup"}, {"id": "dup"}])
    original = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        reply = ask(ws, "inference:recipe:remove", "error", id="dup")
        assert reply["error"] == "inference_change_rejected" and path.read_bytes() == original
        for address in ["file:///private", "https://user:pass@invalid.example", "http://localhost/?token=hidden"]:
            reply = ask(ws, "inference:node:save", "error", node={"base_url": address})
            assert reply["error"] == "inference_change_rejected"
        assert not (Path(tmp_path) / "data/inference/remote_nodes.json").exists()


def test_probe_is_explicit_projects_only_allowed_fields_and_invalidates_on_edit(tmp_path):
    with local_api() as (base, seen), running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        saved, _ = edit(ws, "node:save", "node", node={"base_url": base})
        node = saved["node"]
        assert not seen
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as other:
            native_session(other)
            assert ask(other, "inference:node:probe", "error", id=node["id"])["error"] == "main_deck_required"
        assert ask(ws, "inference:node:probe", "error", id=node["id"], expected_updated_at=0)
        assert not seen
        result = ask(ws, "inference:node:probe", id=node["id"], base_url="https://invalid.example")
        assert result["models"] == ["fixture"] and result["ready"] and result["health"]["ok"]
        assert result["recipes"] == [{"name": "local", "id": "rc"}]
        assert all(auth is None for _, auth in seen)
        assert {path for path, _ in seen} == {"/v1/models", "/health", "/status", "/gpus", "/runtime/targets", "/recipes"}
        assert frame(ws, "inference:nodes")["items"][0]["probe"]["ready"]
        assert ask(ws, "inference:platform:get", "inference:platform")["nodes"]["items"][0]["probe"]["ready"]
        _, items = edit(ws, "node:save", "node", node={"id": node["id"], "enabled": False})
        assert not items[0]["probe"]
        assert ask(ws, "inference:node:probe", "error", id=node["id"])
        assert len(seen) == 6


def test_probe_never_follows_redirects_or_forwards_inherited_variables(tmp_path, monkeypatch):
    monkeypatch.setenv("FIXTURE_PRIVATE_VARIABLE", PRIVATE)
    with local_api(redirect=True) as (base, seen), running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        saved, _ = edit(ws, "node:save", "node", node={"base_url": base})
        key = saved["node"]["id"]
        assert not ask(ws, "inference:node:probe", id=key)["ready"]
        frame(ws, "inference:nodes")
        edit(ws, "node:save", "node", node={"id": key, "api_key_env": "FIXTURE_PRIVATE_VARIABLE"})
        assert ask(ws, "inference:node:probe", "error", id=key)
        assert seen == [("/v1/models", None)]


def test_node_changed_during_probe_discards_the_old_report(tmp_path):
    started, proceed = threading.Event(), threading.Event()
    with local_api(wait=(started, proceed)) as (base, seen), running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as editor:
            native_session(ws)
            native_session(editor)
            saved, _ = edit(ws, "node:save", "node", node={"base_url": base})
            key = saved["node"]["id"]
            ws.send(json.dumps({"type": "inference:node:probe", "id": key, "request_id": "pending"}))
            try:
                assert started.wait(4)
                edit(editor, "node:remove", "node", id=key, removed=True)
            finally:
                proceed.set()
            assert frame(ws, "error", request_id="pending")["error"] == "inference_operation_unavailable"
            assert ask(editor, "inference:nodes")["items"] == []
            assert seen == [("/v1/models", None)]


@pytest.mark.skipif(sys.platform != "darwin", reason="macOS system temporary directory alias")
def test_alias_profile_updates_recipes_without_following_inventory_links():
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="recipe-alias-") as root:
        profile = Path("/tmp") / Path(root).name
        resolved = profile.resolve()
        assert profile != resolved
        with running(profile, mode="native") as host, host.ws() as ws:
            native_session(ws)
            _, rows = edit(ws, "recipe:save", "recipe",
                           recipe={"runtime_id": "mlx", "model": "fixture/id", "name": "Original"})
            original, = rows
            assert ask(ws, "inference:recipes")["items"] == rows
            _, rows = edit(ws, "recipe:save", "recipe", recipe=dict(original, name="Alias update"),
                           expected_updated_at=original["updated_at"])
            assert rows[0]["name"] == "Alias update"
            folder = resolved / "data/inference"
            retained = resolved / "elsewhere"
            folder.rename(retained)
            before = (retained / "recipes.json").read_bytes()
            folder.symlink_to(retained, target_is_directory=True)
            rejected = ask(ws, "inference:recipe:save", "error", recipe=dict(rows[0], name="Rejected"),
                           expected_updated_at=rows[0]["updated_at"])
            assert rejected["error"] == "inference_change_rejected"
            assert (retained / "recipes.json").read_bytes() == before
