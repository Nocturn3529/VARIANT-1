import json
import os
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

import workbench_files
from model_runtime import llama_runtime as runtime


def directories(tmp_path):
    parent = tmp_path.resolve()
    staging = parent / "staging"
    staging.mkdir()
    return staging, staging.stat(), parent, parent.stat()


def test_competing_empty_directory_is_preserved(tmp_path, monkeypatch):
    staging, origin, parent, owner = directories(tmp_path)
    exclusive = workbench_files._rename_exclusive
    occupied = parent / "cpu"
    competitor = []

    def race(source, target):
        if target == occupied:
            target.mkdir()
            competitor.append(target.stat())
        exclusive(source, target)

    monkeypatch.setattr(workbench_files, "_rename_exclusive", race)
    published = runtime._publish_runtime(staging, origin, parent, owner, "cpu", None)
    assert len(competitor) == 1 and os.path.samestat(competitor[0], occupied.stat())
    assert published == parent / "cpu-repair-1" and os.path.samestat(origin, published.stat())
    assert list(occupied.iterdir()) == list(published.iterdir()) == []


def test_partial_folder_survives_repair(tmp_path):
    staging, origin, parent, owner = directories(tmp_path)
    existing = parent / "cpu"
    existing.mkdir()
    before = existing.stat()
    published = runtime._publish_runtime(staging, origin, parent, owner, "cpu", None)
    assert os.path.samestat(existing.stat(), before)
    assert os.path.samestat(published.stat(), origin)


@pytest.mark.parametrize("cause", ["cancel", "stage", "parent", "exhausted", "redirect", "reparse"])
def test_refusal_never_renames(tmp_path, monkeypatch, cause):
    staging, origin, parent, owner = directories(tmp_path)
    rename = Mock(side_effect=AssertionError("unexpected publication"))
    monkeypatch.setattr(runtime, "rename", rename)
    if cause in {"redirect", "reparse"}:
        lstat = Path.lstat

        def redirected(path):
            if path == parent / "cpu":
                return SimpleNamespace(st_mode=0o120777 if cause == "redirect" else 0o40755,
                                       st_file_attributes=0x400 if cause == "reparse" else 0)
            return lstat(path)

        monkeypatch.setattr(Path, "lstat", redirected)
    if cause == "exhausted":
        original = runtime._directory_id
        monkeypatch.setattr(runtime, "_directory_id",
                            lambda path: original(path) if path in (staging, parent) else origin)
    with pytest.raises((runtime.LlamaRuntimeError, ValueError)):
        runtime._publish_runtime(staging, owner if cause == "stage" else origin,
                                 parent, origin if cause == "parent" else owner,
                                 "cpu", lambda: cause == "cancel")
    rename.assert_not_called()
    assert os.path.samestat(staging.stat(), origin)


def test_cleanup_does_not_remove_reassigned_path(tmp_path, monkeypatch):
    staging, origin, _, owner = directories(tmp_path)
    remove = Mock(side_effect=AssertionError("unexpected cleanup"))
    monkeypatch.setattr(runtime.shutil, "rmtree", remove)
    runtime._cleanup_staging(staging, owner)
    remove.assert_not_called()
    assert os.path.samestat(staging.stat(), origin)


@pytest.mark.parametrize("field", ["", "tag", "backend", "assets", "verified_version", "binary"])
def test_only_matching_receipt_can_reuse_a_cached_install(monkeypatch, field):
    manifest = dict(tag="b123", backend="cpu", assets={"fixture": "abc"}, verified_version="fixture")
    if field and field != "binary":
        manifest[field] = ""
    folder = Path("inert")
    identity = SimpleNamespace(st_dev=1, st_ino=2)
    monkeypatch.setattr(runtime, "_directory_id", lambda _: identity)
    monkeypatch.setattr(Path, "read_text", lambda *_, **kw: json.dumps(manifest))
    monkeypatch.setattr(runtime, "server_binary", lambda _: folder / "stand-in")

    def check(path):
        if path.name == "stand-in" and field == "binary":
            raise ValueError("redirected")
        return path, SimpleNamespace(st_size=128)

    monkeypatch.setattr(runtime, "check_storage_file", check)
    row = runtime._cached_install(folder, "b123", "cpu", ["fixture"], {"fixture": ("abc", 17)})
    if field:
        assert row is None
    else:
        assert row == {**manifest, "folder": str(folder), "binary": str(folder / "stand-in")}
