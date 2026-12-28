"""Exercise all three CI entrypoints with no desktop, network, or driver subprocess."""

from __future__ import annotations

import contextlib
import io
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))

from driver import cua_client, cua_macos  # noqa: E402
from driver.cua_client import CuaDriverError, CuaToolError  # noqa: E402
from driver.window import OwnedWindow, png_size  # noqa: E402

PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="


def script(platform):
    return runpy.run_path(str(SCRIPTS / "ci" / f"ci-{platform}-desktop.py"))


class Fixture:
    def __init__(self):
        self.row = {"pid": 42, "title": "ci", "window_id": 12, "bounds": [60, 20, 61, 21]}
        self.process = Mock(pid=42)
        self.process.poll.return_value = None
        self.window = OwnedWindow(self, self.process, "ci")
        self.value = ""
        self.lines = []
        self.inputs = []
        self.capture = {}
        self.button = {}
        self.window.bind(1)

    def call_tool(self, name, args):
        if args["pid"] != 42:
            raise AssertionError("unexpected PID")
        if name == "list_windows":
            return {"windows": [dict(self.row, pid=50), self.row]}
        if args["window_id"] != 12:
            raise AssertionError("unexpected window")
        if name == "get_window_state":
            state = {"elements": [
                {"role": "Edit", "element_token": "input", "value": self.value},
                {"role": "Button", "element_token": "button", "label": "Confirm", "frame": self.row["bounds"]},
            ]}
            if args.get("include_screenshot"):
                state.update(_image_base64=PNG, screenshot_width=1, screenshot_height=1)
                state.update(self.capture)
                state["elements"][1].update(self.button)
            return state
        self.inputs.append((name, args))
        if name == "click":
            number = sum(tool == "click" for tool, _ in self.inputs)
            self.value = f"click-{number}"
            self.lines.append(f"clicked:{number}")
        else:
            self.value = args.get("value") or args["text"]
            self.lines.append("text:" + self.value)
        return {"ok": True}


class DriverChecks(unittest.TestCase):
    def test_direct_driver_selects_the_embedded_registry_and_requires_the_pin(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            directory = root / "bin/cua-driver"
            directory.mkdir(parents=True)
            client_path = root / "scripts/driver/cua_client.py"
            stamp = directory / "VERSION"
            for platform, name in (("linux", "cua-driver"), ("win32", "cua-driver.exe")):
                with self.subTest(platform=platform), patch.object(sys, "platform", platform), \
                        patch.object(cua_client, "__file__", str(client_path)):
                    binary = directory / name
                    binary.touch(mode=0o700)
                    stamp.write_text("0.57.0\n", encoding="ascii")
                    with self.assertRaises(CuaDriverError):
                        cua_client.driver_command()
                    stamp.write_text(cua_client.DRIVER_VERSION + "\n", encoding="ascii")
                    self.assertEqual(cua_client.driver_command(), [str(binary), "mcp", "--embedded", "--direct"])
                    binary.unlink()
                    with self.assertRaises(CuaDriverError):
                        cua_client.driver_command()

    def test_windows_actions_use_fresh_tokens_and_window_local_png_pixels(self):
        fixture = Fixture()
        with contextlib.redirect_stdout(io.StringIO()):
            script("windows")["exercise_form"](fixture.window, fixture.lines)
        typed, semantic, button, point = fixture.inputs
        self.assertEqual(typed[1]["element_token"], "input")
        self.assertEqual(semantic[0], "set_value")
        self.assertNotIn("delivery_mode", semantic[1])
        self.assertEqual(button[1]["element_token"], "button")
        self.assertEqual((point[1]["x"], point[1]["y"]), (0, 0))

    @staticmethod
    def inset_fixture():
        fixture = Fixture()
        fixture.row["bounds"] = [-4, 20, -1, 23]
        fixture.capture["window_bounds"] = {"x": -4, "y": 20, "w": 3, "h": 3}
        fixture.button.update(frame=[-3, 21, -2, 22], screenshot_frame={"x": 0, "y": 0, "w": 1, "h": 1})
        return fixture

    def test_windows_inset_translates_the_png_origin_once(self):
        fixture = self.inset_fixture()
        with patch("driver.window.sys", SimpleNamespace(platform="win32")), contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(fixture.window.observe(capture=True)["capture"], (-3, 21, 1, 1))
            script("windows")["exercise_form"](fixture.window, fixture.lines)
        self.assertEqual(len(fixture.inputs), 4)
        point = fixture.inputs[-1][1]
        self.assertEqual((point["x"], point["y"]), (0, 0))

    def test_ambiguous_inset_blocks_input(self):
        exercise = script("windows")["exercise_form"]
        for platform, bounds, metadata, button in (
            ("linux", [-4, 20, -1, 23], {}, {}),
            ("win32", [-4, 20, -1, 21], {"window_bounds": [-4, 20, -1, 21]}, {}),
            ("win32", [-4, 20, 0, 24], {"window_bounds": [-4, 20, 0, 24]}, {}),
            ("win32", [-4, 20, -1, 23], {"window_bounds": [-3, 20, 0, 23]}, {}),
            ("win32", [-4, 20, -1, 23], {"screenshot_width": None}, {}),
            ("win32", [-4, 20, -1, 23], {}, {"screenshot_frame": None}),
            ("win32", [-4, 20, -1, 23], {}, {"screenshot_frame": [1, 1, 2, 2]}),
        ):
            with self.subTest(platform=platform, bounds=bounds, metadata=metadata, button=button):
                fixture = self.inset_fixture()
                fixture.row["bounds"] = bounds
                fixture.capture.update(metadata)
                fixture.button.update(button)
                with patch("driver.window.sys", SimpleNamespace(platform=platform)):
                    with self.assertRaises((CuaDriverError, SystemExit)):
                        exercise(fixture.window, fixture.lines)
                self.assertFalse(fixture.inputs)

    def test_absent_replaced_or_exited_windows_receive_no_input(self):
        for change in ({"pid": 17}, {"title": "another"}, {"window_id": 19}, {}):
            fixture = Fixture()
            fixture.row.update(change)
            if not change:
                fixture.process.poll.return_value = 0
            with self.assertRaises(CuaDriverError):
                fixture.window.action("click", {"x": 0, "y": 0})
            self.assertFalse(fixture.inputs)

    def test_linux_observation_requires_a_bound_accessibility_view(self):
        fixture = Fixture()
        self.assertIs(script("linux")["OwnedWindow"], OwnedWindow)
        self.assertEqual(len(fixture.window.observe()["elements"]), 2)
        fixture.call_tool = Mock(side_effect=[{"windows": [fixture.row]}, {"elements": [], "pid": 99}])
        with self.assertRaises(CuaDriverError):
            fixture.window.observe()

    def test_bad_images_never_authorize_a_point(self):
        for data in ({"_image_base64": "YWJj"}, {"screenshot_frame_valid": False}, {"screenshot_width": 2}):
            with self.assertRaises(CuaDriverError):
                png_size({"_image_base64": PNG, **data})

    def test_indeterminate_input_is_not_replayed(self):
        fixture = Fixture()
        fixture.call_tool = Mock(side_effect=[{"windows": [fixture.row]}, CuaToolError("lost response")])
        with self.assertRaises(CuaDriverError):
            fixture.window.action("click", {"element_token": "button"})
        self.assertEqual(fixture.call_tool.call_count, 2)

    def test_environment_and_mcp_pin(self):
        env = cua_client.cua_driver_env({"TMP": "dir", "API_SECRET": "private", "VARIANT1_CUA_TELEMETRY": "1"})
        self.assertEqual(env, {"TMP": "dir", "DO_NOT_TRACK": "1", "CUA_DRIVER_RS_TELEMETRY_ENABLED": "0"})
        for version, tools in (("wrong", ["list_windows"]), (cua_client.DRIVER_VERSION, [])):
            with patch.object(cua_client, "CuaDriverClient") as cls:
                cls.return_value.server_info = {"version": version}
                cls.return_value.list_tools.return_value = tools
                with self.assertRaises(CuaDriverError), cua_client.connect(["driver"], ("list_windows",)):
                    self.fail("invalid driver accepted")
                cls.return_value.close.assert_called_once()

    def test_macos_signed_private_launch_stops_only_its_own_socket(self):
        signed = "Identifier=com.trycua.driver\nTeamIdentifier=4YEC26S9KF"
        success = SimpleNamespace(returncode=0, stderr=signed)
        rejected = SimpleNamespace(returncode=0, stderr=signed.replace("4YEC26S9KF", "other"))
        with self.assertRaises(CuaDriverError):
            cua_macos.verify_app_signature("fixture", run=Mock(return_value=rejected))
        runner = Mock(side_effect=[success] * 5 + [SimpleNamespace(returncode=1)])
        daemon = cua_macos.MacDriverDaemon("driver", run=runner, env=cua_client.cua_driver_env({}), socket_dir="ci")
        daemon.app = "CuaDriver.app"
        daemon.start()
        self.assertIn("--no-permissions-gate", daemon.launch_command())
        self.assertIn(daemon.socket_path, daemon.proxy_command())
        daemon.stop()
        self.assertEqual(runner.call_args_list[-2].args[0], ["driver", "stop", "--socket", daemon.socket_path])
        self.assertIn("check_permissions", script("macos")["REQUIRED_TOOLS"])

    def test_macos_permission_check_is_read_only_and_always_stops(self):
        main = script("macos")["main"]
        daemon = Mock()
        client = Mock(server_info={"version": "fixture"})
        client.call_tool.return_value = {"accessibility": True}
        with patch.dict(main.__globals__, driver_command=lambda: ["driver"], MacDriverDaemon=lambda *a, **k: daemon,
                        connect=lambda *a: contextlib.nullcontext(client)):
            with self.assertRaises(SystemExit):
                main()
        client.call_tool.assert_called_once_with("check_permissions", {"prompt": False})
        daemon.stop.assert_called_once()


if __name__ == "__main__":
    unittest.main()
