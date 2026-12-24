"""Main-window project selection and host-private environment names."""

import json
import os
from pathlib import Path

import pytest

from tests.host import test_host as host_api
from tests.host.test_host import frame, native_session, provider, running


pytestmark = pytest.mark.skipif(not host_api.BINARY, reason="requires the native Rust host")


def bind(ws, chat, request, root):
    ws.send(json.dumps({
        "type": "chat:project:set", "chat_id": chat, "request_id": request, "root": root,
    }))
    return frame(ws, "chat:project:result", chat_id=chat, request_id=request)


def test_host_settings_are_not_project_shortcuts(tmp_path, provider, monkeypatch):
    ordinary = tmp_path / "ordinary"
    private = tmp_path / "hidden"
    marker = "VARIANT1_RUST_SYNTHETIC_PROJECT"
    literal = ordinary / ("$" + marker)
    literal.mkdir(parents=True)
    private.mkdir()
    original = host_api.environment
    monkeypatch.setattr(host_api, "environment", lambda profile, owner: {
        **original(profile, owner), "XDG_CACHE_HOME": str(ordinary), marker: str(private),
        "SAMPLE_ROOT": str(private), "DATABASE_URL": str(private),
        "Variant1_Rust_Synthetic_Mixed": str(private),
    })
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        initial = bind(ws, chat, "initial", "$XDG_CACHE_HOME")
        assert initial["ok"] and Path(initial["project"]["root"]).samefile(ordinary)
        names = ["$" + marker, "$" + "{" + marker + "}", "$Variant1_Rust_Synthetic_Mixed",
                 "$VARIANT1_SECRETSTORE_KEY", "$SAMPLE_ROOT", "${DATABASE_URL}"]
        if os.name == "nt":
            names.append("%" + marker + "%")
        for index, name in enumerate(names):
            refused = bind(ws, chat, f"refused-{index}", name)
            assert not refused["ok"] and refused["error"]["code"] == "project_root_not_absolute"
            assert str(private) not in json.dumps(refused)
        current = bind(ws, chat, "unchanged", str(ordinary))
        assert current["ok"] and current["project_revision"] == initial["project_revision"]
        selected = bind(ws, chat, "literal", os.path.join("$XDG_CACHE_HOME", "$" + marker))
        assert selected["ok"] and Path(selected["project"]["root"]).samefile(literal)
        assert not provider.calls
        host.shutdown()
        assert str(private) not in host.log.read_text(encoding="utf-8", errors="replace")
