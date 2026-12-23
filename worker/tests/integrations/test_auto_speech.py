"""Post-turn speech in isolated native hosts with a gated loopback voice service."""

import base64
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from types import SimpleNamespace

import pytest

from tests.host.test_host import BINARY, frame, native_session, provider, running, submit
from tests.integrations.test_speech import SAMPLE, request


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.fixture
def audio(tmp_path, provider):
    path = tmp_path / "config/llm_config.json"
    state = SimpleNamespace(
        calls=[], path=path, model=provider, entered=threading.Event(),
        release=threading.Event(), returned=threading.Event(),
    )

    class Voice(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            index = len(state.calls)
            state.calls.append((self.path, self.headers.get("Authorization"), body["input"]))
            if not index:
                state.entered.set()
                state.release.wait(8)
            try:
                self.send_response(200)
                self.send_header("Content-Type", "audio/wav")
                self.send_header("Content-Length", str(len(SAMPLE)))
                self.end_headers()
                self.wfile.write(SAMPLE)
            except OSError:
                pass
            finally:
                if not index:
                    state.returned.set()

    with ThreadingHTTPServer(("127.0.0.1", 0), Voice) as endpoint:
        settings = json.loads(path.read_bytes())
        settings["voice"] = {
            "tts_provider": "kokoro", "auto_tts": False,
            "tts": {"kokoro": {"base_url": f"http://127.0.0.1:{endpoint.server_port}/v1"}},
        }
        path.write_text(json.dumps(settings))
        thread = threading.Thread(target=endpoint.serve_forever, args=(.03,), daemon=True)
        thread.start()
        try:
            yield state
        finally:
            state.release.set()
            state.model.release.set()
            endpoint.shutdown()
            thread.join(3)
            assert not thread.is_alive()


def enable(ws, on=True):
    request(ws, "tts:set", "voice", key="auto_tts", value=on)
    frame(ws, "speech:accepted", request_id="voice")


def settled(ws, sid, ticket):
    start = frame(ws, "start", session_id=sid, ticket_id=ticket)
    done = frame(ws, "done", run_id=start["run_id"], durable=True, status="ok")
    frame(ws, "run:settled", run_id=start["run_id"])
    return done


def quiet(ws):
    until = time.monotonic() + .25
    while (remaining := until - time.monotonic()) > 0:
        try:
            event = json.loads(ws.recv(timeout=remaining))
        except TimeoutError:
            return
        assert event["type"] != "speak", event.keys()


def spoken(ws, sid, done):
    speech = frame(ws, "speak", session_id=sid)
    assert speech["run_id"] == done["run_id"]
    assert speech["admission_id"] == done["admission_id"]
    assert speech["mime_type"] == "audio/wav"
    assert base64.b64decode(speech["audio"], validate=True) == SAMPLE


def test_auto_speech_is_opt_in_after_settlement_for_live_owner_only(tmp_path, audio):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as observer:
            sid = native_session(ws)
            assert native_session(observer) == sid
            submit(ws, sid, "silent", "first")
            settled(ws, sid, "silent")
            enable(ws)
            submit(ws, sid, "speak", "second")
            done = settled(ws, sid, "speak")
            assert audio.entered.wait(5)
            request(ws, "cancel", "unrelated", session_id=sid,
                    run_id=done["run_id"], admission_id="wrong")
            frame(ws, "cancelling", accepted=False)
            audio.release.set()
            spoken(ws, sid, done)
            quiet(observer)
            submit(ws, sid, "speak", "second")
            quiet(ws)
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            submit(ws, sid, "speak", "second")
            quiet(ws)
    assert audio.calls == [("/v1/audio/speech", None, done["text"])]
    assert len(audio.model.calls) == 2
    assert base64.b64encode(SAMPLE) not in (tmp_path / "host.log").read_bytes()


@pytest.mark.parametrize("action", ["switch", "cancel", "disconnect", "disable", "supersede", "delete"])
def test_late_auto_speech_cannot_return_to_an_obsolete_turn(tmp_path, audio, action):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as observer:
            sid = native_session(ws)
            assert native_session(observer) == sid
            enable(ws)
            submit(ws, sid, "first", "first")
            done = settled(ws, sid, "first")
            assert audio.entered.wait(5)
            if action == "switch":
                request(ws, "chat:session:new", "away")
                assert frame(ws, "chat:session")["session"]["id"] != sid
                request(ws, "chat:session:get", "back", id=sid)
                assert frame(ws, "chat:session")["session"]["id"] == sid
            elif action == "cancel":
                request(ws, "cancel", "stop", session_id=sid,
                        run_id=done["run_id"], admission_id=done["admission_id"])
                frame(ws, "cancelling", accepted=False)
            elif action == "disable":
                enable(observer, False)
            elif action == "disconnect":
                ws.close()
            elif action == "delete":
                request(observer, "chat:session:delete", "remove", id=sid)
                frame(observer, "chat:session:deleted", request_id="remove")
            else:
                submit(observer, sid, "next", "another")
                second = settled(observer, sid, "next")
                spoken(observer, sid, second)
            audio.release.set()
            assert audio.returned.wait(5)
            if action != "disconnect":
                quiet(ws)
            quiet(observer)
            assert len(audio.calls) == (2 if action == "supersede" else 1)


@pytest.mark.parametrize("action", ["switch", "stale_config", "cancel", "enable_late"])
def test_auto_speech_revalidates_consent_before_first_request(tmp_path, audio, action):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            if action != "enable_late":
                enable(ws)
            submit(ws, sid, "long", "hold")
            start = frame(ws, "start", session_id=sid, ticket_id="long")
            assert audio.model.hold.wait(5)
            if action == "switch":
                request(ws, "chat:session:new", "switch")
                assert frame(ws, "chat:session")["session"]["id"] != sid
            elif action == "stale_config":
                settings = json.loads(audio.path.read_bytes())
                settings["voice"]["auto_tts"] = False
                audio.path.write_text(json.dumps(settings))
            elif action == "cancel":
                request(ws, "cancel", "stop", session_id=sid,
                        run_id=start["run_id"], admission_id=start["admission_id"])
                frame(ws, "cancelling", accepted=True)
            else:
                enable(ws)
            audio.model.release.set()
            frame(ws, "run:settled", run_id=start["run_id"])
            assert not audio.entered.wait(.25)
            assert audio.calls == []
