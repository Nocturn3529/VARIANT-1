"""The disposable worker shares a single, ordered host input/output channel."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import io
import json
from pathlib import Path
import subprocess
import sys
import threading

import pytest

from core_invariants import canonical_digest
from kernel_runtime import mutation_worker as mutation


class Host:
    def __init__(self):
        self.calls = []
        self.reading = threading.Event()
        self.resume = threading.Event()

    def write(self, line):
        self.calls.append(json.loads(line))
        return len(line)

    def flush(self):
        pass

    def readline(self):
        self.reading.set()
        assert self.resume.wait(5)
        call = self.calls[-1]
        return json.dumps({
            "request_id": call["request_id"],
            "ok": True,
            "result": call["proxy"],
            "receipt_id": f"receipt-{len(self.calls)}",
        }).encode() + b"\n"


def methods(channel):
    handles = mutation._MutationRemoteHandleBridge()
    return [
        mutation._ProxyMethod(
            channel, name, ["value"], handles,
            param_specs={"value": {"type": "any"}},
        )
        for name in ("tools.first", "tasks.second")
    ]


@pytest.mark.parametrize("cancel", [False, True])
def test_shared_exchange_orders_two_methods_even_if_first_is_interrupted(cancel):
    host = Host()
    channel = mutation._ProxyChannel(host, host)
    first, second = methods(channel)
    attempted = threading.Event()
    original_read = host.readline

    def read():
        result = original_read()
        if cancel:
            raise KeyboardInterrupt
        return result

    host.readline = read
    original_exchange = channel.exchange

    def exchange(payload):
        if payload["proxy"] == "tasks.second":
            attempted.set()
        return original_exchange(payload)

    channel.exchange = exchange
    with ThreadPoolExecutor(max_workers=2) as pool:
        a = pool.submit(first)
        assert host.reading.wait(5)
        b = pool.submit(second, value=None)
        try:
            assert attempted.wait(5)
            assert len(host.calls) == 1
            assert channel._lock.locked()
        finally:
            host.resume.set()
        if cancel:
            for pending in (a, b):
                with pytest.raises(RuntimeError, match="outcome unknown"):
                    pending.result(5)
            with pytest.raises(RuntimeError, match="do not retry"):
                channel.finish()
            assert len(host.calls) == 1 and not channel.observed
            return
        assert a.result(5) == "tools.first"
        assert b.result(5) == "tasks.second"
    channel.finish()
    with pytest.raises(RuntimeError, match="retired"):
        first()
    assert len({call["request_id"] for call in host.calls}) == 2
    assert [call["arguments"] for call in host.calls] == [{}, {"value": None}]
    assert [row["proxy"] for row in channel.observed] == ["tools.first", "tasks.second"]
    assert [row["receipt_id"] for row in channel.observed] == ["receipt-1", "receipt-2"]
    assert [row["arguments_sha256"] for row in channel.observed] == [
        canonical_digest(call["arguments"]) for call in host.calls
    ]


@pytest.mark.parametrize("reply", [
    b"", b"{", b"invalid\n", b'{"request_id":"other","ok":true}\n',
])
def test_invalid_reply_cannot_be_caught_and_retried(reply):
    writer = io.StringIO()
    with pytest.raises(RuntimeError, match="outcome unknown"):
        mutation._execute({
            "source": """
def run(arguments):
    for method in (tools.first, tasks.second):
        try:
            method()
        except RuntimeError:
            pass
    return "not a success"
""",
            "proxy_contracts": {"tools.first": {}, "tasks.second": {}},
        }, io.BytesIO(reply), writer)
    assert json.loads(writer.getvalue())["proxy"] == "tools.first"


def test_candidate_stdin_is_eof_while_parent_still_owns_reply_pipe(tmp_path):
    request = {
        "schema": mutation.PROTOCOL,
        "source": """
import os, sys
def run(arguments):
    assert sys.stdin.readline() == ''
    assert sys.__stdin__.buffer.read(1) == b''
    assert os.read(0, 1) == b''
    try:
        input()
    except EOFError:
        return tools.read()
    raise AssertionError('input was not isolated')
""",
        "proxy_contracts": {"tools.read": {}},
    }
    # A known ID lets us preload the host response behind the initial request.
    root = str(Path(mutation.__file__).resolve().parents[1])
    bootstrap = (
        f"import sys; sys.path.insert(0, {root!r}); "
        "from kernel_runtime import mutation_worker as m; "
        "m.uuid.uuid4 = lambda: m.uuid.UUID(int=1); sys.exit(m.main())"
    )
    response = {"request_id": "mcall_" + "1".zfill(32), "ok": True, "result": 42}
    process = subprocess.run(
        [sys.executable, "-IB", "-c", bootstrap], cwd=tmp_path, timeout=15,
        input="".join(json.dumps(item) + "\n" for item in (request, response)).encode(),
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    assert process.returncode == 0, (process.stdout, process.stderr)
    call, result = map(json.loads, process.stdout.splitlines())
    assert call["request_id"] == response["request_id"]
    assert result["type"] == "result" and result["result"] == 42
