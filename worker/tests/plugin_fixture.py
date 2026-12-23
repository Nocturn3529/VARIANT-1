"""Executable example for a disposable native extension test."""

import json
from pathlib import Path


def _executable_package(root: Path) -> Path:
    (root / "python").mkdir(parents=True)
    (root / "schemas").mkdir()
    (root / "schemas" / "input.json").write_text(
        json.dumps({"type": "object"}), encoding="utf-8"
    )
    (root / "python" / "plugin_impl.py").write_text(
        """
import asyncio
import os
import subprocess
import sys
from pathlib import Path

def publish_marker(arguments, state):
    marker = Path(arguments["marker"])
    pending = marker.with_name(marker.name + ".pending")
    pending.write_text(state)
    pending.replace(marker)

def echo(arguments, context):
    print("plugin diagnostic on stdout")
    return {"echo": arguments, "chat_id": context.get("chat_id", "")}

def fd_noise(arguments, context):
    # Direct writes/reads to public fds must not reach host JSONL framing.
    os.write(1, b'not a JSONL protocol frame\\n')
    consumed = os.read(0, 1)
    return {"consumed": consumed.decode("utf-8"), "ok": True}

async def async_echo(arguments, context):
    await asyncio.sleep(0.01)
    return {"async": arguments.get("value"), "scope": context.get("work_scope", {})}

async def wait_after_write(arguments, context):
    publish_marker(arguments, "started")
    await asyncio.sleep(60)
    return {"finished": True}

async def wait_read(arguments, context):
    publish_marker(arguments, "started")
    await asyncio.sleep(60)
    return {"finished": True}

async def cancellation_observed_read(arguments, context):
    publish_marker(arguments, "started")
    try:
        await asyncio.sleep(60)
    except asyncio.CancelledError:
        publish_marker(arguments, "cancelled")
        raise

async def delayed_read(arguments, context):
    publish_marker(arguments, "started")
    await asyncio.sleep(float(arguments.get("delay", 0.2)))
    publish_marker(arguments, "finished")
    return {"finished": True}

async def spawn_descendant(arguments, context):
    child = (
        "import time; from pathlib import Path; time.sleep(1); "
        f"Path({arguments['descendant']!r}).write_text('survived')"
    )
    subprocess.Popen([sys.executable, "-c", child])
    publish_marker(arguments, "started")
    await asyncio.sleep(60)
    return {"finished": True}

def counted_write(arguments, context):
    path = Path(arguments["marker"])
    count = int(path.read_text()) + 1 if path.exists() else 1
    path.write_text(str(count))
    return {"count": count}

def crash_once_read(arguments, context):
    path = Path(arguments["marker"])
    if not path.exists():
        path.write_text("crashed")
        os._exit(91)
    return {"recovered": True}

def crash_after_write(arguments, context):
    path = Path(arguments["marker"])
    prior = path.read_text() if path.exists() else ""
    path.write_text(prior + "x")
    os._exit(92)
""".strip(),
        encoding="utf-8",
    )
    capabilities = [
        ("demo.echo", "echo", "read"),
        ("demo.fd-noise", "fd_noise", "read"),
        ("demo.async", "async_echo", "read"),
        ("demo.counted", "counted_write", "write"),
        ("demo.wait", "wait_after_write", "write"),
        ("demo.wait-read", "wait_read", "read"),
        ("demo.cancel-observed", "cancellation_observed_read", "read"),
        ("demo.delayed-read", "delayed_read", "read"),
        ("demo.descendant", "spawn_descendant", "write"),
        ("demo.crash-read", "crash_once_read", "read"),
        ("demo.crash-write", "crash_after_write", "write"),
    ]
    manifest = {
        "schema_version": 2,
        "id": "com.example.executable",
        "name": "Executable test plugin",
        "version": "1.0.0",
        "compatibility": {},
        "entrypoints": {
            "python": {"module": "plugin_impl", "environment": "isolated"}
        },
        "contributes": {
            "capabilities": [
                {
                    "id": identifier,
                    "handler": f"plugin_impl:{handler}",
                    "input_schema": "schemas/input.json",
                    "effect_class": effect,
                    "parallel_safe": effect == "read",
                }
                for identifier, handler, effect in capabilities
            ]
        },
    }
    (root / "variant1.plugin.json").write_text(json.dumps(manifest), encoding="utf-8")
    return root
