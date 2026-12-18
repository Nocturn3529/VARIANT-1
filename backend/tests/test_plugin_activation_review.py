"""The compatible plugin editor uses a checked list item on both backends."""

from contextlib import closing, contextmanager
from itertools import count
import json
import re
import sqlite3
from types import SimpleNamespace

import pytest

from extensions.packages_v2 import create_extension_package_service
from extensions.runtime_v2 import create_extension_v2_runtime
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_extensions import PACKAGE, command, jobs, skill
from tests.test_rust_host_plugin_review import saved
from tests.test_rust_host_windows import read
import ws_dispatch


native_only = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.fixture(params=["python", pytest.param("native", marks=native_only)])
def backend(request):
    return request.param


@contextmanager
def channel(profile, backend):
    sequence = count()
    if backend == "native":
        with running(profile, mode="native") as host:
            with host.ws() as ws:
                native_session(ws)

                async def through_host(op, **fields):
                    return command(ws, op, f"edit-{next(sequence)}", **fields)

                yield through_host
                assert jobs(ws) == []
            host.shutdown()
        return
    runtime = create_extension_v2_runtime(
        str(profile / "data"), plugin_sources=[str(profile / "config/plugins")],
    )
    host = SimpleNamespace(require_runtime=lambda: SimpleNamespace(extensions=runtime))
    session = SimpleNamespace(viewed_session_id="demo-chat", active=None)
    messages = []

    async def send_json(payload):
        messages.append(payload)

    async def through_python(op, *, reject=False, **fields):
        request = f"edit-{next(sequence)}"
        kind = f"extension-v2:{op}"
        await ws_dispatch.HANDLERS[kind](host, SimpleNamespace(send_json=send_json), session,
                                         {"type": kind, "request_id": request, **fields})
        reply, = messages
        messages.clear()
        assert reply["request_id"] == request and reply["operation"] == op
        assert reply["schema"] == "variant1.extension-command.v2"
        if reject:
            assert reply["type"] == "extension-v2:rejected" and "result" not in reply
            return reply
        assert reply["type"] == "extension-v2:accepted", reply
        return reply["result"]

    yield through_python


async def review(call):
    plugin, = await call("list", guarded_activation=True)
    stamp = plugin["activation_review"]
    assert set(stamp) == {"schema", "revision", "package_id", "version", "package_digest",
                          "active_version", "active_digest", "pins", "dev_mounts", "kinds"}
    assert stamp["schema"] == "variant1.plugin-activation.v1"
    assert re.fullmatch("[a-f0-9]{64}", stamp["revision"])
    assert stamp["kinds"] == plugin["contribution_kinds"] == ["skills"]
    assert stamp["package_id"] == PACKAGE and plugin["status"] == "ready"
    assert all(stamp[k] == plugin[k] for k in ("package_id", "version", "package_digest", "active_digest"))
    assert plugin["active"] is (stamp["package_digest"] == stamp["active_digest"])
    return stamp


async def toggle(call, stamp, enabled, *, reject=False, **changes):
    fields = {"package_id": PACKAGE, "enabled": enabled, "guarded_activation": True,
              "activation_review": stamp, **changes}
    result = await call("set-enabled", reject=reject, **fields)
    if not reject:
        assert result == {"package_id": PACKAGE, "active": enabled, "activation_review": stamp}


@pytest.mark.asyncio
async def test_guarded_settings_cannot_enable_a_newer_package_after_rescan(tmp_path, backend):
    service = create_extension_package_service(str(tmp_path / "data"))
    service.install(skill(tmp_path / "original"), activate=False)
    with channel(tmp_path, backend) as call:
        old = await review(call)
        assert "activation_review" not in (await call("list"))[0]
        assert str(tmp_path) not in json.dumps(old)
        skill(tmp_path / "config/plugins/Demo", "2.0.0")
        updated = await call("rescan", guarded_activation=True)
        new = updated["plugins"][0]["activation_review"]
        assert new["version"] == "2.0.0" and old["version"] == "1.0.0"
        before = saved(tmp_path)
        await toggle(call, old, True, reject=True)
        assert saved(tmp_path) == before and not before["activation"]
        await toggle(call, new, True)
        assert (await review(call))["active_digest"] == new["package_digest"]
        await toggle(call, new, True, reject=True)
        await toggle(call, await review(call), False)
        assert not saved(tmp_path)["activation"]


@pytest.mark.asyncio
async def test_guarded_disable_checks_the_exact_set_of_pins_and_hidden_state(tmp_path, backend):
    service = create_extension_package_service(str(tmp_path / "data"))
    service.install(skill(tmp_path / "original"))
    service.install(skill(tmp_path / "second", "2.0.0"), activate=False)
    with channel(tmp_path, backend) as call:
        await call("pin", package_id=PACKAGE, version="1.0.0")
        old = await review(call)
        assert (old["active_version"], old["version"], old["pins"]) == ("1.0.0", "2.0.0", 1)
        await call("pin", package_id=PACKAGE, version="2.0.0")
        newer = await review(call)
        assert old["revision"] != newer["revision"]
        assert {**newer, "revision": old["revision"]} == old
        before = saved(tmp_path)
        await toggle(call, old, False, reject=True)
        await toggle(call, old, True, reject=True)
        assert saved(tmp_path) == before
        await toggle(call, newer, True)
        assert saved(tmp_path)["pin"] == before["pin"]
        await toggle(call, await review(call), False)
        assert not saved(tmp_path)["pin"] and not saved(tmp_path)["activation"]


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["source", "descriptor", "manifest", "round-trip", "wrong-type"])
async def test_activation_rechecks_materialized_package_and_review(tmp_path, backend, change):
    service = create_extension_package_service(str(tmp_path / "data"))
    service.install(skill(tmp_path / "original"), activate=False)
    with channel(tmp_path, backend) as call:
        stamp = await review(call)
        if change == "source":
            target = tmp_path / "data/extensions/packages" / stamp["package_digest"] / "source"
            (target / "skills/demo/opaque.bin").write_bytes(b"xy")
        elif change == "round-trip":
            await call("set-enabled", package_id=PACKAGE, enabled=True)
            await call("set-enabled", package_id=PACKAGE, enabled=False)
            assert {**(await review(call)), "revision": stamp["revision"]} == stamp
        elif change == "wrong-type":
            stamp["pins"] = False
        else:
            with closing(sqlite3.connect(service.path)) as db, db:
                if change == "descriptor":
                    db.execute("UPDATE extension_contribution_v2 SET descriptor_json='{}'")
                else:
                    db.execute("UPDATE extension_package_v2 SET manifest_json='{}'")
        before = saved(tmp_path)
        await toggle(call, stamp, True, reject=True)
        assert saved(tmp_path) == before and not before["activation"]


@pytest.mark.asyncio
async def test_malformed_settings_cannot_fall_back_to_the_id_only_path(tmp_path, backend):
    service = create_extension_package_service(str(tmp_path / "data"))
    service.install(skill(tmp_path / "original"), activate=False)
    with channel(tmp_path, backend) as call:
        stamp = await review(call)
        before = saved(tmp_path)
        choices = {"activation_review": stamp, "guarded_activation": True}
        for fields in (
            choices,
            {**choices, "enabled": 1},
            {"activation_review": stamp, "enabled": True},
            {"guarded_activation": True, "enabled": True},
            {"activation_review": None, "enabled": True},
            {"activation_review": stamp, "guarded_activation": False, "enabled": True},
        ):
            await call("set-enabled", package_id=PACKAGE, reject=True, **fields)
            assert saved(tmp_path) == before
        await toggle(call, stamp, True)


@native_only
def test_legacy_plugin_mutations_are_also_refused_in_trial(tmp_path):
    service = create_extension_package_service(str(tmp_path / "data"))
    service.install(skill(tmp_path / "original"), activate=False)
    source = skill(tmp_path / "config/plugins/Demo", "2.0.0")
    with running(tmp_path, mode="native-trial") as host:
        with host.ws() as ws:
            hello = frame(ws, "hello", trial_profile=True, plugin_review=False)
            read(ws, hello["view_chat_id"], True)
            row, = command(ws, "list", "check", guarded_activation=True)
            assert row["version"] == "1.0.0" and "activation_review" not in row
            before = saved(tmp_path)
            for op, fields in (
                ("rescan", {}),
                ("package", {"action": "install", "source": source}),
                ("pin", {"package_id": PACKAGE, "version": "1.0.0"}),
                ("dev-mount", {"path": source}),
                ("set-enabled", {"package_id": PACKAGE, "enabled": True}),
                ("invoke", {"package_id": PACKAGE, "contribution_id": "demo"}),
                ("cancel", {"operation_id": "absent"}),
            ):
                refusal = command(ws, op, f"trial-{op}", reject=True, **fields)
                assert refusal["reason_code"] == "PermissionError"
            assert saved(tmp_path) == before and jobs(ws) == []
        host.shutdown()
