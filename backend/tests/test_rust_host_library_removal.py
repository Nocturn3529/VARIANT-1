"""Only the exact managed files approved in a private profile may be removed."""

import json
import os
import re

import pytest

from model_runtime.model_download import download_id
from tests.test_rust_host import BINARY, native_session, running
from tests.test_rust_host_hub_review import call


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
MANIFEST = "variant1-download.json"
PARTS = ["a/Μodel-00001-of-00002.gguf", "a/Μodel-00002-of-00002.gguf", "b/mmproj.gguf"]


def install(root, revision="a" * 40):
    repo = "fixture/owned"
    folder = root / "models/user/huggingface" / download_id(repo, revision, PARTS)
    for part in PARTS:
        file = folder / part
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(b"GGUFdata")
    source = {"repo": repo, "revision": revision, "paths": PARTS, "projector": PARTS[-1]}
    (folder / MANIFEST).write_text(json.dumps(source))
    return folder, source


def inventory(ws, source, *, eligible=True):
    state = call(ws, "get", "inventory")
    assert state["removal_review"] == "variant1.model-removal.v1"
    [row] = [item for item in state["installed"] if item["source"] == source]
    assert row["managed_download"] and not row["active"] and row["removal_available"] is eligible
    assert re.fullmatch(r"local_[a-f0-9]{24}", row["id"])
    assert re.fullmatch(r"[a-f0-9]{64}", row["file_identity"])
    return {"operation": "delete", "model_id": row["id"], "file_identity": row["file_identity"],
            "source": row["source"]}


def deletion(ws, source, folder):
    action = inventory(ws, source)
    review = call(ws, "review", "review", action=action)
    assert review["action"] == action
    assert review["manifest"] == {
        "files": [{"path": part, "projector": part == PARTS[-1], "bytes": 8, "sha256": ""} for part in PARTS],
        "total_bytes": 24, "metadata_file": MANIFEST, "metadata_bytes": (folder / MANIFEST).stat().st_size}
    return {"review_id": review["review_id"], "action": action, "approved": True}


def test_explicit_managed_removal_leaves_other_parts_and_selection_alone(tmp_path):
    folder, source = install(tmp_path)
    other, _ = install(tmp_path, "b" * 40)
    manual = tmp_path / "models/user/my.gguf"
    manual.write_bytes(b"GGUFmanual")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        before = (tmp_path / "config/llm_config.json").read_bytes()
        proof = deletion(ws, source, folder)
        cancelled = call(ws, "confirm", "back", **{**proof, "approved": False})
        assert not cancelled["approved"] and cancelled["output"] is None and folder.is_dir()
        call(ws, "confirm", "again", ok=False, **proof)
        proof = deletion(ws, source, folder)
        result = call(ws, "confirm", "remove", **proof)
        assert result["output"] == {"deleted": proof["action"]["model_id"]}
        assert not folder.exists() and (other / PARTS[0]).read_bytes() == b"GGUFdata"
        assert manual.read_bytes() == b"GGUFmanual"
        assert before == (tmp_path / "config/llm_config.json").read_bytes()
        assert not call(ws, "get", "refreshed")["jobs"]
        install(tmp_path)
        call(ws, "confirm", "replay", ok=False, **proof)
        assert folder.is_dir()


@pytest.mark.parametrize("replace", [*PARTS, MANIFEST, "added"])
def test_changed_managed_download_survives_a_stale_confirmation(tmp_path, replace):
    folder, source = install(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        proof = deletion(ws, source, folder)
        target = folder / replace
        if replace == "added":
            target.write_text("outside the manifest")
        else:
            swap = tmp_path / "new-part"
            swap.write_bytes(target.read_bytes())
            os.replace(swap, target)
        call(ws, "confirm", "stale", ok=False, **proof)
        assert all((folder / name).is_file() for name in [*PARTS, MANIFEST, replace])
        if replace == "added":
            inventory(ws, source, eligible=False)
        else:
            call(ws, "review", "old-file-set", action=proof["action"], ok=False)


@pytest.mark.parametrize("selected", [PARTS[0], PARTS[-1]])
def test_selected_download_is_protected_even_before_cold_start(tmp_path, selected):
    folder, source = install(tmp_path)
    config = tmp_path / "config/llm_config.json"
    config.parent.mkdir()
    settings = {"enabled": False, "autostart": False, "model": "", "mmproj": ""}
    settings["model" if selected == PARTS[0] else "mmproj"] = str(folder / selected)
    config.write_text(json.dumps({"mode": "local", "local": settings}))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        action = inventory(ws, source, eligible=False)
        call(ws, "review", "selected", action=action, ok=False)
        assert all((folder / name).is_file() for name in [*PARTS, MANIFEST])


def test_review_rejects_a_relinked_or_independently_selected_download(tmp_path):
    folder, source = install(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        proof = deletion(ws, source, folder)
        external = tmp_path / "independent"
        os.link(folder / PARTS[-1], external)
        call(ws, "confirm", "shared", ok=False, **proof)
        assert (folder / PARTS[-1]).samefile(external)
        assert external.read_bytes() == b"GGUFdata"
        external.unlink()
        proof = deletion(ws, source, folder)
        config = tmp_path / "config/llm_config.json"
        updated = json.loads(config.read_bytes())
        updated["local"]["model"] = str(folder / PARTS[0])
        config.write_text(json.dumps(updated))
        call(ws, "confirm", "external-edit", ok=False, **proof)
        assert json.loads(config.read_bytes()) == updated
        assert all((folder / name).is_file() for name in [*PARTS, MANIFEST])
