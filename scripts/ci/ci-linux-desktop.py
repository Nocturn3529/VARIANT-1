"""Check the pinned Linux X11 driver's catalog and accessibility view under Xvfb."""

from __future__ import annotations

from pathlib import Path
import subprocess
import sys
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from driver.cua_client import connect, driver_command  # noqa: E402
from driver.window import OwnedWindow  # noqa: E402


def main() -> None:
    title = "variant1-cua-smoke-" + uuid.uuid4().hex
    with connect(driver_command(), ("list_windows", "get_window_state")) as client:
        with subprocess.Popen(
            ["xterm", "-T", title, "-geometry", "80x24+20+20", "-e", "sleep", "60"],
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
        ) as process:
            try:
                window = OwnedWindow(client, process, title)
                window.bind(timeout=20)
                state = window.observe()
                print("linux_desktop_ok", process.pid, window.window_id, len(state["elements"]))
            finally:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()


if __name__ == "__main__":
    main()
