"""Check the signed macOS CI driver and its private MCP proxy without prompting for grants."""

from __future__ import annotations

from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from driver.cua_client import connect, cua_driver_env, driver_command  # noqa: E402
from driver.cua_macos import MacDriverDaemon  # noqa: E402

REQUIRED_TOOLS = ("list_windows", "get_window_state", "click", "check_permissions",
                  "start_session", "end_session")


def main() -> None:
    daemon = MacDriverDaemon(driver_command()[0], env=cua_driver_env())
    try:
        daemon.start()
        with connect(daemon.proxy_command(), REQUIRED_TOOLS) as client:
            permissions = client.call_tool("check_permissions", {"prompt": False})
            status = {key: permissions.get(key) for key in ("accessibility", "screen_recording")}
            if not all(isinstance(value, bool) for value in status.values()):
                raise SystemExit("check_permissions did not return its two booleans")
            version = client.server_info["version"]
    finally:
        daemon.stop()
    print("macos_desktop_ok", version, status)


if __name__ == "__main__":
    main()
