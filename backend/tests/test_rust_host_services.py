from __future__ import annotations

import asyncio
from functools import cache
import hashlib
import os
from pathlib import Path
from random import Random
from types import SimpleNamespace

import pytest

import builtin_tools
import file_read
import rust_host_services as services
from tool_core import ToolError


@pytest.fixture
def selector(monkeypatch):
    # Isolate the process-wide choice from applications constructed by other tests.
    choose = cache(services.selected_library.__wrapped__)
    monkeypatch.setattr(services, "selected_library", choose)
    return choose


@pytest.mark.parametrize("setting", ["", "relative", "directory", "missing", "invalid"])
def test_unusable_library_stops_bootstrap_before_config(selector, monkeypatch, tmp_path, setting):
    from host_bootstrap import bootstrap_app_host

    bad = tmp_path / "invalid"
    bad.write_bytes(b"not a library")
    choice = {"directory": tmp_path, "missing": tmp_path / "missing", "invalid": bad}
    monkeypatch.setenv(services.SELECTOR, str(choice.get(setting, setting)))
    data = tmp_path / "data"
    with pytest.raises(RuntimeError, match=services.SELECTOR):
        bootstrap_app_host(data_dir=str(data))
    assert not data.exists()


@pytest.mark.parametrize("missing", [
    "version", "variant1_read_file", "variant1_bridge_verify", "variant1_bridge_response",
    "variant1_bridge_next", "variant1_bridge_free",
])
def test_reject_wrong_version_or_incomplete_library(selector, monkeypatch, missing):
    library = SimpleNamespace(
        variant1_host_services_abi=lambda: 0 if missing == "version" else 1,
        variant1_read_file=object(), variant1_bridge_verify=object(),
        variant1_bridge_response=object(), variant1_bridge_next=object(), variant1_bridge_free=object(),
    )
    if missing != "version":
        delattr(library, missing)
    monkeypatch.setenv(services.SELECTOR, str(Path(__file__).resolve()))
    monkeypatch.setattr(services.ctypes, "CDLL", lambda _: library)
    with pytest.raises(RuntimeError, match=services.SELECTOR):
        selector()


def test_direct_choice_is_pinned(selector, monkeypatch):
    monkeypatch.delenv(services.SELECTOR, raising=False)
    assert selector() is None
    monkeypatch.setenv(services.SELECTOR, "invalid")
    assert selector() is None


@pytest.fixture
def library():
    if services.SELECTOR not in os.environ:
        pytest.skip("opt into a built host library for native tests")
    result = services.selected_library()
    assert result is not None
    return result


def test_native_choice_is_pinned(library, monkeypatch):
    assert os.path.samefile(library._name, os.environ[services.SELECTOR])
    monkeypatch.setenv(services.SELECTOR, "invalid")
    assert services.selected_library() is library


async def _projection(path, options):
    try:
        result = await builtin_tools.read_file({"path": str(path), **options})
        return str(result), result.programmatic_value, result.receipt_metadata
    except ToolError as error:
        return error.code, str(error)


async def _compare(path, options, monkeypatch):
    with monkeypatch.context() as direct:
        direct.setattr(file_read, "selected_library", lambda: None)
        expected = await _projection(path, options)
    actual = await _projection(path, options)
    assert actual == expected
    return actual


async def test_real_projections_match_for_arbitrary_bytes(library, tmp_path, monkeypatch):
    rng = Random(483)
    path = tmp_path / "Unicode 🐚.txt"
    monkeypatch.setattr(builtin_tools, "MAX_COMPLETE_PROGRAMMATIC_BYTES", 128)
    monkeypatch.setattr(builtin_tools, "MAX_COMPLETE_ARTIFACT_BYTES", 512)
    for raw in (
        b"", b"\r", b"\r\n\r\n", b"\x00\x00\n", b"\xff" * 200,
        "🐚\nＡ\u2028B\x85C\r\n".encode(), b"head\r\ntail\r" * 70,
        *(rng.randbytes(rng.randrange(1, 700)) for _ in range(48)),
    ):
        path.write_bytes(raw)
        monkeypatch.setattr(builtin_tools, "MAX_READ_BYTES", rng.randrange(1, 70))
        for options in ({}, {"offset": 1}, {"offset": 2, "limit": 2}, {"offset": 2**80}):
            await _compare(path, options, monkeypatch)


@pytest.mark.parametrize("boundary", [b"\r\n", "🐚".encode(), b"\xe2\x82", b"\xed\xb0\x80"])
async def test_chunk_boundaries_and_oversized_line(library, tmp_path, monkeypatch, boundary):
    path = tmp_path / "chunk.bin"
    for width in range(1, len(boundary) + 1):
        raw = b"x" * (128 * 1024 - width) + boundary + b"\r\ntail\r"
        path.write_bytes(raw)
        for options in ({}, {"offset": 1, "limit": 1}, {"offset": 2}):
            await _compare(path, options, monkeypatch)


async def test_window_larger_than_artifact_limit_is_a_single_stream(library, tmp_path, monkeypatch):
    path = tmp_path / "oversized"
    row = b"0123456789\r\n" * 16
    count = builtin_tools.MAX_COMPLETE_ARTIFACT_BYTES // len(row) + 1
    path.write_bytes(row * count + b"last\xff\n")
    failed = await _compare(path, {}, monkeypatch)
    assert "use explicit offset/limit" in failed[1]
    _, value, _ = await _compare(path, {"offset": count * 16 + 1}, monkeypatch)
    assert value["text"] == "last�\n"
    assert value["source_sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()


async def test_zero_reported_size_does_not_imply_empty_content(library, tmp_path, monkeypatch):
    path = tmp_path / "virtual"
    raw = b"virtual\xff\n"
    path.write_bytes(raw)
    monkeypatch.setattr(file_read, "_identity", lambda _: (1, 2, 0, 3))
    _, text, metadata = await _compare(path, {}, monkeypatch)
    assert text == raw.decode(errors="replace")
    assert metadata["source_sha256"] == hashlib.sha256(raw).hexdigest()


@pytest.mark.skipif(os.name == "nt", reason="Windows may prevent renaming open files")
async def test_atomic_replace_reads_the_open_file(library, tmp_path, monkeypatch):
    path = tmp_path / "original"
    replacement = tmp_path / "replacement"
    path.write_bytes(b"original\r\n")
    replacement.write_bytes(b"other\n")
    scan = file_read._native_scan

    def replace(*args):
        os.replace(replacement, path)
        return scan(*args)

    monkeypatch.setattr(file_read, "_native_scan", replace)
    result = await builtin_tools.read_file({"path": str(path)})
    assert result.programmatic_value == "original\r\n"
    assert result.receipt_metadata["source_sha256"] == hashlib.sha256(b"original\r\n").hexdigest()
    assert path.read_bytes() == b"other\n"


async def test_failure_never_rereads_or_publishes_partial_content(library, tmp_path, monkeypatch):
    path = tmp_path / "one"
    path.write_bytes(b"text")
    calls = []

    def fail(*args):
        calls.append(1)
        return 3

    monkeypatch.setattr(file_read, "_reader", lambda _: fail)
    monkeypatch.setattr(file_read, "_python_scan", lambda *_: pytest.fail("replayed in Python"))
    with pytest.raises(ToolError) as err:
        await builtin_tools.read_file({"path": str(path)})
    assert err.value.code == "file_scan_failed" and calls == [1]


async def test_concurrent_scans_keep_results_and_file_handles_separate(library, tmp_path, monkeypatch):
    paths = [tmp_path / str(i) for i in range(16)]
    for path in paths:
        path.write_bytes((path.name.encode() + b"\r\n") * 70_000)
    monkeypatch.setattr(file_read, "_python_scan", lambda *_: pytest.fail("native scan missing"))
    replies = await asyncio.gather(*(builtin_tools.read_file({
        "path": str(path), "offset": 69_999,
    }) for path in paths))
    for path, reply in zip(paths, replies, strict=True):
        assert reply.programmatic_value["text"] == (path.name + "\r\n") * 2
        assert reply.receipt_metadata["source_sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()
        path.unlink()
