"""Verify the pinned Windows CI driver against an owned WinForms text box and button."""

from __future__ import annotations

from pathlib import Path
import subprocess
import sys
import threading
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from driver.cua_client import connect, driver_command  # noqa: E402
from driver.window import OwnedWindow, bounds  # noqa: E402

FORM = r"""
Add-Type -AssemblyName System.Windows.Forms
$f = New-Object System.Windows.Forms.Form
$f.Text = '%s'
$f.Width = 420; $f.Height = 220; $f.StartPosition = 'Manual'; $f.Left = 60; $f.Top = 60
$t = New-Object System.Windows.Forms.TextBox
$t.Name = 'smokeText'; $t.AccessibleName = 'Smoke input'; $t.Left = 20; $t.Top = 20; $t.Width = 300
$t.Add_TextChanged({ [Console]::Out.WriteLine('text:' + $t.Text); [Console]::Out.Flush() })
$b = New-Object System.Windows.Forms.Button
$b.Text = 'Confirm'; $b.Left = 20; $b.Top = 60; $b.Width = 120
$script:clicks = 0
$b.Add_Click({
    $script:clicks++
    $t.Text = 'click-' + $script:clicks
    [Console]::Out.WriteLine('clicked:' + $script:clicks)
    [Console]::Out.Flush()
})
$f.Controls.Add($t); $f.Controls.Add($b)
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 90000; $timer.Add_Tick({ $f.Close() }); $timer.Start()
[void]$f.ShowDialog()
"""


def controls(view: dict) -> tuple[dict, dict]:
    rows = [row for row in view["elements"] if isinstance(row, dict) and row.get("enabled", True)]
    edits = [row for row in rows if str(row.get("role")).lower() == "edit"]
    buttons = [row for row in rows if (row.get("label") or row.get("name")) == "Confirm"]
    if len(edits) != 1 or len(buttons) != 1:
        raise SystemExit("expected one edit field and one Confirm button in the CI form")
    return edits[0], buttons[0]


def token(row: dict) -> str:
    identity = row.get("element_token") or row.get("id")
    if not identity:
        raise SystemExit("the smoke form did not provide an actionable element token")
    return str(identity)


def exercise_form(window: OwnedWindow, lines: list[str]) -> None:
    window.bind(timeout=60)
    controls(window.observe())

    def act(action: str, value: str, event: str, *, point: bool = False) -> str:
        state = window.observe(capture=True)
        edit, button = controls(state)
        x0, y0, width, height = state["capture"]
        left, top, right, bottom = bounds(button.get("frame") or button.get("bounds"))
        local = (left - x0, top - y0, right - x0, bottom - y0)
        if state.get("capture_inset") or "screenshot_frame" in button:
            if bounds(button.get("screenshot_frame")) != local:
                raise SystemExit("Confirm frame does not match the window PNG")
        if action == "type_text":
            args = {"text": value, "element_token": token(edit)}
        elif action == "set_value":
            args = {"value": value, "element_token": token(edit)}
        elif point:
            x, y = (local[0] + local[2]) // 2, (local[1] + local[3]) // 2
            if not 0 <= x < width or not 0 <= y < height:
                raise SystemExit("Confirm frame falls outside the window PNG")
            args = {"x": x, "y": y}
        else:
            args = {"element_token": token(button)}
        delivery = window.action(action, args)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if event in lines:
                observed, _ = controls(window.observe())
                if observed.get("value") == value:
                    return delivery
            time.sleep(0.1)
        raise SystemExit(f"missing form event or UI Automation readback for {action}")

    typed = act("type_text", "variant1", "text:variant1")
    semantic = act("set_value", "by-value", "text:by-value")
    clicked = act("click", "click-1", "clicked:1")
    point = act("click", "click-2", "clicked:2", point=True)
    print("windows_desktop_ok", window.process.pid, window.window_id,
          f"delivery={typed},{semantic},{clicked},{point}")


def main() -> None:
    title = "variant1-cua-smoke-" + uuid.uuid4().hex
    lines: list[str] = []
    required = ("list_windows", "get_window_state", "type_text", "set_value", "click")
    with connect(driver_command(), required) as client:
        with subprocess.Popen(
            ["powershell", "-NoProfile", "-NonInteractive", "-Command", FORM % title],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        ) as form:
            reader = threading.Thread(
                target=lambda: lines.extend(line.strip() for line in form.stdout), daemon=True,
            )
            reader.start()
            try:
                exercise_form(OwnedWindow(client, form, title), lines)
            finally:
                if form.poll() is None:
                    form.terminate()
                    try:
                        form.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        form.kill()
                        form.wait()
                reader.join(timeout=5)


if __name__ == "__main__":
    main()
