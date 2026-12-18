import asyncio
import inspect
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import psutil
import pytest

import host_adapter


@pytest.mark.parametrize("selected", [asyncio.Protocol, None])
def test_adapter_does_not_require_sansio_for_other_protocols(monkeypatch, selected):
    from uvicorn.protocols.websockets import auto

    monkeypatch.setattr(auto, "AutoWebSocketsProtocol", selected)
    monkeypatch.delattr(auto, "WebSocketsSansIOProtocol", raising=False)
    monkeypatch.setitem(sys.modules, "uvicorn.protocols.websockets.websockets_sansio_impl", None)
    assert host_adapter.websocket_protocol() is selected


@pytest.mark.asyncio
@pytest.mark.parametrize("already_closing", [False, True])
async def test_adapter_shutdown_during_websocket_close(already_closing):
    import uvicorn
    from uvicorn.server import ServerState
    from websockets import connect
    from websockets.exceptions import ConnectionClosed
    from websockets.protocol import State

    loop = asyncio.get_running_loop()
    state = ServerState()
    finished = loop.create_future()

    async def app(scope, receive, send):
        try:
            assert (await receive())["type"] == "websocket.connect"
            await send({"type": "websocket.accept"})
            text = (await receive())["text"]
            await send({"type": "websocket.send", "text": text})
            connection, = state.connections
            if already_closing:
                await send({"type": "websocket.close", "code": 1000})
            if hasattr(connection, "conn"):
                assert connection.conn.state is (State.CLOSING if already_closing else State.OPEN)
            connection.shutdown()
        except Exception as exc:
            finished.set_exception(exc)
        else:
            finished.set_result(None)

    config = uvicorn.Config(app, log_config=None, ws=host_adapter.websocket_protocol())
    config.load()
    listener = await loop.create_server(
        lambda: config.ws_protocol_class(config, state, {}), "127.0.0.1", 0,
    )
    async with listener, asyncio.timeout(8):
        port = listener.sockets[0].getsockname()[1]
        options = {"proxy": None} if "proxy" in inspect.signature(connect).parameters else {}
        async with connect(f"ws://127.0.0.1:{port}/", **options) as client:
            await client.send("fixture Ω")
            assert await client.recv() == "fixture Ω"
            await finished
            await client.wait_closed()
            with pytest.raises(ConnectionClosed) as closed:
                await client.recv()
            assert closed.value.rcvd is not None
            assert closed.value.rcvd.code == (1000 if already_closing else 1012)


@pytest.mark.parametrize("failure", [PermissionError, FileNotFoundError])
def test_windows_host_waits_for_readable_publication(monkeypatch, failure):
    from tests import test_rust_host as api

    monkeypatch.setattr(api, "os", SimpleNamespace(name="nt"))
    clock = Mock(monotonic=Mock(side_effect=[0, 0, 1, 46]))
    monkeypatch.setattr(api, "time", clock)
    host = api.Host.__new__(api.Host)
    host.proc = Mock(poll=Mock(return_value=None))
    host.record = Mock(read_bytes=Mock(side_effect=[failure(), b'{"port":1234,"token":"fixture"}']))
    host.call = Mock(return_value=Mock(status_code=200, json=Mock(return_value={"ready": True})))
    assert host.ready() == {"ready": True}
    assert host.base == "127.0.0.1:1234"
    host.call.assert_called_once_with("GET", "/health")
    clock.sleep.assert_called_once()


@pytest.mark.parametrize("platform,reads", [("nt", 2), ("posix", 1)])
def test_ready_preserves_read_failure_and_deadline(monkeypatch, platform, reads):
    from tests import test_rust_host as api

    monkeypatch.setattr(api, "os", SimpleNamespace(name=platform))
    monkeypatch.setattr(api, "time", Mock(monotonic=Mock(side_effect=[0, 0, 1, 46])))
    host = api.Host.__new__(api.Host)
    host.proc = Mock(poll=Mock(return_value=None))
    host.record = Mock(read_bytes=Mock(side_effect=PermissionError("record unavailable")))
    with pytest.raises(PermissionError, match="record unavailable"):
        host.ready()
    assert host.record.read_bytes.call_count == reads


@pytest.fixture
def family(monkeypatch):
    members = {
        pid: SimpleNamespace(parent=parent, alive=True, birth=idx, name="env")
        for idx, (pid, parent) in enumerate([(11, 7), (25, 11), (34, 25)], 1)
    }
    observations = []

    def process(pid):
        observations.append(pid)
        if pid not in members:
            raise psutil.NoSuchProcess(pid)
        item = members[pid]
        return SimpleNamespace(
            ppid=lambda: item.parent, exe=lambda: item.name,
            create_time=lambda: item.birth, is_running=lambda: item.alive,
        )

    def samefile(actual, expected):
        assert Path(expected) == Path(host_adapter.__file__).resolve().parent / ".venv/Scripts/python.exe"
        return actual == "env"

    monkeypatch.setattr(host_adapter, "sys", SimpleNamespace(platform="win32"))
    monkeypatch.setattr(host_adapter, "os", SimpleNamespace(
        getpid=lambda: 34, getppid=lambda: members[34].parent, path=SimpleNamespace(samefile=samefile),
    ))
    monkeypatch.setattr(psutil, "Process", process)
    return members, observations


def test_only_a_verified_venv_parent_may_redirect_on_windows(family):
    members, observed = family
    assert host_adapter._matches_host({"host_pid": 11, "launcher_pid": 25})
    assert observed == [11, 25, 34]
    observed.clear()
    host_adapter.sys.platform = "linux"
    assert not host_adapter._matches_host({"host_pid": 11, "launcher_pid": 25})
    assert not observed
    members[34].parent = 11
    for platform in ("darwin", "win32", "linux"):
        host_adapter.sys.platform = platform
        assert host_adapter._matches_host({"host_pid": 11})
        assert host_adapter._matches_host({"host_pid": 11, "launcher_pid": 34})
        assert not host_adapter._matches_host({"host_pid": 11, "launcher_pid": 25})
        assert not observed


@pytest.mark.parametrize("pid,key,value", [
    (25, "name", "different"), (25, "parent", 32), (34, "parent", 24),
    (11, "birth", 3), (25, "birth", 4), (34, "birth", 1),
    (11, "alive", False), (25, "alive", False), (34, "alive", False),
])
def test_wrong_or_stale_process_fails_closed(family, pid, key, value):
    members, _ = family
    setattr(members[pid], key, value)
    assert not host_adapter._matches_host({"host_pid": 11, "launcher_pid": 25})


@pytest.mark.parametrize("host,launcher", [
    (11, None), (11, "25"), (11, 25.0), (11, True), (11, 34),
    ("11", 25), (34, 25), (0, 25), (25, 25), (101, 25),
])
def test_malformed_and_missing_process_identities_are_rejected(family, host, launcher):
    assert not host_adapter._matches_host({"host_pid": host, "launcher_pid": launcher})


def test_inaccessible_process_proof_is_rejected(family, monkeypatch):
    def unavailable(pid):
        raise psutil.AccessDenied(pid)

    monkeypatch.setattr(psutil, "Process", unavailable)
    assert not host_adapter._matches_host({"host_pid": 11, "launcher_pid": 25})


def test_source_checks_follow_only_the_owned_interpreter(tmp_path, monkeypatch):
    from tests import test_rust_host as api

    backend = tmp_path / "backend"
    script = backend / "server.py"
    worker = backend / "kernel_runtime/worker_main.py"
    interpreter = backend / ".venv/Scripts/python.exe"
    for path in (interpreter, script, worker):
        path.parent.mkdir(exist_ok=True, parents=True)
        path.touch()
    args = ["python.exe", str(script), "--host-adapter"]
    owner = SimpleNamespace(pid=17, is_running=lambda: True, create_time=lambda: 1)
    launcher = SimpleNamespace(
        pid=19, ppid=lambda: owner.pid, exe=lambda: str(interpreter), cmdline=lambda: args,
        is_running=lambda: True, create_time=lambda: 2,
    )
    child = SimpleNamespace(
        pid=21, ppid=lambda: launcher.pid, parent=lambda: launcher, exe=lambda: "python.exe",
        is_running=lambda: True, create_time=lambda: 3, cmdline=lambda: args,
    )
    owner.children = lambda: [launcher]
    launcher.children = lambda: [child]
    host = SimpleNamespace(proc=owner)
    monkeypatch.setattr(api, "psutil", SimpleNamespace(Process=lambda pid: {owner.pid: owner}[pid]))
    monkeypatch.setattr(api, "os", SimpleNamespace(name="nt"))
    monkeypatch.setattr(api, "ROOT", tmp_path)
    assert api.adapter_process(host) is child
    if script.drive.endswith(":"):
        args[-2] = "\\\\?\\" + str(script)
        assert api.adapter_process(host) is child
    args[-2] = str(worker)
    assert not api.adapter_child(launcher)
    args[-2] = str(script)
    launcher.children = lambda: [child, child]
    with pytest.raises(ValueError):
        api.adapter_process(host)
    launcher.children = lambda: [child]
    args = ["python.exe", str(worker)]
    api.check_source_worker(host, child)
    for target, field, value in [
        (child, "cmdline", lambda: ["python.exe", str(script)]),
        (child, "ppid", lambda: owner.pid + 10),
        (launcher, "is_running", lambda: False),
        (launcher, "exe", lambda: str(script)),
        (api.os, "name", "posix"),
    ]:
        with monkeypatch.context() as patch:
            patch.setattr(target, field, value)
            with pytest.raises(AssertionError):
                api.check_source_worker(host, child)
