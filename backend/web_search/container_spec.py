from __future__ import annotations

import json
import os
from pathlib import Path
import re
import stat
import sys

from .container_record import SearxngError


_SETTINGS = "Check the private SearXNG settings directory."
_MISMATCH = "The recorded SearXNG container does not match the configured image, mount or endpoint."
_IMAGE = "Install the configured SearXNG image locally before starting."


def _folder(directory: Path, create: bool) -> Path:
    path = Path(os.path.abspath(directory))
    if sys.platform == "darwin" and path.parts[1:2] in (("tmp",), ("var",), ("etc",)):
        path = Path("/private", *path.parts[1:])
    if any(c in ',"' or not c.isprintable() for c in str(path)):
        raise SearxngError(_SETTINGS)
    cursor = Path(path.anchor)
    for part in path.parts[1:]:
        if os.name == "nt" and (":" in part or part.endswith((" ", "."))):
            raise SearxngError(_SETTINGS)
        cursor /= part
        try:
            entry = cursor.lstat()
        except FileNotFoundError:
            if not create:
                raise
            cursor.mkdir(mode=0o700, exist_ok=True)
            entry = cursor.lstat()
        if not stat.S_ISDIR(entry.st_mode) or getattr(entry, "st_file_attributes", 0) & 0x400:
            raise SearxngError(_SETTINGS)
    return cursor


def settings(config_dir: str, make_body=None) -> str:
    try:
        directory = _folder(Path(config_dir) / "searxng", make_body is not None)
        path = directory / "settings.yml"
        try:
            entry = path.lstat()
        except FileNotFoundError:
            if make_body is None:
                raise SearxngError(_SETTINGS) from None
            body = make_body()
            parent = None
            try:
                name = path
                if os.name != "nt":
                    parent = os.open(directory, os.O_RDONLY | os.O_NOFOLLOW | os.O_DIRECTORY)
                    name = path.name
                flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
                with os.fdopen(os.open(name, flags, 0o600, dir_fd=parent), "wb") as stream:
                    stream.write(body.encode("utf-8"))
            finally:
                if parent is not None:
                    os.close(parent)
            entry = path.lstat()
        if (not stat.S_ISREG(entry.st_mode) or entry.st_nlink != 1
                or getattr(entry, "st_file_attributes", 0) & 0x400):
            raise SearxngError(_SETTINGS)
        return str(directory)
    except OSError as exc:
        raise SearxngError(_SETTINGS) from exc


def _digest(value: str) -> str:
    if not isinstance(value, str) or not re.fullmatch(r"(?:sha256:)?[0-9a-f]{64}", value):
        raise ValueError
    return value.removeprefix("sha256:")


async def installed_image(manager, runtime: str) -> str:
    image = manager.docker_image
    if (not re.fullmatch(r"[a-z0-9][a-zA-Z0-9_.:/@-]{0,383}", image)
            or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", manager.container_name)):
        raise SearxngError(_IMAGE)
    code, data, _ = await manager._run_cli(["image", "inspect", "--", image], runtime=runtime, timeout=8)
    if code:
        raise SearxngError(_IMAGE)
    try:
        item, = json.loads(data)
        value = item.get("Id") or item["ID"]
        if item.get("ID", value) != value or item.get("Id", value) != value:
            raise ValueError
        return "sha256:" + _digest(value)
    except (KeyError, ValueError, AttributeError, TypeError) as exc:
        raise SearxngError(_IMAGE) from exc


def validate(manager, info: dict, image: str) -> None:
    try:
        host = info["host"]
        if (info["name"] != manager.container_name or _digest(info["image"]) != _digest(image)
                or host["Privileged"] is not False or not isinstance(host["NetworkMode"], str)
                or host["NetworkMode"].lower() == "host"
                or host["PortBindings"] != {"8080/tcp": [{
                    "HostIp": "::1" if manager.host == "::1" else "127.0.0.1",
                    "HostPort": str(manager.port),
                }]}):
            raise ValueError
        source = None
        for mount in info["mounts"]:
            if mount["Type"] == "volume" and mount["Destination"] == "/var/cache/searxng":
                continue
            if source is not None or mount["Type"] != "bind" or mount["Destination"] != "/etc/searxng":
                raise ValueError
            source = mount["Source"]
        if not isinstance(source, str) or os.path.normcase(source) != os.path.normcase(settings(manager.config_dir)):
            raise ValueError
    except (KeyError, ValueError, TypeError) as exc:
        raise SearxngError(_MISMATCH) from exc
