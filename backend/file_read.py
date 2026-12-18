from __future__ import annotations

import ctypes
from functools import cache
import hashlib
import io
import mmap
import os
from typing import BinaryIO, NamedTuple

from rust_host_services import selected_library
from tool_core import ToolError


class FileSnapshot(NamedTuple):
    selected: bytes
    selected_lines: int
    total_lines: int
    byte_limited: bool
    oversized_first_line: bool
    source_sha256: str
    full_sha256: str
    full: bytes | None


def _python_scan(file, size, offset, limit, display_limit, artifact_limit, complete):
    source = hashlib.sha256()
    decoded = hashlib.sha256()
    full = None
    if size <= artifact_limit:
        raw = file.read()
        source.update(raw)
        text = raw.decode("utf-8", errors="replace")
        if complete:
            full = text.encode()
        lines = io.StringIO(text, newline="")
    else:
        for chunk in iter(lambda: file.read(1024 * 1024), b""):
            source.update(chunk)
        file.seek(0)
        lines = io.TextIOWrapper(file, encoding="utf-8", errors="replace", newline="")
    selected = bytearray()
    count = total = 0
    limited = oversized = False
    try:
        for total, line in enumerate(lines, start=1):
            encoded = line.encode()
            decoded.update(encoded)
            if total < offset or count >= limit or limited:
                continue
            if len(selected) + len(encoded) > display_limit:
                if count == 0:
                    selected.extend(encoded[:display_limit].decode("utf-8", errors="ignore").encode())
                    count = 1
                    oversized = True
                limited = True
                continue
            selected.extend(encoded)
            count += 1
    finally:
        if isinstance(lines, io.TextIOWrapper):
            lines.detach()
    return FileSnapshot(
        bytes(selected), count, total, limited, oversized, source.hexdigest(), decoded.hexdigest(), full,
    )


class _Request(ctypes.Structure):
    _fields_ = [
        ("handle", ctypes.c_ssize_t), ("offset", ctypes.c_uint64), ("limit", ctypes.c_uint64),
        ("display_limit", ctypes.c_size_t), ("output", ctypes.c_void_p),
        ("capacity", ctypes.c_size_t), ("complete", ctypes.c_uint8),
    ]


class _Summary(ctypes.Structure):
    _fields_ = [
        ("lines", ctypes.c_uint64), ("selected_lines", ctypes.c_uint64),
        ("selected_bytes", ctypes.c_size_t), ("written", ctypes.c_size_t),
        ("source", ctypes.c_ubyte * 32), ("decoded", ctypes.c_ubyte * 32),
        ("byte_limited", ctypes.c_uint8), ("oversized_first", ctypes.c_uint8),
    ]


@cache
def _reader(library):
    read = library.variant1_read_file
    read.argtypes = [ctypes.POINTER(_Request), ctypes.POINTER(_Summary)]
    read.restype = ctypes.c_int32
    return read


def _exceeded():
    return ToolError(
        "decoded complete text exceeds the artifact limit after UTF-8 replacement; use explicit offset/limit windows",
        code="decoded_complete_read_exceeds_artifact_limit",
    )


def _native_scan(library, file, offset, limit, display_limit, artifact_limit, complete):
    handle = file.fileno()
    if os.name == "nt":
        import msvcrt
        handle = msvcrt.get_osfhandle(handle)
    capacity = artifact_limit if complete else display_limit
    with mmap.mmap(-1, max(1, capacity)) as output:
        request = _Request(
            handle, min(offset, 2**64 - 1), limit, display_limit,
            ctypes.addressof(ctypes.c_ubyte.from_buffer(output)), capacity, complete,
        )
        result = _Summary()
        status = _reader(library)(ctypes.byref(request), ctypes.byref(result))
        if status == 2 and complete:
            raise _exceeded()
        if (
            status or result.written > capacity or result.selected_bytes > min(display_limit, result.written)
            or result.selected_lines > min(result.lines, limit)
            or (not complete and result.written != result.selected_bytes)
        ):
            raise ToolError("Native file scan failed", code="file_scan_failed")
        data = output[:result.written]
    return FileSnapshot(
        data[:result.selected_bytes], result.selected_lines, result.lines,
        bool(result.byte_limited), bool(result.oversized_first),
        bytes(result.source).hex(), bytes(result.decoded).hex(), data if complete else None,
    )


def _identity(file):
    info = os.fstat(file.fileno())
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns


def read_snapshot(
    file: BinaryIO, *, offset: int, limit: int, display_limit: int, artifact_limit: int, complete: bool,
) -> FileSnapshot:
    library = selected_library()
    before = _identity(file)
    size = before[2]
    if complete and size > artifact_limit:
        raise ToolError(
            f"complete read exceeds the {artifact_limit}-byte artifact limit; use explicit offset/limit windows"
        )
    args = offset, limit, display_limit, artifact_limit, complete
    try:
        if library is None:
            result = _python_scan(file, size, *args)
        else:
            result = _native_scan(library, file, *args)
    finally:
        if before != _identity(file):
            raise ToolError(
                "file changed during read; retry from a fresh coherent snapshot",
                code="file_changed_during_read",
            )
    if result.full is not None and len(result.full) > artifact_limit:
        raise _exceeded()
    return result
