import socket
import sys

import pytest


def test_bound_backend_socket_reserves_ephemeral_port_until_uvicorn_uses_it(server):
    listener = server._bind_server_socket(0)
    contender = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        assert listener.getsockname()[0] == "127.0.0.1"
        port = listener.getsockname()[1]
        assert port > 0
        with pytest.raises(OSError):
            contender.bind(("127.0.0.1", port))
    finally:
        contender.close()
        listener.close()


def test_bound_backend_socket_queues_loopback_connections_before_accept(server):
    listener = server._bind_server_socket(0)
    client = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    accepted = None
    try:
        port = listener.getsockname()[1]
        client.settimeout(2)
        client.connect(("127.0.0.1", port))
        accepted, _ = listener.accept()
        assert accepted.getsockname()[1] == port
    finally:
        if accepted is not None:
            accepted.close()
        client.close()
        listener.close()


def test_backend_cli_does_not_accept_a_non_loopback_host(server, monkeypatch, tmp_path):
    monkeypatch.setattr(sys, "argv", [
        "server.py", "--port-file", str(tmp_path / "backend.json"),
        "--host", "0.0.0.0",
    ])
    with pytest.raises(SystemExit):
        server.main()
