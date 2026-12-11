"""Desktop Fabric adapter over cua-driver, on every platform.

``CuaDriverHost`` owns the driver process. This adapter maps Desktop Fabric's
window identity, observations and actions onto the driver's MCP tools. It
refuses windows that lack a process id, a driver window id, or a verified
process start time, so a recycled pid is never mistaken for the bound window.
"""

from __future__ import annotations

import asyncio
import base64
import math
import os
import sys
from dataclasses import replace
from datetime import datetime
from typing import Any, Callable, Mapping

from .adapter import (
    AdapterCapture,
    AdapterDispatch,
    AdapterFocus,
    AdapterObservation,
)
from .cua_client import (
    CuaDriverClient,
    CuaDriverError,
    CuaToolError,
    cua_driver_env,
    linux_window_backend,
    refusal_message,
    resolve_cua_driver_command,
)
from .driver_host import CuaDriverHost, CuaRunEnded
from .models import (
    AppRecord,
    DesktopElement,
    DesktopObservation,
    DesktopStaleReference,
    DesktopUnavailable,
    ProcessIdentity,
    WindowRecord,
)


_UNPROVEN_CAPTURE = "surface_identity_unproven"
_MAC_AX_STARTUP_REASONS = {"ax_app_launching", "ax_window_unresolved", "ax_tree_empty"}
_STATE_CONTEXT_FIELDS = ("focused_element", "selected_text", "document_text")
_FOREGROUND_RETRY = 'retry this action with delivery_mode:"foreground"'


def linux_started_at_from_stat(stat_text: str, *, btime: int, clk_tck: float) -> float:
    end = stat_text.rfind(")")
    if end < 0:
        return 0.0
    fields = stat_text[end + 2:].split()
    if len(fields) <= 19 or clk_tck <= 0:
        return 0.0
    return float(btime) + int(fields[19]) / float(clk_tck)


def parse_darwin_lstart(text: str) -> float:
    cleaned = " ".join(str(text or "").split())
    if not cleaned:
        return 0.0
    try:
        parsed = datetime.strptime(cleaned, "%a %b %d %H:%M:%S %Y")
    except ValueError:
        return 0.0
    return parsed.timestamp()


def host_process_started_at(pid: int, *, platform: str | None = None) -> float:
    system = platform or sys.platform
    if pid <= 0:
        return 0.0
    try:
        if system.startswith("linux"):
            btime = 0
            with open("/proc/stat", encoding="ascii", errors="replace") as handle:
                for line in handle:
                    if line.startswith("btime "):
                        btime = int(line.split()[1])
                        break
            clk = os.sysconf("SC_CLK_TCK") if hasattr(os, "sysconf") else 100
            with open(f"/proc/{pid}/stat", encoding="ascii", errors="replace") as handle:
                return linux_started_at_from_stat(
                    handle.read(), btime=btime, clk_tck=float(clk),
                )
        if system == "darwin" or system.startswith("win"):
            import psutil

            started_at = psutil.Process(pid).create_time()
            return float(int(started_at)) if system == "darwin" else float(started_at)
    except Exception:
        return 0.0
    return 0.0


def windows_desktop_locked() -> bool:
    """True while the Windows input desktop is the lock or secure desktop."""

    if not sys.platform.startswith("win"):
        return False
    try:
        import ctypes

        user32 = ctypes.windll.user32
        handle = user32.OpenInputDesktop(0, False, 0x0100)
        if not handle:
            return True
        try:
            return not bool(user32.SwitchDesktop(handle))
        finally:
            user32.CloseDesktop(handle)
    except Exception:
        return False


def _windows_foreground_hwnd() -> int:
    if not sys.platform.startswith("win"):
        return 0
    try:
        import ctypes
        from ctypes.wintypes import HWND

        foreground = ctypes.windll.user32.GetForegroundWindow
        foreground.argtypes = []
        foreground.restype = HWND
        return int(foreground() or 0)
    except (AttributeError, OSError):
        return 0


def _current_run_id() -> str:
    try:
        from run_context import current_run_context

        context = current_run_context()
    except Exception:
        return ""
    return str(getattr(context, "run_id", "") or "") if context is not None else ""


def _current_attempt_id() -> str:
    """The admission this run holds; Resume keeps the run id, not this."""

    try:
        from run_context import current_run_context

        context = current_run_context()
    except Exception:
        return ""
    metadata = getattr(context, "metadata", None) if context is not None else None
    return str((metadata or {}).get("admission_id") or "")


class CuaDesktopAdapter:
    """Map cua-driver window tools onto the Desktop Fabric adapter."""

    def __init__(
        self,
        *,
        host: CuaDriverHost | None = None,
        client: Any = None,
        command: list[str] | None = None,
        platform: str | None = None,
        driver_env: Mapping[str, str] | None = None,
        started_at: Callable[[int], float] | None = None,
        locked: Callable[[], bool] | None = None,
        run_id: Callable[[], str] | None = None,
        attempt_id: Callable[[], str] | None = None,
    ) -> None:
        self.platform = platform or sys.platform
        env = dict(driver_env) if driver_env is not None else cua_driver_env(platform=self.platform)
        self.window_backend = linux_window_backend(env) if self.platform.startswith("linux") else None
        if host is None:
            if client is not None:
                host = CuaDriverHost.from_client(client)
            elif command:
                host = CuaDriverHost(list(command), client_factory=lambda argv: CuaDriverClient(argv, env=env))
            else:
                raise CuaDriverError("cua-driver command is empty")
        self.host = host
        self._started_at = started_at or (
            lambda pid: host_process_started_at(pid, platform=self.platform)
        )
        self._locked = locked or (
            windows_desktop_locked if self.platform.startswith("win") else (lambda: False)
        )
        self._run_id = run_id or _current_run_id
        self._attempt_id = attempt_id or _current_attempt_id

    def close(self) -> None:
        self.host.close()

    def end_run(self, run_id: str, attempt_id: str = "") -> None:
        self.host.end_run(run_id, attempt_id)


    def catalog(self, *, backend_instance_id: str) -> tuple[list[AppRecord], list[WindowRecord]]:
        payload = self._tool("list_windows", {}, read_only=True)
        apps: dict[str, AppRecord] = {}
        windows: list[WindowRecord] = []
        for row in _window_rows(payload):
            record = self._window_record(row, backend_instance_id=backend_instance_id)
            if record is None:
                continue
            windows.append(record)
            if record.app_id not in apps:
                apps[record.app_id] = AppRecord(
                    app_id=record.app_id,
                    executable=record.executable,
                    display_name=record.executable or record.title or record.app_id,
                    processes=(ProcessIdentity(record.pid, record.pid_started_at),),
                    running=True,
                )
        return list(apps.values()), windows

    def validate_window(self, window: WindowRecord) -> Mapping[str, Any]:
        native_id = int(window.hwnd or 0)
        if window.pid <= 0 or native_id <= 0 or window.pid_started_at <= 0:
            return {"live": False, "reason": "missing_process_identity"}
        started = float(self._started_at(int(window.pid)) or 0)
        if started <= 0 or abs(started - float(window.pid_started_at)) > 1.0:
            return {"live": False, "reason": "process_start_changed"}
        payload = self._tool("list_windows", {"pid": int(window.pid)}, read_only=True)
        for row in _window_rows(payload):
            if int(row.get("pid") or 0) != int(window.pid):
                continue
            if int(row.get("window_id") or 0) != native_id:
                continue
            state = {
                "live": True,
                "hwnd": native_id,
                "pid": int(window.pid),
                "pid_started_at": window.pid_started_at,
            }
            if self.platform == "darwin" or self.window_backend == "wayland":
                state["bounds"] = _bounds(row)
            foreground_hwnd = _windows_foreground_hwnd() if self.platform.startswith("win") else 0
            if foreground_hwnd:
                state.update(foreground=foreground_hwnd == native_id, foreground_hwnd=foreground_hwnd)
            elif "focused" in row or "foreground" in row:
                state["foreground"] = bool(row.get("focused") or row.get("foreground"))
            return state
        return {"live": False, "reason": "window_missing"}


    async def observe(self, window: WindowRecord, *, mode: str) -> AdapterObservation:
        return await self._observe(window, mode=mode, include_image=False)

    async def observe_with_capture(self, window: WindowRecord, *, mode: str) -> AdapterObservation:
        return await self._observe(window, mode=mode, include_image=True)

    async def _observe(
        self, window: WindowRecord, *, mode: str, include_image: bool,
    ) -> AdapterObservation:
        self._refuse_locked()
        arguments = {
            "pid": int(window.pid),
            "window_id": int(window.hwnd),
            "include_screenshot": include_image,
            "include_accessibility_tree": True,
            "tree_format": "elements",
            "max_elements": 5000,
            **({"max_image_dimension": 0} if include_image else {}),
        }
        state = await self._atool("get_window_state", arguments, read_only=True)
        self._check_window_identity(window, state)
        first_reason = str(state.get("degraded_reason") or "").partition(":")[0]
        retry = (
            self.platform == "darwin" and state.get("degraded") is True
            and not state.get("elements") and first_reason in _MAC_AX_STARTUP_REASONS
        )
        if retry:
            await asyncio.sleep(0.15)
            identity = await asyncio.to_thread(self.validate_window, window)
            if not identity.get("live"):
                raise DesktopStaleReference(f"Window {window.window_id} disappeared or changed during observation")
            if identity.get("bounds"):
                window = replace(window, bounds=identity["bounds"])
            state = await self._atool("get_window_state", arguments, read_only=True)
        # An application-scoped AT-SPI tree may describe a sibling window.
        unbound_tree = self.window_backend == "wayland" and first_reason == "accessibility_window_identity_unproven"
        elements = []
        if not unbound_tree:
            elements.extend(_element(row, linux_atspi=self.platform.startswith("linux"))
                            for row in _element_rows(state, "elements"))
            elements.extend(_element(row, display_only=True) for row in _element_rows(state, "observations"))
        metadata: dict[str, Any] = {
            "adapter": "cua-driver",
            "snapshot_id": str(state.get("snapshot_id") or ""),
            "window_rect": list(window.bounds or ()),
            "degraded": bool(state.get("degraded")),
            "elements_complete": (
                not state.get("degraded")
                and bool(state.get("elements_complete", not state.get("truncated")))
                and not state.get("observations_truncated")
            ),
            "mode": mode,
        }
        if retry:
            metadata["initial_degraded_reason"] = first_reason
        if state.get("degraded") and state.get("degraded_reason"):
            metadata["degraded_reason"] = str(state["degraded_reason"])
        for key in _STATE_CONTEXT_FIELDS:
            if not unbound_tree and state.get(key) not in (None, ""):
                metadata[key] = state.get(key)
        image, image_error = None, ""
        if include_image:
            try:
                image = self._capture_result(window, state)
            except DesktopUnavailable as exc:
                image_error = str(exc)
        return AdapterObservation(
            uia=tuple(elements),
            uia_generation=1,
            completeness="accessibility",
            metadata=metadata,
            image=image,
            image_error=image_error,
        )

    async def capture(self, window: WindowRecord) -> AdapterCapture:
        self._refuse_locked()
        state = await self._atool("get_window_state", {
            "pid": int(window.pid),
            "window_id": int(window.hwnd),
            "include_screenshot": True,
            "include_accessibility_tree": False,
            "max_image_dimension": 0,
        }, read_only=True)
        return self._capture_result(window, state)

    def _check_window_identity(self, window: WindowRecord, state: Mapping[str, Any]) -> None:
        if self.window_backend == "wayland" and (
            state.get("pid") != window.pid or state.get("window_id") != window.hwnd
        ):
            raise DesktopStaleReference("cua-driver did not identify the requested Wayland window and PID")

    def _capture_result(self, window: WindowRecord, state: Mapping[str, Any]) -> AdapterCapture:
        self._check_window_identity(window, state)
        error = state.get("screenshot_error") or {}
        code = str(error.get("code") or "") if isinstance(error, dict) else ""
        if code == _UNPROVEN_CAPTURE or state.get("screenshot_frame_valid") is False:
            raise DesktopUnavailable(
                f"{code or _UNPROVEN_CAPTURE}: cua-driver could not prove this screenshot belongs to the window"
            )
        capture_rect = _rect(state.get("window_bounds")) if state.get("screenshot_frame_valid") is True else None
        if self.window_backend == "wayland" and (
            error or capture_rect is None or state.get("coordinate_frame") != "window"
        ):
            raise DesktopUnavailable(f"{code or _UNPROVEN_CAPTURE}: cua-driver returned no verified window frame")
        png = _png_bytes(state)
        if not png:
            raise DesktopUnavailable("cua-driver returned no window screenshot")
        width = int(state.get("screenshot_width") or state.get("width") or 0)
        height = int(state.get("screenshot_height") or state.get("height") or 0)
        left, top, right, bottom = capture_rect or window.bounds or (0, 0, width, height)
        return AdapterCapture(
            png=png,
            width=width or max(0, right - left),
            height=height or max(0, bottom - top),
            provenance="cua-driver-window",
            occlusion_independent=self.window_backend != "wayland",
            coordinate_transform={
                "window_rect": [left, top, right, bottom],
                "screen_origin": [left, top],
                "capture_size": [width or max(0, right - left), height or max(0, bottom - top)],
                "mode": "window",
                **({"pixels_per_point": state["screenshot_scale"]}
                   if capture_rect and "screenshot_scale" in state else {}),
            },
        )

    async def pointer_scale(self, window: WindowRecord, observation: DesktopObservation) -> float:
        if self.platform != "darwin" and self.window_backend != "wayland":
            return 1
        transform = observation.capture.get("coordinate_transform") or {}
        rect = _rect(transform.get("window_rect"))
        if not rect or rect != window.bounds:
            raise DesktopStaleReference("window geometry changed; observe again before using coordinates")
        if observation.image_ref:
            return 1
        if self.window_backend == "wayland":
            raise DesktopUnavailable("Wayland coordinate input needs a verified window screenshot; observe with include_screenshot=True")
        capture = await self.capture(window)
        if _rect(capture.coordinate_transform["window_rect"]) != rect:
            raise DesktopStaleReference("window geometry changed; observe again before using coordinates")
        scale = capture.coordinate_transform.get("pixels_per_point")
        if not isinstance(scale, (int, float)) or not math.isfinite(scale) or scale <= 0:
            raise DesktopUnavailable("cua-driver could not verify the window's pixel scale")
        return scale


    async def preflight(
        self, window: WindowRecord, *, action: str, delivery: str,
        arguments: Mapping[str, Any],
    ) -> None:
        if int(window.pid or 0) <= 0 or int(window.hwnd or 0) <= 0:
            raise DesktopUnavailable("cua-driver action needs a pid and window id")
        if not str(action or "").strip():
            raise DesktopUnavailable("desktop action is required")
        self._refuse_locked()

    async def dispatch(
        self, window: WindowRecord, *, action: str, delivery: str,
        element: DesktopElement | None, arguments: Mapping[str, Any],
    ) -> AdapterDispatch:
        self._refuse_locked()
        tool, payload = _action_call(window, action, element, arguments)
        if delivery == "physical" and "delivery_mode" in payload:
            payload["delivery_mode"] = "foreground"
        try:
            result = await self._atool(tool, payload)
        except DesktopUnavailable as exc:
            error = exc.__cause__
            if not isinstance(error, CuaToolError):
                raise
            if (self.window_backend not in {"wayland", "xwayland"} and delivery != "semantic"
                    and payload.get("delivery_mode") == "background"
                    and _FOREGROUND_RETRY in str(error).casefold()):
                payload["delivery_mode"] = "foreground"
                result = await self._atool(tool, payload)
            elif error.refused:
                return AdapterDispatch(delivered=False, method=f"cua-driver:{tool}",
                                       metadata={"effect": "refused", "refusal": str(error),
                                                 "delivery_mode": payload.get("delivery_mode")})
            else:
                raise
        effect = str(result.get("effect") or "").casefold()
        delivered = effect not in {"refused", "none"} and result.get("ok") is not False
        path = str(result.get("path") or result.get("route") or "").casefold()
        reported_delivery = result.get("delivery")
        observed_mode = reported_delivery.get("mode") if isinstance(reported_delivery, Mapping) else None
        observed_mode = observed_mode or result.get("delivery_mode")
        if not observed_mode and self.platform.startswith("win"):
            observed_mode = payload.get("delivery_mode")
        metadata = {
            "effect": effect or ("unverifiable" if delivered else "refused"),
            "route": result.get("route"),
            "delivery_mode": observed_mode or payload.get("delivery_mode"),
        }
        if not delivered:
            metadata["refusal"] = refusal_message(result)
        if tool == "set_value" and effect == "confirmed" and any(
            isinstance(item, Mapping) and item.get("kind") == "value_readback"
            for item in result.get("evidence") or ()
        ):
            metadata["value_readback_confirmed"] = True
        if tool == "set_value" or path in {"ax", "uia", "accessibility"} or path.startswith("uia_"):
            metadata["selected_delivery"] = "semantic"
        elif observed_mode == "foreground":
            metadata["selected_delivery"] = "physical"
        elif observed_mode == "background" or (
            self.platform == "darwin" and not observed_mode and path == "synthetic_events"
            and payload.get("delivery_mode") == "background"
        ):
            metadata["selected_delivery"] = "background"
        return AdapterDispatch(
            delivered=delivered,
            method=f"cua-driver:{tool}",
            readback=result.get("value_readback"),
            metadata=metadata,
        )

    async def focus(self, window: WindowRecord) -> AdapterFocus:
        observation = await self.observe(window, mode="uia")
        return AdapterFocus(
            result={"bound" if self.platform.startswith("linux") else "focused": True,
                    "window_id": window.window_id},
            hwnd=int(window.hwnd),
            observation=observation,
        )

    async def focus_session(self, arguments: Mapping[str, Any]) -> AdapterFocus:
        query = str(
            arguments.get("name") or arguments.get("title") or arguments.get("window") or ""
        ).casefold()
        payload = await self._atool("list_windows", {}, read_only=True)
        matches = []
        for row in _window_rows(payload):
            title = str(row.get("title") or _app_name(row)).casefold()
            if query and query not in title:
                continue
            if int(row.get("pid") or 0) > 0 and int(row.get("window_id") or 0) > 0:
                matches.append(row)
        if len(matches) != 1:
            raise DesktopUnavailable(
                "cua-driver focus needs exactly one matching window"
            )
        native_id = int(matches[0]["window_id"])
        return AdapterFocus(
            result={"bound" if self.platform.startswith("linux") else "focused": True,
                    "title": matches[0].get("title") or ""},
            hwnd=native_id,
            observation=AdapterObservation(completeness="accessibility"),
        )

    def capability_report(self) -> Mapping[str, Any]:
        available = self.window_backend != "unavailable"
        per_window = self.window_backend == "wayland"
        return {
            "adapter": "cua-driver",
            "platform": self.platform,
            "supported": True,
            "reason": "",
            "windows_available": available,
            **({"window_backend": self.window_backend} if self.window_backend else {}),
            "driver": dict(self.host.status()),
            "driver_state": {
                "explicitly_bound_per_window": True,
                "checkpointed": False,
                "process_default": False,
                "run_registry": True,
            },
            "perception": {"uia": available, "screenshot": available, "ocr": False},
            "capture": {"cua_window_screenshot": available, "occlusion_independent": available and not per_window},
            "actions": {
                "host_selected_semantic_or_physical": True,
                "physical_input": available and not per_window,
                "background_input": available and not per_window,
                **({"availability": "per_window", "reason": "Wayland input and capture depend on the compositor and the target application's accessibility support."} if per_window else {}),
                "semantic_supported": [
                    "invoke", "set_value", "set_range_value", "focus", "toggle",
                    "select", "expand", "collapse", "scroll_into_view",
                ],
                "physical_supported": [
                    "click", "set_value", "send_keys", "type_text", "scroll", "drag",
                ],
            },
        }


    def _refuse_locked(self) -> None:
        if self._locked():
            raise DesktopUnavailable(
                "The desktop is locked. Ask the user to unlock it, then observe again."
            )

    def _window_record(self, row: Mapping[str, Any], *, backend_instance_id: str) -> WindowRecord | None:
        pid = int(row.get("pid") or 0)
        native_id = int(row.get("window_id") or 0)
        if pid <= 1 or native_id <= 0:
            return None
        started = float(self._started_at(pid) or 0)
        if started <= 0:
            return None
        title = str(row.get("title") or "")
        return WindowRecord(
            window_id=f"cua:{pid}:{native_id}",
            app_id=f"cua-app:{pid}",
            hwnd=native_id,
            pid=pid,
            pid_started_at=started,
            executable=_app_name(row),
            title=title,
            bounds=_bounds(row),
            visible=bool(row.get("is_on_screen", not row.get("minimized"))),
            minimized=bool(row.get("minimized")),
            foreground=bool(row.get("focused") or row.get("foreground")),
            backend_instance_id=backend_instance_id,
        )

    def _tool(self, name: str, arguments: Mapping[str, Any], *, read_only: bool = False) -> dict[str, Any]:
        self._require_display()
        try:
            return self.host.call(name, arguments, run_id=self._run_id(),
                                  attempt_id=self._attempt_id(), read_only=read_only)
        except CuaRunEnded as exc:
            raise DesktopUnavailable(str(exc)) from exc
        except CuaDriverError as exc:
            raise DesktopUnavailable(str(exc)) from exc

    async def _atool(self, name: str, arguments: Mapping[str, Any], *, read_only: bool = False) -> dict[str, Any]:
        self._require_display()
        run_id = self._run_id()
        attempt_id = self._attempt_id()

        def call() -> dict[str, Any]:
            try:
                return self.host.call(name, arguments, run_id=run_id,
                                      attempt_id=attempt_id, read_only=read_only)
            except CuaDriverError as exc:
                raise DesktopUnavailable(str(exc)) from exc

        return await asyncio.to_thread(call)

    def _require_display(self) -> None:
        if self.window_backend == "unavailable":
            raise DesktopUnavailable("No configured Linux window backend is available for this desktop session.")


def select_cua_adapter(platform: str | None = None) -> Any:
    """cua-driver on every platform; explicitly unsupported when it is missing.

    The driver process itself starts on first desktop use.
    """

    from .unsupported import UnsupportedDesktopAdapter

    system = platform or sys.platform
    command = resolve_cua_driver_command()
    if not command:
        return UnsupportedDesktopAdapter(
            platform=system,
            reason="the bundled cua-driver is missing; repair or reinstall VARIANT-1",
        )
    if system == "darwin":
        from .cua_macos import MacDriverClient, MacPermissionRequest, app_bundle_for

        if not app_bundle_for(command[0]):
            return UnsupportedDesktopAdapter(
                platform=system,
                reason="macOS desktop control needs CuaDriver.app; repair or reinstall VARIANT-1",
            )
        permissions = MacPermissionRequest(command[0], env=cua_driver_env())
        host = CuaDriverHost(
            command,
            client_factory=lambda argv: MacDriverClient(argv, permissions=permissions),
        )
        host.permissions = permissions
        return CuaDesktopAdapter(host=host, platform=system)
    return CuaDesktopAdapter(command=command, platform=system)


def _app_name(row: Mapping[str, Any]) -> str:
    return str(
        row.get("app_name") or row.get("executable") or row.get("app") or ""
    )


def _window_rows(payload: Mapping[str, Any]) -> list[Mapping[str, Any]]:
    rows = payload.get("windows")
    if rows is None and isinstance(payload.get("items"), list):
        rows = payload.get("items")
    if isinstance(payload, list):
        rows = payload
    if not isinstance(rows, list):
        return []
    return [row for row in rows if isinstance(row, Mapping)]


def _element_rows(payload: Mapping[str, Any], field: str) -> list[Mapping[str, Any]]:
    rows = payload.get(field)
    if not isinstance(rows, list):
        return []
    return [row for row in rows if isinstance(row, Mapping)]


def _rect(raw: Any) -> tuple[int, int, int, int] | None:
    if isinstance(raw, Mapping):
        try:
            left = int(raw.get("x"))
            top = int(raw.get("y"))
            width = int(raw.get("width", raw.get("w")))
            height = int(raw.get("height", raw.get("h")))
        except (TypeError, ValueError):
            return None
        if width <= 0 or height <= 0:
            return None
        return left, top, left + width, top + height
    if isinstance(raw, (list, tuple)) and len(raw) == 4:
        left, top, right, bottom = (int(value) for value in raw)
        if right > left and bottom > top:
            return left, top, right, bottom
    return None


def _bounds(row: Mapping[str, Any]) -> tuple[int, int, int, int] | None:
    return _rect(row.get("bounds")) or _rect(row)


def _element(row: Mapping[str, Any], *, display_only: bool = False, linux_atspi: bool = False) -> dict[str, Any]:
    token = row.get("element_token") or row.get("id")
    display_only = display_only or token is None or token == ""
    patterns = []
    actions = row.get("actions") or ()
    for action in actions:
        name = action.get("name") if isinstance(action, Mapping) else action
        label = str(name or "").casefold()
        if label in {"press", "invoke", "click", "do_action"}:
            patterns.append("invoke")
        elif "range" in label:
            patterns.append("range_value")
        elif "value" in label:
            patterns.append("value")
        elif "toggle" in label:
            patterns.append("toggle")
        elif "expand" in label or "collapse" in label:
            patterns.append("expand_collapse")
        elif "select" in label:
            patterns.append("selection_item")
        elif "scroll" in label:
            patterns.append("scroll_item")
    enabled = not display_only and bool(row.get("enabled", True))
    states = {"display_only": True} if display_only else {}
    if linux_atspi and enabled and row.get("element_token"):
        # GTK entries expose Activate via AT-SPI Action, and advertise a
        # different interface (EditableText) for writes. Only the driver can
        # prove this particular token is writable when set_value is tried.
        role = str(row.get("role") or "").casefold()
        if row.get("read_only") is True or row.get("readonly") is True:
            states["read_only"] = True
        elif role in {"text", "entry", "password text"} and "activate" in actions:
            states["atspi_value_candidate"] = True
    if enabled and "invoke" not in patterns:
        patterns.append("invoke")
    rect = _rect(row.get("frame") or row.get("bounds"))
    screenshot_rect = _rect(row.get("screenshot_frame"))
    return {
        "role": str(row.get("role") or "control"),
        "name": str(row.get("label") or row.get("name") or ""),
        "value": str(row.get("value") or ""),
        "backend_key": "" if display_only else str(token),
        "automation_id": str(row.get("automation_id") or ""),
        "patterns": [] if display_only else patterns,
        **({"states": states} if states else {}),
        "actionable": enabled,
        "bounds": list(rect) if rect else None,
        **({"screenshot_bounds": list(screenshot_rect)} if screenshot_rect else {}),
        "provenance": "uia",
    }


def _png_bytes(payload: Mapping[str, Any]) -> bytes:
    raw = (
        payload.get("_image_base64")
        or payload.get("screenshot_base64")
        or payload.get("image_base64")
        or ""
    )
    if not raw:
        return b""
    try:
        return base64.b64decode(str(raw))
    except (ValueError, TypeError):
        return b""


def _action_call(
    window: WindowRecord,
    action: str,
    element: DesktopElement | None,
    arguments: Mapping[str, Any],
) -> tuple[str, dict[str, Any]]:
    """One driver tool and its arguments for a Desktop Fabric action.

    Every call names the exact pid and window; points are window-local
    screenshot pixels, the space the driver captures and clicks in.
    """

    normalized = str(action or "").casefold()
    payload: dict[str, Any] = {
        "pid": int(window.pid),
        "window_id": int(window.hwnd),
        "delivery_mode": "background",
    }

    def local_point(x_key: str, y_key: str) -> tuple[int, int]:
        left, top = (window.bounds or (0, 0, 0, 0))[:2]
        scale = arguments.get("pixels_per_unit", 1)
        return (
            round((int(arguments[x_key]) - left) * scale),
            round((int(arguments[y_key]) - top) * scale),
        )

    token = str(element.backend_key or "") if element is not None else ""
    if normalized in {"click", "invoke"}:
        if token:
            payload["element_token"] = token
            return "click", payload
        if arguments.get("x") is None or arguments.get("y") is None:
            raise DesktopUnavailable("cua-driver click needs a control or a point")
        x, y = local_point("x", "y")
        payload.update({"x": x, "y": y})
        button = str(arguments.get("button") or "left").casefold()
        if button == "right":
            return "right_click", payload
        if arguments.get("double"):
            return "double_click", payload
        return "click", payload
    if normalized in {"type", "type_text"}:
        payload["text"] = str(arguments.get("text") or "")
        if token:
            payload["element_token"] = token
        return "type_text", payload
    if normalized in {"send_keys", "press_key"}:
        keys = arguments.get("keys")
        if isinstance(keys, (list, tuple)):
            payload["keys"] = [str(item) for item in keys]
            return "hotkey", payload
        payload["key"] = str(keys or "")
        return "press_key", payload
    if normalized in {"set_value", "set_range_value"}:
        if not token:
            raise DesktopUnavailable(f"cua-driver {normalized} needs a control")
        payload.pop("delivery_mode", None)
        payload.update({"element_token": token, "value": str(arguments.get("value") or "")})
        return "set_value", payload
    if normalized in {"scroll", "scroll_into_view"}:
        if arguments.get("x") is not None and arguments.get("y") is not None:
            x, y = local_point("x", "y")
            payload.update({"x": x, "y": y})
        payload["direction"] = str(arguments.get("direction") or "down")
        payload["amount"] = int(arguments.get("amount") or 1)
        if token:
            payload["element_token"] = token
        return "scroll", payload
    if normalized == "drag":
        x1, y1 = local_point("x1", "y1")
        x2, y2 = local_point("x2", "y2")
        payload.update({"from_x": x1, "from_y": y1, "to_x": x2, "to_y": y2})
        return "drag", payload
    if token:
        payload["element_token"] = token
        return "click", payload
    raise DesktopUnavailable(f"cua-driver has no mapping for {action}")


__all__ = [
    "CuaDesktopAdapter",
    "host_process_started_at",
    "linux_started_at_from_stat",
    "parse_darwin_lstart",
    "select_cua_adapter",
    "windows_desktop_locked",
]
