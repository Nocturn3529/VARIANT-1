"""Main-window plugin decisions against inert, disposable installed skills."""

from contextlib import closing
import json
import re
import shutil
import sqlite3

import pytest

from tests.tools.test_extensions import install_fixture
from tests.host.test_host import BINARY, frame, native_session, running
from tests.tools.test_extensions import PACKAGE, command, jobs, reviewed, skill
from tests.host.test_windows import moved, open_window, pinned, read

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
SCHEMA = "variant1.plugin-review.v1"


def saved(profile):
    with closing(sqlite3.connect(profile / "data/extensions/extensions.sqlite3")) as db:
        return {key: db.execute(f"SELECT * FROM extension_{key}_v2 ORDER BY rowid").fetchall()
                for key in ("package", "activation", "event", "pin", "dev_mount", "contribution")}


def review(ws, chat, key="review", **kw):
    result = command(ws, "review", key, chat_id=chat, **kw)
    if kw.get("reject"):
        assert result["reason_code"] == "ReviewRequired"
        return
    assert result["schema"] == SCHEMA
    assert re.fullmatch("[0-9a-f]{32}", result["review_id"])
    assert 1 <= result["remaining_ms"] <= 120000
    return result


def decide(ws, chat, snapshot, key, action="enable", *, approved=True, reject=False, **fields):
    item, = snapshot["items"]
    msg = {"action": action, "review_id": snapshot["review_id"], "item": item,
           "approved": approved, **fields}
    result = command(ws, "confirm", key, reject=reject, chat_id=chat, **msg)
    if reject:
        assert result["reason_code"] == "ReviewRequired"
        return
    assert result == {"schema": SCHEMA, "review_id": snapshot["review_id"], "item": item,
                      "action": action, "changed": approved}


def inactive(profile):
    install_fixture(profile, skill(profile / "source"), activate=False)


def test_review_neither_scans_nor_runs_plugins_and_decline_keeps_the_catalog(tmp_path):
    skill(tmp_path / "config/plugins/demo")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            hello = frame(ws, "hello", plugin_review=True)
            chat = hello["view_chat_id"]
            read(ws, chat, True)
            before = saved(tmp_path)
            assert not review(ws, chat)["items"]
            assert saved(tmp_path) == before
            row, = reviewed(ws, chat, "rescan", "deliberate")["plugins"]
            snapshot = review(ws, chat, "installed")
            assert snapshot["items"] == [{
                "package_id": PACKAGE, "version": "1.0.0", "active_version": "1.0.0",
                "package_digest": row["package_digest"], "active_digest": row["package_digest"],
                "pins": 0, "dev_mounts": 0, "kinds": ["skills"],
            }]
            assert str(tmp_path) not in json.dumps(snapshot)
            original = saved(tmp_path)
            decide(ws, chat, snapshot, "back", "disable", approved=False)
            decide(ws, chat, snapshot, "replay", "disable", reject=True)
            assert original == saved(tmp_path)
            assert jobs(ws) == []
        host.shutdown()


def test_review_does_not_enable_a_newer_plugin_after_a_rescan(tmp_path):
    folder = tmp_path / "config/plugins/demo"
    skill(folder)
    with running(tmp_path, mode="native") as host:
        with host.ws() as first, host.ws() as other:
            chat = native_session(first)
            assert native_session(other) == chat
            reviewed(first, chat, "rescan", "scan")
            reviewed(first, chat, "set-enabled", "off", package_id=PACKAGE, enabled=False)
            original = review(first, chat)
            assert original["items"][0]["version"] == "1.0.0"
            shutil.rmtree(folder)
            skill(folder, "2.0.0")
            newer, = reviewed(other, chat, "rescan", "scan2")["plugins"]
            assert not newer["active"] and newer["version"] == "2.0.0"
            before = saved(tmp_path)
            decide(first, chat, original, "stale", reject=True)
            assert saved(tmp_path) == before
            fresh = review(first, chat, "again")
            decide(first, chat, fresh, "apply")
            decide(first, chat, fresh, "replay", reject=True)
            after, = command(other, "list")
            assert after["active_digest"] == newer["package_digest"]
            assert jobs(first) == []
        host.shutdown()


def test_activation_keeps_pins_and_disable_clears_only_reviewed_pins(tmp_path):
    install_fixture(tmp_path, skill(tmp_path / "source"))
    install_fixture(tmp_path, skill(tmp_path / "next", "2.0.0"), activate=False)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            chat = native_session(ws)
            native_session(other)
            old = reviewed(ws, chat, "pin", "pin", package_id=PACKAGE)["package_digest"]
            change = review(ws, chat)
            row, = change["items"]
            assert (row["version"], row["active_version"], row["pins"]) == ("2.0.0", "1.0.0", 1)
            decide(ws, chat, change, "switch")
            resource = {"package_id": PACKAGE, "contribution_id": "demo", "resource": "SKILL.md"}
            assert command(ws, "resource", **resource)["package_digest"] == old
            pending = review(ws, chat, "before-repin")
            reviewed(other, chat, "pin", "repin", package_id=PACKAGE)
            before = saved(tmp_path)
            decide(ws, chat, pending, "old-proof", "disable", reject=True)
            assert before == saved(tmp_path)
            assert command(ws, "resource", **resource)["package_digest"] == row["package_digest"]
            decide(ws, chat, review(ws, chat, "disable"), "save", "disable")
            assert not saved(tmp_path)["pin"]
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            row, = review(ws, native_session(ws))["items"]
            assert row["pins"] == 0 and row["active_digest"] == row["active_version"] == ""
        host.shutdown()


def test_plugin_decision_is_one_use_and_bound_to_the_viewing_window(tmp_path):
    inactive(tmp_path)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            chat = native_session(ws)
            native_session(other)
            original = saved(tmp_path)
            proof = review(ws, chat)
            decide(other, chat, proof, "stolen", reject=True)
            with host.ws(pinned(chat)) as detached:
                frame(detached, "hello", plugin_review=False)
                review(detached, chat, "pinned", reject=True)
                decide(detached, chat, proof, "pinned-save", reject=True)
            decide(ws, chat, proof, "declined", approved=False)
            decide(ws, chat, proof, "reuse", reject=True)
            first = review(ws, chat, "first")
            second = review(ws, chat, "second")
            decide(ws, chat, first, "outdated", reject=True)
            decide(ws, chat, second, "consumed", reject=True)
            review(ws, chat, "wrong-shape", reject=True, automatic=True)
            item, = first["items"]
            for i, overrides in enumerate([
                {"item": {**item, "package_digest": "a" * 64}}, {"item": {**item, "pins": 3}},
                {"action": "disable"}, {"action": "activate"}, {"approved": 1},
                {"approved": "true"}, {"secret": "private"}, {"review_id": "a" * 32},
            ]):
                current = review(ws, chat, f"read-{i}")
                decide(ws, chat, current, f"bad-{i}", reject=True, **overrides)
                decide(ws, chat, current, f"repeat-{i}", reject=True)
            pending = review(ws, chat, "handoff")
            with host.ws(pinned(chat, view_handoff=1)) as window:
                key = open_window(window, chat)
                moved(ws, window, chat, key)
                moved(window, ws, chat, key, "return", "docked")
                read(ws, chat, True)
                decide(ws, chat, pending, "before-transfer", reject=True)
            pending = review(ws, chat, "navigate")
            ws.send('{"type":"chat:session:new","request_id":"next"}')
            assert frame(ws, "chat:session")["session"]["id"] != chat
            read(ws, chat, True)
            decide(ws, chat, pending, "before-navigation", reject=True)
            assert original == saved(tmp_path)
        host.shutdown()
    with running(tmp_path, mode="native-trial") as host:
        with host.ws() as ws:
            greeting = frame(ws, "hello", plugin_review=False)
            sid = greeting["view_chat_id"]
            read(ws, sid, True)
            review(ws, sid, "trial", reject=True)
            decide(ws, sid, pending, "old", reject=True)
            assert original == saved(tmp_path)
        host.shutdown()


@pytest.mark.parametrize("changed", ["bytes", "descriptor", "manifest", "state-round-trip"])
def test_confirm_rechecks_installation_before_enabling(tmp_path, changed):
    inactive(tmp_path)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            chat = native_session(ws)
            seeded = jobs(ws)
            assert len(seeded) == 1 and seeded[0]["status"] == "succeeded"
            native_session(other)
            pending = review(ws, chat)
            item, = pending["items"]
            digest = item["package_digest"]
            base = tmp_path / "data/extensions"
            if changed == "bytes":
                source = base / "packages" / digest / "source"
                (source / "skills/demo/opaque.bin").write_bytes(b"xy")
            elif changed == "state-round-trip":
                reviewed(other, chat, "set-enabled", "on", package_id=PACKAGE, enabled=True)
                reviewed(other, chat, "set-enabled", "off", package_id=PACKAGE, enabled=False)
                assert review(other, chat)["items"] == [item]
            else:
                with closing(sqlite3.connect(base / "extensions.sqlite3")) as db, db:
                    if changed == "descriptor":
                        db.execute("UPDATE extension_contribution_v2 SET descriptor_json='{}'")
                    else:
                        db.execute("UPDATE extension_package_v2 SET manifest_json='{}'")
            before = saved(tmp_path)
            decide(ws, chat, pending, "stale", reject=True)
            assert saved(tmp_path) == before and not before["activation"]
            assert jobs(ws) == seeded
        host.shutdown()
