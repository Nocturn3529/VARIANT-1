"""Constrain CI observations and input to one window created by the test process."""

from __future__ import annotations

import base64
import struct
import subprocess
import sys
import time

from .cua_client import CuaDriverClient, CuaDriverError, CuaToolError


def bounds(raw) -> tuple[int, int, int, int]:
    if isinstance(raw, dict):
        x, y = int(raw["x"]), int(raw["y"])
        right = x + int(raw.get("width", raw.get("w")))
        bottom = y + int(raw.get("height", raw.get("h")))
    elif isinstance(raw, (tuple, list)) and len(raw) == 4:
        x, y, right, bottom = map(int, raw)
    else:
        raise CuaDriverError("missing smoke window bounds")
    if right <= x or bottom <= y:
        raise CuaDriverError("empty smoke window bounds")
    return x, y, right, bottom


def png_size(state: dict) -> tuple[int, int]:
    if state.get("screenshot_error") or state.get("screenshot_frame_valid") is False:
        raise CuaDriverError("the driver could not bind this screenshot to the smoke form")
    encoded = state.get("_image_base64") or state.get("screenshot_base64") or state.get("image_base64")
    if not isinstance(encoded, str) or not 0 < len(encoded) <= 32 * 1024 * 1024:
        raise CuaDriverError("invalid capture size")
    png = base64.b64decode(encoded, validate=True)
    if len(png) < 33 or not png.startswith(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"):
        raise CuaDriverError("a PNG screenshot is required")
    width, height = struct.unpack_from(">II", png, 16)
    if (not width or not height
            or int(state.get("screenshot_width") or state.get("width") or width) != width
            or int(state.get("screenshot_height") or state.get("height") or height) != height):
        raise CuaDriverError("PNG dimensions differ from the driver state")
    return width, height


class OwnedWindow:
    def __init__(self, client: CuaDriverClient, process: subprocess.Popen, title: str):
        self.client = client
        self.process = process
        self.title = title
        self.window_id = 0
        self.session = f"variant1-ci-{process.pid}"

    def _alive(self) -> None:
        if self.process.pid <= 1 or self.process.poll() is not None:
            raise CuaDriverError("the smoke window process is unavailable")

    def _lookup(self) -> dict | None:
        self._alive()
        catalog = self.client.call_tool("list_windows", {"pid": self.process.pid, "session": self.session})
        rows = catalog.get("windows", catalog.get("items", []))
        matches = [row for row in rows if isinstance(row, dict) and row.get("title") == self.title
                   and int(row.get("pid") or 0) == self.process.pid and int(row.get("window_id") or 0) > 0]
        self._alive()
        if len(matches) > 1:
            raise CuaDriverError("ambiguous smoke window")
        return matches[0] if matches else None

    def bind(self, timeout: float) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            row = self._lookup()
            if row:
                self.window_id = int(row["window_id"])
                return
            time.sleep(0.4)
        raise CuaDriverError(f"missing smoke window for PID {self.process.pid}")

    def _current(self) -> dict:
        row = self._lookup()
        if not row or self.window_id <= 0 or int(row["window_id"]) != self.window_id:
            raise CuaDriverError("the smoke window disappeared or changed")
        return row

    def _call(self, tool: str, args: dict) -> dict:
        self._alive()
        result = self.client.call_tool(tool, {
            **args, "pid": self.process.pid, "window_id": self.window_id, "session": self.session,
        })
        self._alive()
        if (int(result.get("pid", self.process.pid)) != self.process.pid
                or int(result.get("window_id", self.window_id)) != self.window_id):
            raise CuaDriverError("driver response names another window")
        if result.get("ok") is False or str(result.get("effect", "")).lower() in {"refused", "none"}:
            raise CuaDriverError(f"driver refused {tool}")
        return result

    def observe(self, capture: bool = False) -> dict:
        row = self._current()
        state = self._call("get_window_state", {
            "include_screenshot": capture, "include_accessibility_tree": True,
            "tree_format": "elements", "max_elements": 5000,
            **({"max_image_dimension": 0} if capture else {}),
        })
        if not isinstance(state.get("elements"), list):
            raise CuaDriverError("missing accessibility view")
        if capture:
            width, height = png_size(state)
            rect = state.get("window_bounds") if state.get("screenshot_frame_valid") is True else None
            left, top, right, bottom = bounds(rect or row.get("bounds") or row)
            if (width, height) != (right - left, bottom - top):
                # The Windows driver can inset DWM bounds by one physical pixel
                # per side. This shifts the PNG origin without rescaling it.
                if (sys.platform != "win32"
                        or (width, height) != (right - left - 2, bottom - top - 2)
                        or (state.get("screenshot_width"), state.get("screenshot_height")) != (width, height)
                        or bounds(state.get("window_bounds")) != bounds(row.get("bounds") or row)):
                    raise CuaDriverError("the smoke form and PNG must have the same pixel scale")
                left += 1
                top += 1
                state["capture_inset"] = 1
            state["capture"] = (left, top, width, height)
        return state

    def action(self, tool: str, args: dict) -> str:
        self._current()
        if tool == "set_value":
            self._call(tool, args)
            return "semantic"
        if tool not in {"type_text", "click"}:
            raise CuaDriverError("unsupported smoke action")
        try:
            self._call(tool, {**args, "delivery_mode": "background"})
            return "background"
        except CuaToolError as error:
            if not error.refused or 'retry this action with delivery_mode:"foreground"' not in str(error).lower():
                raise
            row = self._current()
            if not (row.get("focused") or row.get("foreground")):
                raise CuaDriverError("foreground input requires the focused smoke window") from error
            self._call(tool, {**args, "delivery_mode": "foreground"})
            return "foreground"
