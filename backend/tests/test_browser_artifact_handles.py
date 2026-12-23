import copy
import hashlib

import pytest

from kernel_runtime.worker_bridge import (
    REMOTE_HANDLE_DISPATCH_SCHEMA,
    REMOTE_HANDLE_METHODS_SCHEMA,
    Variant1CapabilityError,
    Variant1ResourceHandle,
    _decode_host_result,
)

RAW = b"test\x00bytes"
DIGEST = hashlib.sha256(RAW).hexdigest()
REF = "artifact://sha256/" + DIGEST


class Bridge:
    def __init__(self):
        self.actions = []

    def invoke(self, descriptor, arguments):
        self.actions.append((descriptor, arguments))
        return RAW


def handle(service, kind, identity, metadata):
    methods = []
    if kind == "blob":
        methods.append({"name": "read_bytes", "description": "Read", "params": [], "returns": "bytes"})
    return {"$variant1_handle": {
        "service": service, "kind": kind, "id": identity,
        "generation": 1, "revision": 1, "metadata": metadata,
        "methods": {"schema": REMOTE_HANDLE_METHODS_SCHEMA, "items": methods},
        "_dispatch": {"schema": REMOTE_HANDLE_DISPATCH_SCHEMA, "ref_id": f"{service}-slot",
                      "handler_revision": "fixture.v1"},
    }}


def completed():
    blob = handle("artifacts", "blob", REF, {"ref": REF, "sha256": DIGEST, "bytes": len(RAW)})
    return {"state": "completed", "artifact_ref": REF, "bytes": len(RAW), "artifact": blob,
            "operation_id": "op-1", "target_id": "tab-1"}


def test_browser_exports_are_lazy_bound_and_leave_raw_metadata_unchanged():
    bridge = Bridge()
    row = completed()
    meta = {"operation_id": "op-1", "download": row, "downloads": [row]}
    page = _decode_host_result(handle("browser", "page", "tab-1", meta), bridge)
    trace = _decode_host_result(handle("browser", "trace", "trace-1", row), bridge)
    for blob in (trace.artifact, trace["artifact"], trace.get("artifact"), page["download"]["artifact"],
                 page.download["artifact"], page.get("downloads")[0]["artifact"], page.downloads[0]["artifact"]):
        assert isinstance(blob, Variant1ResourceHandle)
        assert blob.ref == blob.id == REF
    assert not bridge.actions
    page.download["artifact"] = None
    assert page.metadata == meta and trace.metadata == row
    assert trace.artifact.read_bytes() == page.download["artifact"].read_bytes() == RAW
    assert len(bridge.actions) == 2
    for descriptor, arguments in bridge.actions:
        assert descriptor["ref_id"] == "artifacts-slot"
        assert arguments["method"] == "read_bytes" and arguments["handle"]["id"] == REF
    del bridge
    with pytest.raises(Variant1CapabilityError, match="detached"):
        trace.artifact.read_bytes()


@pytest.mark.parametrize("change", [
    {"state": "failed"}, {"state": "recording"}, {"artifact_ref": None},
    {"artifact_ref": "artifact://sha256/" + "1" * 64}, {"bytes": 0},
    {"artifact": {"export_error": "unavailable"}}, {"artifact": None},
])
def test_unverified_nested_refs_are_plain_data(change):
    bridge = Bridge()
    row = {**completed(), **change}
    trace = _decode_host_result(handle("browser", "trace", "trace-1", row), bridge)
    page = _decode_host_result(handle("browser", "page", "tab-1", {
        "operation_id": "op-1", "download": row, "downloads": [row],
    }), bridge)
    assert trace.artifact == row["artifact"]
    assert page.download == page["download"] == row
    assert page.downloads == page["downloads"] == [row]
    assert not bridge.actions


def test_nested_browser_ref_does_not_decode_arbitrary_json_or_mismatched_scope():
    bridge = Bridge()
    row = completed()
    unchanged = copy.deepcopy(row)
    for field, value in (("service", "browser"), ("kind", "page"), ("id", "other"),
                         ("_dispatch", {}), ("metadata", {"ref": REF})):
        changed = copy.deepcopy(row)
        changed["artifact"]["$variant1_handle"][field] = value
        trace = _decode_host_result(handle("browser", "trace", "trace-1", changed), bridge)
        assert trace.artifact == changed["artifact"]
    for target, operation in (("another", "op-1"), ("tab-1", "op-2"), ("tab-1", None)):
        page = _decode_host_result(handle("browser", "page", target, {
            "operation_id": operation, "download": row, "arbitrary": row, "downloads": [None, row],
        }), bridge)
        assert page.download == page.arbitrary == unchanged
        assert page.downloads == [None, unchanged]
    assert _decode_host_result(handle("browser", "session", "session", row), bridge).artifact == row["artifact"]
    assert not bridge.actions
