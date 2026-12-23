"""CI LaunchServices smoke test for a signed CuaDriver bundle on a dedicated socket."""

from __future__ import annotations

import os
import subprocess
import tempfile
import time
import uuid
from typing import Any, Callable, Mapping

from .cua_client import CuaDriverError


BUNDLE_ID = "com.trycua.driver"
TEAM_IDS = ("4YEC26S9KF", "YCK386LBJ7")
_START_TIMEOUT_S = 15.0
_DAEMON_ENV_KEYS = ("CUA_DRIVER_RS_TELEMETRY_ENABLED", "DO_NOT_TRACK")
Run = Callable[..., Any]


def app_bundle_for(binary: str) -> str | None:
    """The CuaDriver.app that carries ``binary``, judged from its real path only."""

    head, marker, _ = os.path.realpath(binary).partition(os.path.join(".app", "Contents", "MacOS", ""))
    if not marker:
        return None
    app = head + ".app"
    executable = os.path.join(app, "Contents", "MacOS", "cua-driver")
    return app if os.path.isfile(executable) and os.access(executable, os.X_OK) else None


def verify_app_signature(app_path: str, *, run: Run = subprocess.run) -> None:
    """Refuse to launch anything but trycua's intact, signed CuaDriver.app."""

    codesign = "/usr/bin/codesign"
    try:
        intact = run([codesign, "--verify", "--strict", app_path],
                     capture_output=True, text=True, timeout=30)
        shown = run([codesign, "-dv", app_path], capture_output=True, text=True, timeout=15)
    except (OSError, subprocess.SubprocessError) as exc:
        raise CuaDriverError(f"could not verify CuaDriver.app's signature: {exc}") from exc
    if intact.returncode != 0 or shown.returncode != 0:
        detail = ((intact.stderr or "") + (shown.stderr or "")).strip()[:300]
        raise CuaDriverError(
            f"CuaDriver.app's signature is missing or broken ({detail}); "
            "repair or reinstall VARIANT-1"
        )
    fields: dict[str, str] = {}
    for line in (shown.stderr or "").splitlines():
        key, sep, value = line.partition("=")
        if sep and key.strip() not in fields:
            fields[key.strip()] = value.strip()
    identifier, team = fields.get("Identifier", ""), fields.get("TeamIdentifier", "")
    if identifier != BUNDLE_ID or team not in TEAM_IDS:
        raise CuaDriverError(
            f"CuaDriver.app is signed as {identifier or '?'} by team {team or '?'}, "
            f"not trycua's {BUNDLE_ID}; repair or reinstall VARIANT-1"
        )


class MacDriverDaemon:
    """One LaunchServices-started CuaDriver.app daemon on a private socket."""

    def __init__(
        self,
        binary: str,
        *,
        env: Mapping[str, str],
        run: Run = subprocess.run,
        sleep: Callable[[float], None] = time.sleep,
        clock: Callable[[], float] = time.monotonic,
        socket_dir: str | None = None,
    ) -> None:
        self.binary = binary
        self.app = app_bundle_for(binary)
        self.env = dict(env)
        token = uuid.uuid4().hex[:12]
        self.socket_path = os.path.join(socket_dir or tempfile.gettempdir(), f"v1cua-{token}.sock")
        self._run = run
        self._sleep = sleep
        self._clock = clock
        self._launched = False
        self._stop_requested = False

    def serve_arguments(self) -> list[str]:
        return ["serve", "--embedded", "--socket", self.socket_path, "--no-permissions-gate", "--no-overlay"]

    def launch_command(self) -> list[str]:
        env_flags: list[str] = []
        for key in _DAEMON_ENV_KEYS:
            if key in self.env:
                env_flags += ["--env", f"{key}={self.env[key]}"]
        return ["/usr/bin/open", "-n", "-g", *env_flags, "-a", str(self.app),
                "--args", *self.serve_arguments()]

    def proxy_command(self) -> list[str]:
        return [self.binary, "mcp", "--embedded", "--socket", self.socket_path]

    def launch(self) -> None:
        if not self.app:
            raise CuaDriverError("macOS desktop control needs CuaDriver.app; repair or reinstall VARIANT-1")
        verify_app_signature(self.app, run=self._run)
        try:
            opened = self._run(self.launch_command(), capture_output=True, text=True,
                               timeout=30, env=self.env)
        except (OSError, subprocess.SubprocessError) as exc:
            raise CuaDriverError(f"could not start CuaDriver.app: {exc}") from exc
        if opened.returncode != 0:
            raise CuaDriverError(
                f"could not start CuaDriver.app: {(opened.stderr or '').strip()[:300] or opened.returncode}"
            )
        self._launched = True

    def wait_listening(self, timeout_s: float) -> bool:
        deadline = self._clock() + timeout_s
        while True:
            if self._stop_requested:
                return False
            if self.listening():
                return True
            if self._clock() >= deadline:
                return False
            self._sleep(0.2)

    def start(self) -> None:
        self.launch()
        if not self.wait_listening(_START_TIMEOUT_S):
            self.stop()
            raise CuaDriverError("CuaDriver.app did not start its desktop service in time")

    def listening(self) -> bool:
        try:
            probe = self._run([self.binary, "status", "--socket", self.socket_path],
                              capture_output=True, text=True, timeout=3, env=self.env)
        except (OSError, subprocess.SubprocessError):
            return False
        return probe.returncode == 0

    def stop(self) -> None:
        if not self._launched:
            return
        self._stop_requested = True
        self._run([self.binary, "stop", "--socket", self.socket_path],
                  capture_output=True, timeout=5, env=self.env)
        deadline = self._clock() + 5
        while self.listening():
            if self._clock() >= deadline:
                raise CuaDriverError("the private CI daemon still listens after stop")
            self._sleep(0.1)
        self._launched = False
