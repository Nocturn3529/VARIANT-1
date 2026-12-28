"""Granted and correctly hashed bytes must also pass worker codec validation."""

import asyncio
import base64
from dataclasses import dataclass, InitVar
import hashlib
import json
from types import SimpleNamespace

import pytest

from kernel_runtime import capsule_worker as capsule, repl_worker, runtime_profile


def worker(**namespace):
    ctx = SimpleNamespace(namespace=namespace, runtime_profile={})
    return capsule.KernelCapsuleWorker(ctx, reinstall_namespace=lambda _: None, document={})


def replace_body(entry, raw):
    entry.update(
        data_b64=base64.b64encode(raw).decode("ascii"), bytes=len(raw),
        sha256=hashlib.sha256(raw).hexdigest(),
    )


def test_reviewed_profile_and_container_links_round_trip():
    items = [1, True, None]
    profile = runtime_profile.runtime_profile()
    saved = worker(items=items, alias=items, nested=(items,), profile=profile).capture({})
    target = worker(before="kept until validated")
    report = target.restore(saved)
    assert report["removed_names"] == ["before"]
    result = target.context.namespace
    assert result["items"] is result["alias"] is result["nested"][0]
    assert result["profile"] == profile
    assert result["profile"] is not profile


@pytest.mark.parametrize("change", ["module", "constructor", "post_init", "type", "field"])
def test_valid_grant_cannot_import_or_invoke_changed_type(tmp_path, monkeypatch, change):
    profile = runtime_profile.runtime_profile()
    saved = worker(profile=profile).capture({})
    entry, = saved["values"]
    target = worker(before=3)
    calls = []

    def forbidden(*args, **kwargs):
        calls.append((args, kwargs))

    if change == "module":
        module = "variant1_capsule_untrusted_class"
        sentinel = tmp_path / "unexpected"
        (tmp_path / f"{module}.py").write_text(
            f"from pathlib import Path\nPath({str(sentinel)!r}).touch()\n", encoding="utf-8"
        )
        monkeypatch.syspath_prepend(str(tmp_path))
        doc = json.loads(base64.b64decode(entry["data_b64"]))
        doc["module"] = entry["requirements"]["module"] = module
        replace_body(entry, json.dumps(doc).encode())
    elif change == "constructor":
        monkeypatch.setattr(type(profile), "__init__", forbidden)
    elif change == "post_init":
        monkeypatch.setattr(type(profile), "__post_init__", forbidden, raising=False)
    elif change == "type":
        monkeypatch.setattr(runtime_profile, "KernelRuntimeProfile", forbidden)
    else:
        doc = json.loads(base64.b64decode(entry["data_b64"]))
        doc["fields"][-1] = doc["fields"][0]
        replace_body(entry, json.dumps(doc).encode())

    with pytest.raises(ValueError, match="changed"):
        target.restore(saved)
    assert not calls and not (tmp_path / "unexpected").exists()
    assert target.context.namespace == {"before": 3}


def test_external_dataclass_with_initvar_and_post_init_is_excluded():
    calls = []

    @dataclass
    class Derived:
        n: int
        multiple: InitVar[int] = 2

        def __post_init__(self, multiple):
            self.n *= multiple
            calls.append(self.n)

    value = Derived(2, 3)
    saved = worker(value=value).capture({})
    assert saved["values"] == []
    assert saved["excluded"][0]["reason"] == "dataclass_not_reviewed"
    assert calls == [6]


@pytest.mark.parametrize("change", ["digest", "duplicate", "codec", "type", "version"])
def test_bad_later_record_rejects_whole_restore_before_any_construction(monkeypatch, change):
    saved = worker(a=runtime_profile.runtime_profile(), b="text").capture({})
    entry = saved["values"][1]
    if change == "digest":
        entry["sha256"] = "0" * 64
    elif change == "duplicate":
        entry["name"] = "a"
    elif change == "codec":
        entry["serializer"] = "unknown"
    elif change == "type":
        entry["type"] = "builtins.bytes"
    else:
        entry["requirements"]["serializer_revision"] += 1
    monkeypatch.setattr(capsule, "_restore_profile", lambda *_: pytest.fail("decoded early"))
    target = worker(before=3)
    with pytest.raises(ValueError):
        target.restore(saved)
    assert target.context.namespace == {"before": 3}


def test_rollback_and_unknown_effect_have_different_control_outcomes():
    saved = worker(after=4).capture({})
    for rollback in (True, False):
        target = worker(before=3)
        calls = []

        def install(_):
            calls.append(dict(target.context.namespace))
            if not rollback or len(calls) == 1:
                raise RuntimeError("fixture reinstall failed")

        target._reinstall_namespace = install
        kernel = SimpleNamespace(context=SimpleNamespace(capsule_runtime=target))
        result = asyncio.run(repl_worker.ReplWorker._control_operation(kernel, {
            "type": "capsule_restore", "payload": saved, "id": "restore",
        }))
        assert calls == [{"after": 4}, {"before": 3}]
        assert result["status"] == "error"
        code = "repl_control_error" if rollback else "capsule_restore_unknown_effect"
        assert result["error"]["code"] == code


def test_data_profile_codecs_keep_values_and_types():
    pa = pytest.importorskip("pyarrow")
    pd = pytest.importorskip("pandas")
    np = pytest.importorskip("numpy")
    pytest.importorskip("safetensors.numpy")
    original = {
        "frame": pd.DataFrame({"n": [2, 3]}), "series": pd.Series([1, 2], name="x"),
        "index": pd.RangeIndex(0, 5, name="i"),
        "table": pa.table({"n": pa.chunked_array([[1], [2]])}),
        "dictionary": pa.table({"x": pa.array(["y"]).dictionary_encode()}),
        "batch": pa.record_batch({"n": [4, 5]}),
        "array": np.array([1, 2]), "tensors": {"n": np.array([3])},
    }
    saved = worker(**original).capture({})
    assert not saved["excluded"]
    target = worker()
    target.restore(saved)
    values = target.context.namespace
    for key, value in original.items():
        restored = values[key]
        assert type(restored) is type(value)
        if key == "tensors":
            np.testing.assert_array_equal(restored["n"], value["n"])
        elif key == "array":
            np.testing.assert_array_equal(restored, value)
        else:
            assert restored.equals(value)


@pytest.mark.parametrize("kind", ["compressed", "dictionary", "nulls", "cumulative"])
def test_arrow_preflight_refuses_before_opening_batch_decoder(monkeypatch, kind):
    pa = pytest.importorskip("pyarrow")
    ipc = pytest.importorskip("pyarrow.ipc")
    saved = worker(table=pa.table({"n": [1]})).capture({})
    entry, = saved["values"]
    compression = None
    if kind in {"compressed", "dictionary"}:
        compression = "zstd"
        array = pa.array(["item"] * 256)
        if kind == "dictionary":
            array = array.dictionary_encode()
    elif kind == "nulls":
        array = pa.nulls(1_000_001)
    else:
        array = pa.chunked_array([pa.nulls(600_000), pa.nulls(600_000)])
    table = pa.table({"v": array})
    sink = pa.BufferOutputStream()
    with ipc.new_file(sink, table.schema, options=ipc.IpcWriteOptions(compression=compression)) as writer:
        writer.write_table(table)
    replace_body(entry, sink.getvalue().to_pybytes())
    monkeypatch.setattr(ipc, "open_stream", lambda *_: pytest.fail("decoded before validation"))
    monkeypatch.setattr(ipc, "open_file", lambda *_: pytest.fail("decoded before validation"))
    target = worker(before=3)
    with pytest.raises(ValueError, match="compressed|element limit"):
        target.restore(saved)
    assert target.context.namespace == {"before": 3}
