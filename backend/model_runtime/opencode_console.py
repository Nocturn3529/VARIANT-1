from __future__ import annotations

import asyncio
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time
from urllib.parse import urlsplit
from uuid import uuid4

import httpx


CONSOLE = "https://opencode.ai/console"
GO_GATEWAY = "https://opencode.ai/inference/go"


class ConsoleError(RuntimeError):
    pass


@dataclass(frozen=True)
class AccessToken:
    value: str = field(repr=False)
    expires_at: int


def inference_base(api_style: str) -> str:
    return GO_GATEWAY + {"openai": "/openai/v1", "anthropic": "/anthropic/v1",
                         "gemini": "/google/v1beta"}[api_style]


async def workspace_models(token: str) -> list[dict]:
    from model_runtime.reasoning_catalog import catalog_reasoning

    headers = {"Authorization": f"Bearer {token}", "User-Agent": "VARIANT-1"}
    async with httpx.AsyncClient(timeout=15, trust_env=False) as client:
        response = await client.get(CONSOLE + "/api/v1/models", headers=headers)
    if response.status_code != 200:
        raise ConsoleError(f"OpenCode could not verify this workspace's Go models (HTTP {response.status_code}).")
    document = response.json()
    provider = document.get("opencode-go") if isinstance(document, dict) else None
    models = provider.get("models") if isinstance(provider, dict) else {}
    if not isinstance(models, dict):
        raise ConsoleError("OpenCode returned an unreadable workspace model list. Please try again.")
    rows = []
    for model_id, model in models.items():
        if not isinstance(model, dict) or model.get("type", "chat") != "chat":
            continue
        output = (model.get("modalities") or {}).get("output")
        tools = (model.get("capabilities") or {}).get("tools") or {}
        if tools.get("supported") is False or (output and ("text" not in output or "audio" in output)):
            continue
        row = {"id": model_id, "context_length": (model.get("limit") or {}).get("context")}
        reasoning = catalog_reasoning((model.get("capabilities") or {}).get("reasoning"))
        if reasoning is not None:
            row["reasoning"] = reasoning
        rows.append(row)
    if not rows:
        raise ConsoleError("OpenCode sign-in succeeded. This workspace has no Go coding models. Choose the workspace with your Go subscription.")
    return rows


class OpenCodeConsole:
    def __init__(self, app_root, data_dir):
        root = Path(app_root)
        package = root / ("opencode-console" if getattr(sys, "frozen", False) else "node_modules/@opencode/console")
        self.script = package / "index.js"
        self.root = Path(data_dir) / "data" / "opencode-console"
        self.tokens: dict[str, AccessToken] = {}

    def directory(self, profile):
        if not isinstance(profile, str) or not re.fullmatch(r"[0-9a-f]{32}", profile):
            raise ConsoleError("Invalid OpenCode Console connection. Sign in again.")
        return self.root / profile

    def cached(self, profile, skew=0):
        token = self.tokens.get(profile)
        return token if token and token.expires_at > time.time() + skew else None

    async def _run(self, profile, command, on_verification=None):
        directory = self.directory(profile)
        runtime = os.environ.get("VARIANT1_NODE_EXECUTABLE") or shutil.which("node")
        if not runtime or not self.script.is_file():
            raise ConsoleError("The bundled OpenCode Console CLI is missing. Restore VARIANT-1's dependencies or reinstall the app.")
        env = {key: os.environ[key] for key in (
            "PATH", "HOME", "USERPROFILE", "SYSTEMROOT", "WINDIR", "TMPDIR", "TMP", "TEMP",
            "LANG", "LC_ALL", "LOCALAPPDATA", "APPDATA", "NODE_EXTRA_CA_CERTS",
        ) if key in os.environ}
        for name in ("DATA", "CACHE", "STATE", "CONFIG"):
            env[f"XDG_{name}_HOME"] = str(directory / name.lower())
        env.update(ELECTRON_RUN_AS_NODE="1", OPENCODE_CONSOLE_SERVER=CONSOLE,
                   OPENCODE_CONSOLE_AUTO_UPDATE="off", OPENCODE_CONSOLE_HARNESS="VARIANT-1")
        args = ["--json"] if command == "token" else []
        proc = await asyncio.create_subprocess_exec(
            runtime, str(self.script), command, *args, env=env, stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        try:
            async with asyncio.timeout(600 if command == "login" else 45):
                if on_verification is not None:
                    async for line in proc.stderr:
                        prompt = re.fullmatch(r"Open (\S+) and confirm the code ([A-Za-z0-9-]+)", line.decode(errors="replace").strip())
                        if prompt:
                            url, code = prompt.groups()
                            address = urlsplit(url)
                            if address.scheme != "https" or address.netloc != "opencode.ai":
                                raise ConsoleError("OpenCode returned an unexpected sign-in address.")
                            await on_verification(url, code)
                            break
                stdout, _ = await proc.communicate()
            if proc.returncode:
                raise ConsoleError("OpenCode Console sign-in did not complete. Reconnect and approve the browser code."
                                   if command == "login" else "OpenCode Console could not access this session. Reconnect to try again.")
            return stdout
        except TimeoutError:
            raise ConsoleError("OpenCode Console timed out. Please try again.") from None
        finally:
            if proc.returncode is None:
                try:
                    proc.kill()
                except ProcessLookupError:
                    pass
                await proc.communicate()

    async def access(self, profile, skew=60):
        token = self.cached(profile, skew)
        if token:
            return token
        result = json.loads(await self._run(profile, "token"))
        value, seconds = result.get("access_token"), result.get("expires_in")
        if not isinstance(value, str) or not value.strip() or type(seconds) is not int or seconds <= 0:
            raise ConsoleError("OpenCode did not return a usable browser session. Sign in again.")
        token = AccessToken(value, int(time.time()) + seconds)
        self.tokens[profile] = token
        return token

    async def remove(self, profile):
        directory = self.directory(profile)
        self.tokens.pop(profile, None)
        if directory.exists():
            try:
                await self._run(profile, "logout")
            except (OSError, ConsoleError):
                pass
            finally:
                shutil.rmtree(directory)

    @asynccontextmanager
    async def sign_in(self, on_verification):
        profile = uuid4().hex
        self.directory(profile).mkdir(parents=True, mode=0o700)
        try:
            await self._run(profile, "login", on_verification)
            token = await self.access(profile)
            rows = await workspace_models(token.value)
            yield profile, rows
        except BaseException:
            try:
                await self.remove(profile)
            except (OSError, ConsoleError):
                pass
            raise
