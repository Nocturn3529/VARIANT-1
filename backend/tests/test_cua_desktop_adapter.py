"""cua-driver adapter maps windows and actions without a live desktop."""

from __future__ import annotations

import base64
import os
import sys

import pytest

from artifacts import ContentAddressedArtifactStore
from desktop_fabric.adapter import AdapterFocus
from desktop_fabric import create_desktop_fabric
from desktop_fabric import cua_adapter as cua_adapter_module
from desktop_fabric.capabilities import _view_result
from desktop_fabric.cua_adapter import (
    CuaDesktopAdapter,
    host_process_started_at,
    linux_started_at_from_stat,
    parse_darwin_lstart,
    select_cua_adapter,
)
from desktop_fabric.cua_client import (
    CuaDriverClient,
    CuaDriverError,
    CuaToolError,
    cua_driver_env,
    linux_window_backend,
    unwrap_tool_result,
)
from desktop_fabric.driver_host import CuaDriverHost, session_label
from desktop_fabric.models import DesktopElement, DesktopObservation, DesktopStaleReference, DesktopUnavailable, WindowRecord
from desktop_fabric.unsupported import UnsupportedDesktopAdapter


class _Died(CuaDriverError):
    """The driver process exits while answering this call."""


class _ScriptedClient:
    def __init__(self, responses, *, version=""):
        self.responses = list(responses)
        self.calls = []
        self.opened = 0
        self.closed = 0
        self.dead = False
        self.server_info = {"name": "cua-driver", "version": version} if version else {}

    def open(self):
        self.opened += 1

    def close(self):
        self.closed += 1

    def alive(self):
        return not self.dead

    def call_tool(self, name, arguments):
        self.calls.append((name, dict(arguments)))
        result = self.responses.pop(0) if self.responses else {}
        if isinstance(result, _Died):
            self.dead = True
        if isinstance(result, Exception):
            raise result
        return result


def _adapter(responses, started=100.0, *, run_id="", locked=False, platform="linux", driver_env=None):
    client = _ScriptedClient(responses)
    adapter = CuaDesktopAdapter(
        client=client, platform=platform, started_at=lambda _pid: started,
        locked=lambda: locked, run_id=lambda: run_id,
        driver_env={"DISPLAY": ":fixture"} if driver_env is None else driver_env,
    )
    return adapter, client


def _window(bounds=(100, 200, 500, 700)):
    return WindowRecord(
        window_id="cua:50:7", app_id="cua-app:50", hwnd=7, pid=50,
        pid_started_at=100.0, bounds=bounds,
    )


def test_linux_and_darwin_start_time_parsers():
    stat = "42 (my proc) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 250 0 0"
    assert linux_started_at_from_stat(stat, btime=1_000, clk_tck=100) == 1002.5
    assert parse_darwin_lstart("Wed Sep 23 12:00:00 2026") > 0
    assert parse_darwin_lstart("") == 0


@pytest.mark.skipif(not sys.platform.startswith("win"), reason="Windows process identity")
def test_windows_process_start_time_identifies_this_process():
    import psutil

    started = host_process_started_at(os.getpid())
    assert started > 0
    assert abs(started - psutil.Process(os.getpid()).create_time()) < 0.01


@pytest.mark.skipif(sys.platform != "darwin", reason="macOS process identity")
@pytest.mark.parametrize("locale", ["C", "fr_FR.UTF-8", "de_DE.UTF-8", "ja_JP.UTF-8"])
def test_macos_process_identity_is_independent_of_date_language(monkeypatch, locale):
    import psutil

    monkeypatch.setenv("LC_ALL", locale)
    started = host_process_started_at(os.getpid())
    assert started == int(psutil.Process(os.getpid()).create_time()) > 0


def test_catalog_reads_the_driver_window_rows():
    adapter, _client = _adapter([{
        "windows": [
            {"pid": 50, "window_id": 7, "title": "Notes", "app_name": "Notes",
             "bounds": {"x": 10, "y": 20, "width": 30, "height": 40}},
            {"title": "no identity"},
            {"pid": 51, "window_id": 8, "title": "dead"},
        ],
    }], started=100.0)
    adapter._started_at = lambda pid: 100.0 if pid == 50 else 0.0
    apps, windows = adapter.catalog(backend_instance_id="backend")
    assert len(windows) == 1
    window = windows[0]
    assert (window.pid, window.hwnd, window.window_id) == (50, 7, "cua:50:7")
    assert window.pid_started_at == 100.0
    assert window.bounds == (10, 20, 40, 60)
    assert window.executable == "Notes"
    assert apps[0].display_name == "Notes"


def test_validate_window_rejects_recycled_pid_and_missing_window():
    adapter, _client = _adapter([{"windows": []}])
    window = WindowRecord(
        window_id="cua:50:7", app_id="cua-app:50", hwnd=7, pid=50,
        pid_started_at=100.0,
    )
    adapter._started_at = lambda _pid: 400.0
    assert adapter.validate_window(window)["reason"] == "process_start_changed"
    adapter._started_at = lambda _pid: 100.0
    assert adapter.validate_window(window)["reason"] == "window_missing"


@pytest.mark.asyncio
@pytest.mark.parametrize(("frame", "bounds"), [
    ({"x": 1, "y": 2, "width": 3, "height": 4}, [1, 2, 4, 6]),
    ({"x": 176, "y": 302, "w": 240, "h": 46}, [176, 302, 416, 348]),
])
async def test_observe_and_click_name_the_exact_pid_and_window(frame, bounds):
    adapter, client = _adapter([
        {"snapshot_id": "s1", "elements": [{
            "element_token": "s1:4", "role": "button", "label": "Save",
            "actions": ["press"], "frame": frame,
        }], "focused_element": "Save"},
        {"effect": "confirmed", "route": "accessibility"},
        {"effect": "refused", "route": "background_unavailable"},
    ])
    window = _window()
    observation = await adapter.observe(window, mode="fused")
    assert observation.uia[0]["backend_key"] == "s1:4"
    assert observation.uia[0]["bounds"] == bounds
    assert "invoke" in observation.uia[0]["patterns"]
    assert observation.metadata["focused_element"] == "Save"
    name, request = client.calls[0]
    assert name == "get_window_state"
    assert (request["pid"], request["window_id"]) == (50, 7)
    assert request["include_screenshot"] is False
    assert request["tree_format"] == "elements"
    element = DesktopElement(
        element_ref="el", observation_id="obs", window_id=window.window_id,
        window_generation=1, element_generation=1, role="button", name="Save",
        backend_key="s1:4",
    )
    sent = await adapter.dispatch(
        window, action="click", delivery="semantic", element=element, arguments={},
    )
    assert sent.delivered is True
    assert client.calls[1][0] == "click"
    assert client.calls[1][1]["element_token"] == "s1:4"
    assert (client.calls[1][1]["pid"], client.calls[1][1]["window_id"]) == (50, 7)
    refused = await adapter.dispatch(
        window, action="click", delivery="physical", element=None,
        arguments={"x": 130, "y": 240, "button": "left"},
    )
    assert refused.delivered is False
    assert (client.calls[2][1]["x"], client.calls[2][1]["y"]) == (30, 40)


@pytest.mark.parametrize(("action", "delivery", "foreground_hwnd", "reported_delivery", "state"), [
    ("click", "auto", 99, "background", "verified"),
    ("set_value", "auto", 99, "semantic", "verified"),
    ("click", "physical", 7, "physical", "verified"),
    ("click", "physical", 99, "physical", "unknown_effect"),
])
@pytest.mark.asyncio
async def test_windows_driver_delivery_reaches_durable_service_receipts(
    tmp_path, monkeypatch, action, delivery, foreground_hwnd, reported_delivery, state,
):
    class DeliveryClient(_ScriptedClient):
        def __init__(self):
            super().__init__([])
            self.value = "before"
            self.snapshot = 0

        def call_tool(self, name, arguments):
            self.calls.append((name, dict(arguments)))
            if name == "list_windows":
                return {"windows": [{
                    "pid": 50, "window_id": 7, "app_name": "Fixture",
                    "x": 100, "y": 200, "width": 400, "height": 500,
                }]}
            if name == "get_window_state":
                self.snapshot += 1
                result = {}
                if arguments["include_accessibility_tree"]:
                    if arguments.get("tree_format") == "elements":
                        result["elements"] = [{
                            "element_token": f"{self.snapshot}:0", "role": "Edit", "label": "Document",
                            "value": self.value, "actions": ["press", "set_value"],
                            "frame": {"x": 120, "y": 220, "w": 30, "h": 15},
                        }]
                        result["observations"] = [{"role": "Text", "label": "Document", "value": "caption"}]
                        result["elements_complete"] = True
                        result["observations_truncated"] = True
                    else:
                        result["tree_markdown"] = '- [0] Edit "Document"'
                if arguments["include_screenshot"]:
                    result.update(screenshot_base64="iVBORw0KGgo=", screenshot_width=400, screenshot_height=500)
                    if result.get("elements"):
                        result["elements"][0]["screenshot_frame"] = {"x": 14, "y": 20, "w": 30, "h": 15}
                return result
            assert name in {"click", "set_value"}
            assert arguments["element_token"] == f"{self.snapshot}:0"
            self.value = "after"
            if name == "set_value":
                return {"effect": "confirmed"}
            if arguments["delivery_mode"] == "foreground":
                return {"effect": "confirmed", "path": "pixel", "delivery_mode": "foreground"}
            return {"effect": "confirmed", "path": "post_message"}

    client = DeliveryClient()
    adapter = CuaDesktopAdapter(
        client=client, platform="win32", started_at=lambda _pid: 100.0,
        locked=lambda: False,
    )
    monkeypatch.setattr(cua_adapter_module, "_windows_foreground_hwnd", lambda: foreground_hwnd)
    fabric = create_desktop_fabric(
        path=str(tmp_path / "desktop.sqlite3"),
        artifact_store=ContentAddressedArtifactStore(str(tmp_path / "artifacts")),
        adapter=adapter, backend_instance_id="fixture",
    )
    try:
        fabric.refresh_catalog()
        window = "cua:50:7"
        assert adapter.validate_window(_window())["foreground"] is (foreground_hwnd == 7)
        source = await fabric.observe(window, mode="uia", include_image=True)
        assert source.image_ref and len(source.elements) == 2
        view = _view_result(_window(), source, include_text=True)
        assert view["controls"][0]["bounds"] == [14, 20, 44, 35]
        page = view["control_page"]
        assert page == {"returned": 2, "total": 2, "has_more": False, "source_complete": False}
        label = next(item for item in source.elements if item.role == "Text")
        assert label.value == "caption" and not label.actionable
        assert not label.backend_key and not label.patterns
        with pytest.raises(DesktopUnavailable, match="display-only"):
            await fabric.act(window, "type_text", target=label.element_ref,
                             arguments={"text": "never sent"}, source_observation=source)
        assert all(name != "type_text" for name, _args in client.calls)
        assert client.snapshot == 1
        result = await fabric.act(
            window, action, delivery=delivery, target="Document",
            arguments={"value": "after"} if action == "set_value" else {},
            expect={"property": "value", "equals": "after"}, include_image_evidence=False,
            source_observation=source,
        )
        persisted = fabric.repository.get_operation(result.operation_id)
        assert persisted.state == state
        assert persisted.dispatch["selected_delivery"] == reported_delivery
        assert persisted.dispatch["input_sent"] is True
        if state == "verified":
            assert persisted.evidence["checks"][0]["actual"] == "after"
        else:
            assert persisted.evidence["focus_stolen"] is True
            assert persisted.evidence["input_sent"] is True
        assert sum(name in {"click", "set_value"} for name, _args in client.calls) == 1
    finally:
        fabric.close()


@pytest.mark.asyncio
async def test_right_click_double_click_and_drag_use_the_driver_argument_names():
    adapter, client = _adapter([{}, {}, {}])
    window = _window()
    await adapter.dispatch(window, action="click", delivery="physical", element=None,
                           arguments={"x": 110, "y": 210, "button": "right"})
    await adapter.dispatch(window, action="click", delivery="physical", element=None,
                           arguments={"x": 110, "y": 210, "double": True})
    await adapter.dispatch(window, action="drag", delivery="physical", element=None,
                           arguments={"x1": 110, "y1": 210, "x2": 150, "y2": 260})
    (right, right_args), (double, double_args), (drag, drag_args) = client.calls
    assert (right, double, drag) == ("right_click", "double_click", "drag")
    assert right_args["pid"] == 50 and double_args["pid"] == 50
    assert (drag_args["from_x"], drag_args["from_y"], drag_args["to_x"], drag_args["to_y"]) == (10, 10, 50, 60)


@pytest.mark.asyncio
@pytest.mark.parametrize(("reported_mode", "selected"), [(None, "background"), ("foreground", "physical")])
async def test_mac_targeted_events_use_the_driver_delivery_mode(reported_mode, selected):
    receipt = {"effect": "unverifiable", "route": "synthetic_events"}
    if reported_mode:
        receipt["delivery_mode"] = reported_mode
    adapter = CuaDesktopAdapter(client=_ScriptedClient([receipt]), platform="darwin", locked=lambda: False)
    result = await adapter.dispatch(_window(), action="click", delivery="auto", element=None,
                                    arguments={"x": 110, "y": 210})
    assert result.delivered
    assert result.metadata["selected_delivery"] == selected
    assert result.metadata["effect"] == "unverifiable"


@pytest.mark.asyncio
async def test_delivery_follows_the_fabric_and_retries_in_the_foreground_when_asked():
    refusal = CuaToolError(
        "Background delivery is not available for target window class 'TkTopLevel' on this event "
        'kind (text_input). Retry this action with delivery_mode:"foreground"; Cua Driver will '
        'activate the target for the action and restore the previous foreground afterward.')
    adapter, client = _adapter([{}, refusal, {"effect": "confirmed"}, refusal])
    window = _window()
    await adapter.dispatch(window, action="type_text", delivery="physical", element=None,
                           arguments={"text": "a"})
    retried = await adapter.dispatch(window, action="type_text", delivery="auto", element=None,
                                     arguments={"text": "b"})
    assert [args["delivery_mode"] for _name, args in client.calls] == [
        "foreground", "background", "foreground"]
    assert retried.delivered and retried.metadata["delivery_mode"] == "foreground"
    # Semantic input never falls back to raising the window.
    with pytest.raises(DesktopUnavailable, match="foreground"):
        await adapter.dispatch(window, action="type_text", delivery="semantic", element=None,
                               arguments={"text": "c"})
    assert len(client.calls) == 4


@pytest.mark.asyncio
async def test_unconfirmed_input_with_foreground_hint_in_diagnostics_is_not_retried():
    error = CuaDriverError('cua-driver timed out. Earlier diagnostic: retry this action with delivery_mode:"foreground"')
    adapter, client = _adapter([error])
    with pytest.raises(DesktopUnavailable, match="timed out"):
        await adapter.dispatch(_window(), action="type_text", delivery="auto", element=None,
                               arguments={"text": "send once"})
    assert [args["delivery_mode"] for _, args in client.calls] == ["background"]


@pytest.mark.asyncio
@pytest.mark.parametrize(("method", "reason"), [
    ("focus", "ax_window_unresolved"),
    ("observe", "ax_app_launching"),
    ("observe_with_capture", "ax_tree_empty"),
])
async def test_first_mac_observation_recovers_the_same_window(method, reason):
    blocked = {"degraded": True, "degraded_reason": reason + ": not ready", "elements": [],
               "observations": [{"role": "Text", "value": "old"}]}
    window = _window()
    windows = {"windows": [{"pid": window.pid, "window_id": window.hwnd,
                           "bounds": {"x": 110, "y": 220, "width": 400, "height": 500}}]}
    ready = {"snapshot_id": "new", "elements": [{"role": "AXTextArea", "value": "ready", "element_token": "new:0"}],
             "_image_base64": base64.b64encode(b"new frame").decode(), "screenshot_width": 400, "screenshot_height": 500}
    adapter, client = _adapter([blocked, windows, ready], platform="darwin")
    if method == "focus":
        result = (await adapter.focus(window)).observation
    else:
        result = await getattr(adapter, method)(window, mode="uia")
    assert [name for name, _ in client.calls] == ["get_window_state", "list_windows", "get_window_state"]
    first, _, last = [args for _, args in client.calls]
    assert first == last
    assert (last["pid"], last["window_id"], last["include_screenshot"]) == (window.pid, window.hwnd, method == "observe_with_capture")
    assert [(node["backend_key"], node["value"]) for node in result.uia] == [("new:0", "ready")]
    assert result.metadata["initial_degraded_reason"] == reason
    assert result.metadata["window_rect"] == [110, 220, 510, 720]
    assert result.metadata["snapshot_id"] == "new" and not result.metadata["degraded"]
    if method == "observe_with_capture":
        assert result.image.png == b"new frame"


@pytest.mark.asyncio
@pytest.mark.parametrize(("platform", "state"), [
    ("darwin", {"degraded": True, "degraded_reason": "screen_locked: locked"}),
    ("darwin", {"elements_complete": True, "elements": []}),
    ("darwin", {"degraded": True, "degraded_reason": "ax_tree_empty", "elements": [{"role": "AXButton"}]}),
    ("win32", {"degraded": True, "degraded_reason": "ax_window_unresolved"}),
    ("linux", {"degraded": True, "degraded_reason": "ax_tree_empty"}),
])
async def test_non_startup_observations_use_a_single_snapshot(platform, state):
    adapter, client = _adapter([state], platform=platform)
    await adapter.observe(_window(), mode="uia")
    assert [name for name, _ in client.calls] == ["get_window_state"]


@pytest.mark.asyncio
async def test_unresolved_mac_window_reports_incomplete_controls_after_one_retry():
    reason = "ax_window_unresolved: window still unavailable"
    blocked = {"degraded": True, "degraded_reason": reason, "elements_complete": True}
    window = _window()
    adapter, client = _adapter([blocked, {"windows": [{"pid": window.pid, "window_id": window.hwnd}]}, blocked], platform="darwin")
    result = await adapter.observe(window, mode="uia")
    observation = DesktopObservation("obs", window.window_id, 1, "uia", (), capture={"adapter": result.metadata})
    view = _view_result(window, observation, include_text=True)
    assert view["controls"] == [] and view["control_page"]["source_complete"] is False
    assert view["observation_status"] == "degraded" and view["controls_hint"] == reason
    assert len(client.calls) == 3


@pytest.mark.asyncio
async def test_mac_accessibility_retry_rejects_a_replaced_process():
    blocked = {"degraded": True, "degraded_reason": "ax_app_launching"}
    adapter, client = _adapter([blocked], started=150.0, platform="darwin")
    with pytest.raises(DesktopStaleReference):
        await adapter.observe(_window(), mode="uia")
    assert [name for name, _ in client.calls] == ["get_window_state"]


@pytest.mark.asyncio
async def test_capture_reads_the_image_content_item():
    png = b"\x89PNG\r\n\x1a\nfake"
    adapter, client = _adapter([unwrap_tool_result({
        "structuredContent": {"screenshot_width": 400, "screenshot_height": 500},
        "content": [{"type": "image", "mimeType": "image/png",
                     "data": base64.b64encode(png).decode()}],
    })])
    captured = await adapter.capture(_window())
    assert captured.png == png
    assert (captured.width, captured.height) == (400, 500)
    assert captured.occlusion_independent is True
    assert captured.coordinate_transform["screen_origin"] == [100, 200]
    assert client.calls[0][1]["include_accessibility_tree"] is False
    # Native resolution: the driver reads x/y in the returned PNG's pixels.
    assert client.calls[0][1]["max_image_dimension"] == 0


@pytest.mark.asyncio
async def test_capture_refuses_unproven_screenshot():
    adapter, _client = _adapter([{
        "screenshot_error": {"code": "surface_identity_unproven"},
        "screenshot_base64": "aGk=",
    }])
    with pytest.raises(Exception, match="prove this screenshot"):
        await adapter.capture(_window((0, 0, 10, 10)))


@pytest.mark.asyncio
async def test_locked_desktop_is_reported_instead_of_acting():
    adapter, client = _adapter([], locked=True)
    with pytest.raises(DesktopUnavailable, match="desktop is locked"):
        await adapter.dispatch(_window(), action="click", delivery="physical",
                               element=None, arguments={"x": 110, "y": 210})
    with pytest.raises(DesktopUnavailable, match="desktop is locked"):
        await adapter.observe(_window(), mode="uia")
    assert client.calls == []


@pytest.mark.asyncio
async def test_focus_returns_the_native_window_id():
    adapter, _client = _adapter([{"elements": []}])
    window = WindowRecord(
        window_id="cua:50:7", app_id="cua-app:50", hwnd=7, pid=50,
        pid_started_at=100.0,
    )
    focused = await adapter.focus(window)
    assert isinstance(focused, AdapterFocus)
    assert focused.hwnd == 7


@pytest.mark.asyncio
async def test_each_run_drives_its_own_session_and_late_input_is_refused():
    adapter, client = _adapter([{}, {}], run_id="run-1")
    window = _window()
    await adapter.dispatch(window, action="click", delivery="physical", element=None,
                           arguments={"x": 110, "y": 210})
    assert client.calls[0][1]["session"] == session_label("run-1") == "variant1-run-1"
    adapter.end_run("run-1")
    assert client.calls[1] == ("end_session", {"session": "variant1-run-1"})
    with pytest.raises(DesktopUnavailable, match="run has ended"):
        await adapter.dispatch(window, action="click", delivery="physical", element=None,
                               arguments={"x": 110, "y": 210})
    assert len(client.calls) == 2


def test_missing_driver_stays_unsupported_with_a_reason(monkeypatch):
    monkeypatch.setattr(
        "desktop_fabric.cua_adapter.resolve_cua_driver_command", lambda: None,
    )
    for platform in ("win32", "linux", "darwin"):
        adapter = select_cua_adapter(platform)
        assert isinstance(adapter, UnsupportedDesktopAdapter)
        assert "cua-driver is missing" in adapter.capability_report()["reason"]


def test_every_platform_selects_cua_without_starting_the_driver(monkeypatch):
    monkeypatch.setattr(
        "desktop_fabric.cua_adapter.resolve_cua_driver_command",
        lambda: ["cua-driver", "mcp"],
    )
    # macOS needs CuaDriver.app; tests/test_cua_macos.py covers it.
    for platform in ("win32", "linux"):
        adapter = select_cua_adapter(platform)
        assert isinstance(adapter, CuaDesktopAdapter)
        assert adapter.host.status()["running"] is False


def test_host_restarts_a_dead_driver_but_never_replays_input():
    clients = []

    def factory(_argv):
        clients.append(_ScriptedClient([], version="0.28.2"))
        return clients[-1]

    host = CuaDriverHost(["cua-driver", "mcp"], client_factory=factory, expected_version="0.28.2")
    assert host.status()["running"] is False
    host.call("list_windows", {}, read_only=True)
    assert host.generation == 1
    # The process dies during an action: the error surfaces, nothing is retried.
    clients[0].responses = [_Died("closed")]
    with pytest.raises(CuaDriverError):
        host.call("click", {"pid": 1, "window_id": 2})
    assert [name for name, _ in clients[0].calls] == ["list_windows", "click"]
    # The next call starts a fresh process.
    host.call("list_windows", {}, read_only=True)
    assert host.generation == 2 and len(clients) == 2
    # A read interrupted by process death is retried once on a new process.
    clients[1].responses = [_Died("closed")]
    host.call("list_windows", {}, read_only=True)
    assert host.generation == 3
    assert [name for name, _ in clients[2].calls] == ["list_windows"]


def test_host_refuses_a_driver_that_does_not_match_the_pin():
    client = _ScriptedClient([], version="0.30.0")
    host = CuaDriverHost(["cua-driver", "mcp"], client_factory=lambda _argv: client,
                         expected_version="0.28.2")
    with pytest.raises(CuaDriverError, match="does not match the pinned 0.28.2"):
        host.call("list_windows", {}, read_only=True)
    assert client.closed == 1


def test_failed_retirement_is_retried_before_starting_another_driver():
    class RetiringClient(_ScriptedClient):
        def close(self):
            super().close()
            if self.closed == 1:
                raise OSError("fixture process still exiting")

    first = RetiringClient([_Died("lost input acknowledgement")])
    second = _ScriptedClient([{"fresh": True}])
    clients = iter([first, second])
    host = CuaDriverHost(["fixture"], client_factory=lambda _: next(clients), expected_version="")
    try:
        with pytest.raises(CuaDriverError, match="retire"):
            host.call("click", {})
        assert not host.status()["running"] and first.closed == 1 and second.opened == 0
        assert host.call("list_windows", {}, read_only=True) == {"fresh": True}
        assert first.closed == 2
        assert [name for name, _ in first.calls + second.calls] == ["click", "list_windows"]
    finally:
        host.close()


def test_driver_environment_has_no_secrets_and_telemetry_is_off():
    env = cua_driver_env({
        "PATH": "/bin", "SystemRoot": r"C:\Windows", "DISPLAY": ":0",
        "OPENROUTER_API_KEY": "secret", "VARIANT1_DATA_DIR": "/data",
        "LC_ALL": "C.UTF-8", "AWS_SECRET_ACCESS_KEY": "secret",
    })
    assert env["DO_NOT_TRACK"] == "1"
    assert env["CUA_DRIVER_RS_TELEMETRY_ENABLED"] == "0"
    assert {"PATH", "SystemRoot", "DISPLAY", "LC_ALL"} <= set(env)
    assert "OPENROUTER_API_KEY" not in env and "AWS_SECRET_ACCESS_KEY" not in env
    assert "VARIANT1_DATA_DIR" not in env
    opted_in = cua_driver_env({"PATH": "/bin", "VARIANT1_CUA_TELEMETRY": "1"})
    assert "DO_NOT_TRACK" not in opted_in
    assert "CUA_DRIVER_RS_TELEMETRY_ENABLED" not in opted_in


_HYPRLAND = {"WAYLAND_DISPLAY": "wayland-fixture", "DISPLAY": ":fixture",
             "HYPRLAND_INSTANCE_SIGNATURE": "fixture", "XDG_RUNTIME_DIR": "/fixture/run"}


@pytest.mark.parametrize(("base", "backend"), [
    ({}, "unavailable"),
    ({"DISPLAY": ":fixture"}, "x11"),
    ({"XDG_SESSION_TYPE": "wayland", "DISPLAY": ":fixture"}, "xwayland"),
    ({"WAYLAND_DISPLAY": "", "DISPLAY": ":fixture"}, "x11"),
    (_HYPRLAND, "wayland"),
    ({**_HYPRLAND, "CUA_DRIVER_RS_ENABLE_WAYLAND": " false "}, "xwayland"),
    ({"WAYLAND_DISPLAY": "wayland-fixture", "DISPLAY": ":fixture"}, "xwayland"),
    ({"WAYLAND_DISPLAY": "wayland-fixture", "DISPLAY": ":fixture", "CUA_DRIVER_RS_ENABLE_WAYLAND": "1"}, "wayland"),
    ({"WAYLAND_DISPLAY": "wayland-fixture"}, "wayland"),
    ({"WAYLAND_DISPLAY": "wayland-fixture", "CUA_DRIVER_RS_ENABLE_WAYLAND": "0"}, "unavailable"),
])
def test_linux_driver_route_matches_its_child_environment(base, backend):
    env = cua_driver_env({**base, "CUA_DRIVER_EXPERIMENTAL_HYPRLAND_INPUT": "1"}, platform="linux")
    assert linux_window_backend(env) == backend
    assert "CUA_DRIVER_EXPERIMENTAL_HYPRLAND_INPUT" not in env
    if "HYPRLAND_INSTANCE_SIGNATURE" in base:
        assert env["HYPRLAND_INSTANCE_SIGNATURE"] == "fixture"
    adapter, _client = _adapter([], driver_env=env)
    report = adapter.capability_report()
    assert report["window_backend"] == backend
    assert report["windows_available"] == (backend != "unavailable")
    if backend == "wayland":
        assert report["actions"]["availability"] == "per_window"
    elif backend == "unavailable":
        with pytest.raises(DesktopUnavailable, match="No configured Linux window backend"):
            adapter.catalog(backend_instance_id="fixture")
        assert not _client.calls


@pytest.mark.asyncio
@pytest.mark.parametrize("identity", [{}, {"pid": 50, "window_id": 8}, {"pid": 51, "window_id": 7}])
async def test_native_wayland_focus_refuses_an_unproven_binding(identity):
    adapter, client = _adapter([identity], driver_env=cua_driver_env(_HYPRLAND, platform="linux"))
    with pytest.raises(DesktopStaleReference, match="window and PID"):
        await adapter.focus(_window())
    assert [name for name, _ in client.calls] == ["get_window_state"]


@pytest.mark.asyncio
async def test_native_wayland_window_capture_and_tree_keep_separate_proof():
    identity = {"pid": 50, "window_id": 7}
    image = {"screenshot_width": 400, "screenshot_height": 500, "screenshot_base64": "aGk=", "coordinate_frame": "window",
             "window_bounds": {"x": 100, "y": 200, "width": 400, "height": 500}, **identity}
    reason = "accessibility_window_identity_unproven: application-scoped"
    adapter, client = _adapter([
        {**image, "screenshot_frame_valid": True, "degraded": True, "degraded_reason": reason,
         "elements": [{"label": "Sibling window"}], "document_text": "Sibling text"},
        {**image, "screenshot_error": {"code": "surface_identity_unproven"}, "elements": [{"role": "button"}]},
        {**image}, {**image, "coordinate_frame": "desktop", "screenshot_frame_valid": True}, identity,
    ], driver_env=cua_driver_env(_HYPRLAND, platform="linux"))
    window = _window()
    first = await adapter.observe_with_capture(window, mode="uia")
    assert first.image and first.uia == () and "document_text" not in first.metadata
    assert first.metadata["degraded_reason"] == reason
    second = await adapter.observe_with_capture(window, mode="uia")
    assert second.uia and second.image is None and "surface_identity_unproven" in second.image_error
    with pytest.raises(DesktopUnavailable, match="verified window frame"):
        await adapter.capture(window)
    with pytest.raises(DesktopUnavailable, match="verified window frame"):
        await adapter.capture(window)
    focused = await adapter.focus(window)
    assert focused.result == {"bound": True, "window_id": window.window_id}
    assert {name for name, _ in client.calls} == {"get_window_state"}


@pytest.mark.asyncio
async def test_pinned_wayland_refusal_and_delivery_reach_the_durable_receipt(tmp_path):
    identity = {"pid": 50, "window_id": 0x62A123456789}
    bounds = {"x": 100, "y": 200, "width": 400, "height": 500}
    calls = []

    def respond(method, params):
        assert method == "tools/call"
        name, args = params["name"], params["arguments"]
        calls.append(name)
        if name == "list_windows":
            return {"structuredContent": {"windows": [{**identity, "title": "Fixture", "bounds": bounds,
                                                       "is_on_screen": False}]}}
        assert (args["pid"], args["window_id"]) == tuple(identity.values())
        if name == "get_window_state":
            return {"structuredContent": {**identity, "window_bounds": bounds,
                                          "elements": [{"role": "button", "element_token": "s1:4", "label": "Save",
                                                        "actions": ["press"]},
                                                       {"role": "text", "element_token": "s1:5", "label": "Entry",
                                                        "actions": ["activate"]},
                                                       {"role": "text", "element_token": "s1:6", "label": "Read only",
                                                        "read_only": True, "actions": ["activate"]},
                                                       {"role": "text", "element_token": "s1:7", "label": "Unwritable",
                                                        "actions": ["activate"]}]}}
        if name == "set_value":
            assert args["element_token"] in {"s1:5", "s1:7"}
            assert args.get("delivery_mode", "background") == "background"
            if args["element_token"] == "s1:7":
                return {"isError": True, "structuredContent": {"effect": "none", "code": "set_value_unavailable",
                                                               "detail": "No accessibility write route"}}
            return {"structuredContent": {"effect": "confirmed", "route": "accessibility",
                                          "delivery": {"mode": "background"}, "evidence": [{"kind": "value_readback"}]}}
        assert args["delivery_mode"] == "background"
        if name == "click":
            assert args["element_token"] == "s1:4"
            return {"structuredContent": {"effect": "confirmed", "route": "accessibility", "delivery": {"mode": "background"}}}
        assert name == "press_key"
        return {"isError": True, "structuredContent": {
            "effect": "refused", "error": {"code": "background_unavailable",
                                           "hint": 'Retry this action with delivery_mode:"foreground"'}}}

    client = CuaDriverClient(["fixture"], env={})
    client._request = respond
    client.open = lambda: None
    client.alive = lambda: True
    adapter = CuaDesktopAdapter(client=client, platform="linux", started_at=lambda _pid: 100,
                                driver_env=cua_driver_env(_HYPRLAND, platform="linux"))
    fabric = create_desktop_fabric(path=str(tmp_path / "desktop.db"), adapter=adapter,
                                   artifact_store=ContentAddressedArtifactStore(str(tmp_path / "artifacts")))
    try:
        _, windows = fabric.refresh_catalog()
        window, = windows
        assert not window.visible and window.hwnd == identity["window_id"]
        view = await fabric.observe(window, include_image=False)
        clicked = await fabric.act(window, "click", target=view.elements[0], source_observation=view,
                                   include_image_evidence=False)
        assert clicked.dispatch["selected_delivery"] == "semantic" and clicked.dispatch["input_sent"]
        refused = await fabric.act(window, "send_keys", arguments={"keys": "enter"}, include_image_evidence=False)
        assert refused.state == "no_effect" and refused.dispatch["input_sent"] is False
        assert "background_unavailable" in refused.error
        assert calls.count("press_key") == 1
        with pytest.raises(DesktopUnavailable, match="verified window screenshot"):
            await fabric.act(window, "click", arguments={"x": 100, "y": 200}, source_observation=view)
        assert calls.count("click") == 1
        entries = {element.name: element for element in view.elements}
        assert "value" not in entries["Entry"].patterns
        async def set_value(name, expect=None):
            return await fabric.act(window, "set_value", target=entries[name], source_observation=view,
                                    delivery="semantic", arguments={"value": "new text"}, include_image_evidence=False,
                                    expect=expect)
        written = await set_value("Entry")
        assert written.state == "verified" and written.dispatch["input_sent"]
        assert written.evidence["verification"] == "driver_confirmed_value_readback"
        assert written.evidence["readback"] is None
        other = await set_value("Entry", expect={"readback_equals": "another value"})
        assert other.state != "verified"
        assert other.evidence["checks"] == [{"kind": "readback_equals", "expected": "another value",
                                            "actual": None, "passed": False}]
        with pytest.raises(DesktopUnavailable, match="read-only"):
            await set_value("Read only")
        refused_value = await set_value("Unwritable")
        assert refused_value.state == "no_effect" and "No accessibility write route" in refused_value.error
        assert calls.count("set_value") == 3
        assert "type_text" not in calls
    finally:
        fabric.close()


@pytest.mark.asyncio
async def test_xwayland_refusal_never_escalates_an_automatic_request_to_foreground():
    error = CuaToolError('background_unavailable: retry this action with delivery_mode:"foreground"', refused=True)
    adapter, client = _adapter([error], driver_env=cua_driver_env({**_HYPRLAND, "CUA_DRIVER_RS_ENABLE_WAYLAND": "0"}, platform="linux"))
    result = await adapter.dispatch(_window(), action="type_text", delivery="auto",
                                    element=None, arguments={"text": "fixture"})
    assert not result.delivered and "background_unavailable" in result.metadata["refusal"]
    assert [args["delivery_mode"] for _, args in client.calls] == ["background"]


def test_stdio_client_speaks_newline_delimited_mcp():
    script = r"""
import json, sys
def read_message():
    line = sys.stdin.buffer.readline()
    if not line:
        return None
    return json.loads(line.decode())
def write_message(payload):
    sys.stdout.buffer.write(json.dumps(payload).encode() + b"\n")
    sys.stdout.buffer.flush()
while True:
    message = read_message()
    if not message:
        break
    if message.get("method") == "initialize":
        write_message({"jsonrpc":"2.0","id":message["id"],"result":{
            "protocolVersion":"2025-06-18","serverInfo":{"name":"cua-driver","version":"0.28.2"}}})
    elif message.get("method") == "notifications/initialized":
        continue
    elif message.get("method") == "tools/call":
        write_message({"jsonrpc":"2.0","id":message["id"],"result":{
            "structuredContent":{"windows":[{"pid":4,"window_id":9,"title":"Calc"}]}
        }})
        break
"""
    client = CuaDriverClient([sys.executable, "-c", script], timeout_s=5)
    client.open()
    try:
        assert client.server_info["version"] == "0.28.2"
        assert client.alive()
        result = client.call_tool("list_windows", {"session": "variant1"})
    finally:
        client.close()
    assert result["windows"][0]["title"] == "Calc"
    assert not client.alive()


def test_unwrap_prefers_structured_content_and_keeps_the_image():
    assert unwrap_tool_result({
        "structuredContent": {"ok": True},
        "content": [{"type": "text", "text": "{\"ok\": false}"}],
    }) == {"ok": True}
    unwrapped = unwrap_tool_result({
        "structuredContent": {"pid": 1},
        "content": [{"type": "image", "mimeType": "image/png", "data": "aGk="}],
    })
    assert unwrapped["_image_base64"] == "aGk=" and unwrapped["_image_mime_type"] == "image/png"
