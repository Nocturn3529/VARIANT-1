"""Native folder review with inert skills, no dependency builds or live services."""

import json
import os
import re

import pytest

from tests.tools.test_extensions import install_fixture
from tests.host.test_host import BINARY, frame, native_session, running
from tests.tools.test_extensions import PACKAGE, command, jobs, reviewed, skill
from tests.tools.test_plugin_review import decide, review, saved
from tests.host.test_windows import pinned, read

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
SCHEMA = "variant1.plugin-sources.v1"


def sources(ws, chat, key="folders", **kw):
    result = command(ws, "sources", key, chat_id=chat, **kw)
    if kw.get("reject"):
        assert result["reason_code"] == "ReviewRequired"
        return
    assert result["schema"] == SCHEMA
    assert re.fullmatch("[0-9a-f]{32}", result["review_id"])
    assert 1 <= result["remaining_ms"] <= 120000
    return result


def install(ws, chat, view, key, *, approved=True, reject=False, **fields):
    item, = view["items"]
    msg = {"review_id": view["review_id"], "item": item, "approved": approved, **fields}
    result = command(ws, "install-reviewed", key, chat_id=chat, reject=reject, **msg)
    if reject:
        assert result["reason_code"] == "ReviewRequired"
        return
    assert result == {"schema": SCHEMA, "review_id": view["review_id"], "item": item,
                      "changed": approved, "activated": False}


def test_folder_inspection_and_decline_are_passive_and_install_needs_distinct_enable(tmp_path):
    root = tmp_path / "config/plugins"
    folder = root / "Demo 1"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            before = saved(tmp_path)
            assert review(ws, chat)["source_review"] is True
            assert not sources(ws, chat, "empty")["items"]
            assert not root.exists()
            skill(folder)
            view = sources(ws, chat)
            item, = view["items"]
            digest = item["package_digest"]
            assert re.fullmatch("[0-9a-f]{64}", digest)
            assert item == {
                "folder": folder.name, "package_id": PACKAGE, "version": "1.0.0",
                "package_digest": digest, "active_digest": "", "active_version": "",
                "files": 3, "bytes": sum(p.stat().st_size for p in folder.rglob("*") if p.is_file()),
                "kinds": ["skills"],
            }
            assert view["skipped"] == view["unchanged"] == 0
            assert str(tmp_path) not in json.dumps(view)
            install(ws, chat, view, "decline", approved=False)
            install(ws, chat, view, "replay", reject=True)
            assert saved(tmp_path) == before
            fresh = sources(ws, chat, "again")
            install(ws, chat, fresh, "save")
            install(ws, chat, fresh, "repeat", reject=True)
            row, = review(ws, chat, "disabled")["items"]
            assert row["package_digest"] == digest and row["active_digest"] == ""
            same = sources(ws, chat, "no-changes")
            assert not same["items"] and same["unchanged"] == 1 and same["skipped"] == 0
            assert not saved(tmp_path)["activation"]
            assert jobs(ws) == []
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            pending = review(ws, chat)
            assert pending["items"] == [row]
            install(ws, chat, fresh, "old-session", reject=True)
            decide(ws, chat, review(ws, chat, "separate"), "enable")
            assert review(ws, chat, "active")["items"][0]["active_digest"] == digest
            assert jobs(ws) == []
        host.shutdown()


def test_disabled_install_preserves_active_digest_and_chat_pins(tmp_path):
    install_fixture(tmp_path, skill(tmp_path / "previous"))
    skill(tmp_path / "config/plugins/Next", "2.0.0")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            chat = native_session(ws)
            seeded = jobs(ws)
            assert len(seeded) == 1 and seeded[0]["status"] == "succeeded"
            assert native_session(other) == chat
            pending = sources(ws, chat)
            old = reviewed(other, chat, "pin", "pin", package_id=PACKAGE)["package_digest"]
            before = saved(tmp_path)
            install(ws, chat, pending, "changed-pin", reject=True)
            assert saved(tmp_path) == before
            fresh = sources(ws, chat, "new")
            item, = fresh["items"]
            assert item["active_version"] == "1.0.0" and item["active_digest"] == old
            install(ws, chat, fresh, "install")
            now = saved(tmp_path)
            assert now["activation"] == before["activation"] and now["pin"] == before["pin"]
            row, = review(ws, chat)["items"]
            assert row["version"] == "2.0.0" and row["package_digest"] == item["package_digest"]
            assert row["active_digest"] == old and row["pins"] == 1
            assert jobs(ws) == seeded
        host.shutdown()


@pytest.mark.parametrize("change", ["bytes", "hardlink", "build", "folder", "extra", "shape", "superseded"])
def test_changed_sources_and_proofs_cannot_install(tmp_path, change):
    root = tmp_path / "config/plugins"
    skill(root / "A")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            view = sources(ws, chat)
            before = saved(tmp_path)
            target = root / "A/skills/demo/opaque.bin"
            fields = {}
            if change == "bytes":
                target.write_bytes(b"xy")
            elif change == "hardlink":
                os.link(target, tmp_path / "alias")
            elif change == "build":
                (root / "A/requirements.lock").touch()
            elif change == "folder":
                fields["item"] = dict(view["items"][0], folder="../A")
            elif change == "extra":
                fields["enable"] = True
            elif change == "shape":
                fields["approved"] = 1
            else:
                review(ws, chat, "invalidate")
            install(ws, chat, view, "attempt", reject=True, **fields)
            install(ws, chat, view, "reuse", reject=True)
            assert saved(tmp_path) == before and jobs(ws) == []
        host.shutdown()


def test_inspection_omits_duplicates_links_builds_and_interpreter_probes(tmp_path):
    root = tmp_path / "config/plugins"
    for name in ("Duplicate1", "Duplicate2", "Build", "Python", "Shared", "Huge"):
        skill(root / name)
    (root / "Build/requirements.txt").touch()
    spec = root / "Python/variant1.plugin.json"
    manifest = json.loads(spec.read_text(encoding="utf-8"))
    manifest["compatibility"] = {"python": ">=3.9"}
    spec.write_text(json.dumps(manifest), encoding="utf-8")
    os.link(root / "Shared/skills/demo/opaque.bin", tmp_path / "external")
    with (root / "Huge/skip").open("wb") as sparse:
        sparse.truncate(64 * 1024 * 1024 + 1)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            before = saved(tmp_path)
            view = sources(ws, chat)
            assert not view["items"] and view["skipped"] == 6 and view["unchanged"] == 0
            (root / "Duplicate2").rename(tmp_path / "other")
            next_view = sources(ws, chat, "single")
            item, = next_view["items"]
            assert item["folder"] == "Duplicate1" and next_view["skipped"] == 4
            for index in range(96):
                (root / str(index)).mkdir()
            sources(ws, chat, "overflow", reject=True)
            install(ws, chat, next_view, "old", reject=True)
            assert saved(tmp_path) == before and jobs(ws) == []
        host.shutdown()


@pytest.mark.parametrize("location", ["root", "folder", "file"])
def test_inspection_never_follows_source_links(tmp_path, location):
    root = tmp_path / "config/plugins"
    if location == "root":
        skill(tmp_path / "outside/Demo")
        root.parent.mkdir(parents=True)
        alias, target = root, tmp_path / "outside"
    elif location == "folder":
        skill(tmp_path / "outside")
        root.mkdir(parents=True)
        alias, target = root / "Demo", tmp_path / "outside"
    else:
        skill(root / "Demo")
        alias, target = root / "Demo/skills/demo/opaque.bin", tmp_path / "outside"
        alias.rename(target)
    try:
        alias.symlink_to(target, target_is_directory=target.is_dir())
    except OSError as exc:
        pytest.skip(f"cannot create a test symlink: {exc}")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            before = saved(tmp_path)
            if location == "root":
                sources(ws, chat, reject=True)
            else:
                view = sources(ws, chat)
                assert not view["items"] and view["skipped"] == 1
            assert saved(tmp_path) == before and jobs(ws) == []
        host.shutdown()


def test_folder_install_is_bound_to_its_main_peer_and_fixed_root(tmp_path):
    skill(tmp_path / "config/plugins/Demo")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            chat = native_session(ws)
            assert native_session(other) == chat
            before = saved(tmp_path)
            sources(ws, chat, "choose-path", reject=True, path=str(tmp_path))
            view = sources(ws, chat)
            install(other, chat, view, "different-connection", reject=True)
            with host.ws(pinned(chat)) as detached:
                frame(detached, "hello", plugin_review=False)
                sources(detached, chat, "pinned", reject=True)
                install(detached, chat, view, "use", reject=True)
            assert saved(tmp_path) == before
        host.shutdown()
    with running(tmp_path, mode="native-trial") as host:
        with host.ws() as ws:
            chat = frame(ws, "hello", plugin_review=False)["view_chat_id"]
            read(ws, chat, True)
            sources(ws, chat, "trial", reject=True)
            install(ws, chat, view, "earlier", reject=True)
            assert saved(tmp_path) == before
        host.shutdown()
