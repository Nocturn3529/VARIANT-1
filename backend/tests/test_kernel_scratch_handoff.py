"""A switched profile may only reclaim scratch directories that belong to it."""

from pathlib import Path
from types import SimpleNamespace

import pytest

from kernel_runtime.contracts import KernelUnavailable
from kernel_runtime.lease import KernelLease, _safe_chat_dir
from tests.test_context_storage import alias
from tests.test_kernel_storage_ownership import manager
from tests.test_rust_host_profile_owner import refused


def redirect(path, target):
    try:
        path.symlink_to(target, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"directory symlinks unavailable: {exc}")


def test_previous_host_refuses_redirect_before_any_kernel_migration(tmp_path):
    profile = tmp_path / "previous"
    root = profile / "data" / "astb"
    root.mkdir(parents=True)
    spare = tmp_path / "unrelated"
    spare.mkdir(mode=0o750)
    prior = spare.stat().st_mode
    redirect(root / "kernels", spare)
    refused(profile, "python")
    assert spare.stat().st_mode == prior and not list(spare.iterdir())
    assert not (tmp_path / "unrelated.owner.lock").exists()
    assert not (root / "kernel-cells.sqlite3").exists()


@pytest.mark.asyncio
async def test_manager_rejects_redirect_before_opening_a_lock_or_generation(tmp_path, monkeypatch):
    spare = tmp_path / "empty"
    spare.mkdir()
    root = tmp_path / "kernels"
    redirect(root, spare)
    with pytest.raises(KernelUnavailable):
        owner = manager(tmp_path, monkeypatch, root=root)
        await owner.shutdown()
    assert not spare.with_name("empty.owner.lock").exists()
    assert not list(spare.iterdir())


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["symlink", "hardlink"])
@pytest.mark.parametrize("name", ["kernels.owner.lock", "ledger.sqlite3.owner.lock"])
async def test_contender_cannot_adopt_shared_owner_lock(tmp_path, monkeypatch, kind, name):
    path = tmp_path / name
    marker = alias(tmp_path, path, kind)
    with pytest.raises(KernelUnavailable):
        owner = manager(tmp_path, monkeypatch, ledger=tmp_path / "ledger.sqlite3")
        await owner.shutdown()
    assert marker.samefile(path) and not marker.read_bytes()


@pytest.mark.asyncio
@pytest.mark.parametrize("replace", ["root", "chat"])
async def test_redirect_after_start_refused_before_generation_advances(tmp_path, monkeypatch, replace):
    owner = manager(tmp_path, monkeypatch)
    spare = tmp_path / "unrelated"
    spare.mkdir()
    root = Path(owner.root)
    advances = []

    def advance(*args, **kwargs):
        advances.append(1)
        raise AssertionError("advanced an unsafe generation")

    owner.registry = SimpleNamespace(advance_kernel_generation=advance)
    try:
        if replace == "root":
            root.rename(tmp_path / "original")
            redirect(root, spare)
        else:
            redirect(root / _safe_chat_dir("chat"), spare)
        with pytest.raises(KernelUnavailable):
            await owner._lease("chat", None, str(tmp_path), "")
        assert not advances and not list(spare.iterdir())
    finally:
        await owner.shutdown()


def unstarted(owner, folder):
    return KernelLease(
        manager=owner, chat_id="chat", generation=2, identity=None, generation_root=str(folder),
        workspace_root=str(folder.parent), workspace_roots=(), workspace_fingerprint="",
        workspace_revision=0,
    )


@pytest.mark.asyncio
async def test_unstarted_lease_does_not_remove_an_existing_generation(tmp_path, monkeypatch):
    owner = manager(tmp_path, monkeypatch)
    original = Path(owner.root) / "chat" / "other"
    original.mkdir(parents=True)
    marker = original / "capabilities.json"
    marker.write_bytes(b"retained")
    try:
        lease = unstarted(owner, original)
        await lease.close(reason="registry_install_failed", hard=True)
        assert marker.read_bytes() == b"retained"
    finally:
        await owner.shutdown()


@pytest.mark.asyncio
async def test_close_does_not_rewrite_lock_that_became_shared(tmp_path, monkeypatch):
    owner = manager(tmp_path, monkeypatch)
    original = tmp_path / "kernels.owner.lock"
    alias_path = tmp_path / "preserved"
    try:
        try:
            alias_path.hardlink_to(original)
        except OSError as exc:
            pytest.skip(f"hard links unavailable: {exc}")
        with original.open("rb") as stream:
            stream.seek(1)
            prior = stream.read()
    finally:
        await owner.shutdown()
    assert prior and alias_path.read_bytes()[1:] == prior


@pytest.mark.asyncio
@pytest.mark.parametrize("replacement", [False, True])
async def test_failed_boot_only_removes_its_own_generation(tmp_path, monkeypatch, replacement):
    owner = manager(tmp_path, monkeypatch)
    folder = Path(owner.root) / "chat" / "generation"
    folder.parent.mkdir()
    lease = unstarted(owner, folder)
    monkeypatch.setattr("kernel_runtime.lease._restrict_path", lambda *a, **kw: None)

    def interrupted():
        if replacement:
            folder.rename(folder.with_name("prior"))
            folder.mkdir()
            (folder / "capabilities.json").write_bytes(b"retained")
            (folder / "worker.log").write_bytes(b"unrelated log")
        raise KernelUnavailable("interrupted fixture")

    monkeypatch.setattr(lease, "_descriptor_document", interrupted)
    try:
        with pytest.raises(KernelUnavailable, match="interrupted fixture") as caught:
            await lease.start()
        assert "unrelated log" not in str(caught.value)
        if replacement:
            assert (folder / "capabilities.json").read_bytes() == b"retained"
            assert (folder.with_name("prior") / "owner.json").exists()
        else:
            assert not folder.exists()
    finally:
        await owner.shutdown()


@pytest.mark.asyncio
async def test_cell_handoff_requires_the_same_live_lease_owner(tmp_path, monkeypatch):
    owner = manager(tmp_path, monkeypatch)
    try:
        owner.cell_ledger.require_handoff_owner(owner._storage_owner, owner.instance_id)
        with pytest.raises(RuntimeError, match="stale kernel handoff owner"):
            owner.cell_ledger.require_handoff_owner(owner._storage_owner, "other")
    finally:
        await owner.shutdown()
    with pytest.raises(RuntimeError, match="stale kernel handoff owner"):
        owner.cell_ledger.require_handoff_owner(owner._storage_owner, owner.instance_id)
