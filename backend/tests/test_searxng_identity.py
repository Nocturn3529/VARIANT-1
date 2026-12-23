import copy
import json
import os
from pathlib import Path

import pytest

from tests.test_searxng_controls import review, send, service


pytestmark = pytest.mark.asyncio
CID = "a" * 64


def effect(args):
    return args[0] in {"start", "stop", "pull", "run"}


async def stopped(service):
    service.searxng._wait_healthy.side_effect = [False, True, False, True]
    assert (await send(service, **await review(service, "start")))["ok"]
    assert (await send(service, **await review(service, "stop")))["ok"]
    runtime = service.runtime
    run, = [args for args in runtime.calls if args[0] == "run"]
    assert run[-1] == runtime.image_id and "--pull=never" in run
    assert run[run.index("--mount") + 1].endswith(",target=/etc/searxng,readonly")
    assert not runtime.rows[CID]["State"]["Running"]
    runtime.calls.clear()
    return runtime.rows[CID]


@pytest.mark.parametrize("mode", [
    "new-image", "changed-tag", "wrong-id", "wrong-name", "wrong-mount", "absent-mount", "extra-bind",
    "extra-port", "wrong-port", "public", "privileged", "host-network", "missing-file", "changed-owner",
])
async def test_stopped_container_must_match_this_review(service, mode):
    row = await stopped(service)
    host, mounts = row["HostConfig"], row["Mounts"]
    binding, = host["PortBindings"]["8080/tcp"]
    if mode == "new-image":
        row["Image"] = "sha256:" + "e" * 64
    elif mode == "changed-tag":
        service.runtime.image_id = "sha256:" + "e" * 64
    elif mode == "wrong-id":
        row["ID"] = "e" * 64
    elif mode == "wrong-name":
        row["Name"] += "-different"
    elif mode == "wrong-mount":
        mounts[0]["Source"] = str(service.config.parent / "other")
    elif mode == "absent-mount":
        mounts.clear()
    elif mode == "extra-bind":
        mounts.append({**mounts[0], "Destination": "/other"})
    elif mode == "extra-port":
        host["PortBindings"]["9999/tcp"] = [binding]
    elif mode == "wrong-port":
        binding["HostPort"] = "9899"
    elif mode == "public":
        binding["HostIp"] = "0.0.0.0"
    elif mode == "privileged":
        host["Privileged"] = True
    elif mode == "host-network":
        host["NetworkMode"] = "host"
    elif mode == "missing-file":
        (Path(mounts[0]["Source"]) / "settings.yml").unlink()
    elif mode == "changed-owner":
        row["Config"]["Labels"]["com.variant1.profile"] = "other"

    before = copy.deepcopy(row)
    receipt = service.searxng._cid_dir / "docker.cid"
    pending = await review(service, "start")
    assert not (await send(service, **pending))["ok"]
    assert not (await send(service, **pending))["ok"]
    assert not any(effect(args) for args in service.runtime.calls)
    assert row == before and receipt.read_text() == CID
    if mode == "missing-file":
        assert not (Path(mounts[0]["Source"]) / "settings.yml").exists()


async def test_matching_normalized_image_and_cache_volume_can_restart_once(service):
    row = await stopped(service)
    row["Image"] = row["Image"].removeprefix("sha256:")
    row["Mounts"].append({"Type": "volume", "Destination": "/var/cache/searxng"})
    approval = await review(service, "start")
    assert (await send(service, **approval))["ok"]
    assert not (await send(service, **approval))["ok"]
    assert [args for args in service.runtime.calls if effect(args)] == [["start", CID]]


@pytest.mark.parametrize("mode", ["directory", "parent", "symlink", "dangling", "hardlink"])
async def test_linked_settings_never_receive_a_write_or_mount(service, tmp_path, mode):
    settings = tmp_path / "config" / "searxng"
    root = tmp_path / "independent"
    root.mkdir()
    prior = root / "prior.yml"
    prior.write_bytes(b"unchanged")
    try:
        if mode in ("directory", "parent"):
            source = settings if mode == "directory" else settings.parent
            source.parent.mkdir(exist_ok=True)
            source.symlink_to(root, target_is_directory=True)
        else:
            settings.mkdir(parents=True)
            target = settings / "settings.yml"
            if mode == "hardlink":
                os.link(prior, target)
            else:
                target.symlink_to(root / "other" if mode == "dangling" else prior)
    except OSError:
        if os.name != "nt" or mode == "hardlink":
            raise
        pytest.skip("Windows symlink privilege required")
    assert not (await send(service, **await review(service, "start")))["ok"]
    assert list(root.iterdir()) == [prior] and prior.read_bytes() == b"unchanged"
    assert not any(effect(args) for args in service.runtime.calls)


@pytest.mark.parametrize("mode", ["missing", "short", "two", "conflict", "during-edit"])
async def test_image_must_be_local_unique_and_match_config_at_start(service, mode):
    run = service.runtime.run

    async def inspect(args, **kwargs):
        if args[0] == "image":
            if mode == "during-edit":
                service.config.write_text("{}")
            else:
                row = {"Id": "d" * 64}
                data = {
                    "missing": [], "short": [{"ID": "a"}], "two": [row, row],
                    "conflict": [{**row, "ID": "b" * 64}],
                }
                return int(mode == "missing"), json.dumps(data[mode]), "fixture-private"
        return await run(args, **kwargs)

    service.searxng._run_cli = inspect
    assert not (await send(service, **await review(service, "start")))["ok"]
    assert not any(effect(args) for args in service.runtime.calls)
    assert not (service.config.parent / "config").exists()
