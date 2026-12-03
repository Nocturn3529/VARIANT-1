"""Explicit shell profile resolution for local, WSL, and SSH terminals."""

from __future__ import annotations

from dataclasses import dataclass
import os
from pathlib import Path
import shutil
import sys
from typing import Mapping, Sequence

from .models import ExecutionValidationError


def _git_bash_executable() -> str | None:
    roots = [
        Path(directory) / "Git"
        for key in ("ProgramW6432", "ProgramFiles", "ProgramFiles(x86)")
        if (directory := os.environ.get(key))
    ]
    if local := os.environ.get("LOCALAPPDATA"):
        roots.append(Path(local) / "Programs" / "Git")
    if git := shutil.which("git.exe"):
        git_directory = Path(os.path.realpath(git)).parent
        root = git_directory.parent
        roots.append(root.parent if root.name.casefold() in {"mingw32", "mingw64", "usr"} else root)
    for root in roots:
        for bin_directory in (root / "bin", root / "usr" / "bin"):
            candidate = bin_directory / "bash.exe"
            if candidate.is_file():
                return str(candidate)

    if bash := shutil.which("bash.exe"):
        candidate = Path(os.path.realpath(bash))
        if candidate.parent.name.casefold() == "bin":
            root = candidate.parent.parent
            if root.name.casefold() == "usr":
                root = root.parent
            if (root / "cmd" / "git.exe").is_file():
                return str(candidate)
    return None


@dataclass(frozen=True, slots=True)
class ResolvedProfile:
    name: str
    host_kind: str
    argv: tuple[str, ...]
    environment: dict[str, str]


class ExecutionProfileRegistry:
    """Host-local resolver; it performs no implicit workspace rebinding."""

    def __init__(self, profiles: Mapping[str, Sequence[str]] | None = None) -> None:
        self._custom = {
            str(name).strip().lower(): tuple(str(item) for item in argv)
            for name, argv in dict(profiles or {}).items()
        }

    def names(self) -> tuple[str, ...]:
        if os.name != "nt":
            choices = [shell for shell in ("sh", "bash", "zsh", "fish", "ksh", "tcsh", "pwsh")
                       if shutil.which(shell)]
            login = self._login_shell()
            if login:
                choices.append(os.path.basename(login))
            if shutil.which("ssh"):
                choices.append("ssh:<host>")
            return tuple(dict.fromkeys([*choices, *self._custom]))
        return (
            "powershell", "pwsh", "cmd", "git-bash", "wsl:<distribution>",
            "ssh:<host>", "sh", "bash",
        )

    @staticmethod
    def _login_shell():
        shell = os.environ.get("SHELL", "")
        if os.path.isabs(shell) and os.path.isfile(shell) and os.access(shell, os.X_OK):
            return shell
        return ""

    def resolve(
        self,
        profile: str,
        *,
        argv: Sequence[str] | None = None,
        environment: Mapping[str, str] | None = None,
    ) -> ResolvedProfile:
        requested = str(profile or "").strip()
        name = requested.lower()
        if argv is not None:
            command = tuple(str(item) for item in argv)
            if not command or any(not item or "\x00" in item for item in command):
                raise ExecutionValidationError("custom terminal argv is invalid")
            return ResolvedProfile(
                name=name or "custom", host_kind="local", argv=command,
                environment={str(key): str(value)
                             for key, value in dict(environment or {}).items()},
            )
        if not name:
            name = "powershell" if os.name == "nt" else "sh"
            if os.name != "nt" and sys.platform == "darwin":
                name = os.path.basename(self._login_shell()) or name
        custom = self._custom.get(name)
        if custom:
            return ResolvedProfile(
                name=name, host_kind="local", argv=custom,
                environment={str(key): str(value)
                             for key, value in dict(environment or {}).items()},
            )
        if name == "powershell":
            if os.name == "nt":
                from .command_environment import windows_system_executable
                executable = windows_system_executable("powershell.exe")
                if not os.path.isfile(executable):
                    executable = None
            else:
                executable = shutil.which("pwsh")
            if not executable:
                raise ExecutionValidationError("PowerShell is not installed")
            command = (executable, "-NoLogo")
            host_kind = "local"
        elif name == "pwsh":
            executable = shutil.which("pwsh.exe" if os.name == "nt" else "pwsh")
            if not executable:
                raise ExecutionValidationError("PowerShell 7 is not installed")
            command = (executable, "-NoLogo")
            host_kind = "local"
        elif name == "cmd":
            executable = shutil.which("cmd.exe")
            if not executable:
                raise ExecutionValidationError("cmd.exe is unavailable")
            command = (executable,)
            host_kind = "local"
        elif name == "git-bash":
            executable = _git_bash_executable()
            if not executable:
                raise ExecutionValidationError("Git Bash is not installed")
            command = (executable, "--login", "-i")
            host_kind = "local"
        elif name.startswith("wsl:") or name == "wsl":
            executable = shutil.which("wsl.exe")
            if not executable:
                raise ExecutionValidationError("WSL is unavailable")
            distribution = requested.partition(":")[2].strip()
            command = (executable, "-d", distribution) if distribution else (executable,)
            name = f"wsl:{distribution}" if distribution else "wsl"
            host_kind = "wsl"
        elif name.startswith("ssh:"):
            executable = shutil.which("ssh.exe") or shutil.which("ssh")
            target = requested.partition(":")[2].strip()
            if not executable:
                raise ExecutionValidationError("SSH client is unavailable")
            if not target or target.startswith("-") or "\x00" in target:
                raise ExecutionValidationError("SSH profile needs a valid host target")
            command = (executable, target)
            name = f"ssh:{target}"
            host_kind = "ssh"
        elif name in {"sh", "bash"} or (os.name != "nt" and (
            name in {"zsh", "fish", "ksh", "tcsh"} or name == os.path.basename(self._login_shell())
        )):
            login = self._login_shell() if os.name != "nt" else ""
            executable = login if login and os.path.basename(login) == name else shutil.which(name)
            if not executable:
                raise ExecutionValidationError(f"{name} is unavailable")
            command = (executable, "-i")
            host_kind = "local"
        else:
            raise ExecutionValidationError(f"unknown execution profile: {profile}")
        return ResolvedProfile(
            name=name, host_kind=host_kind, argv=tuple(command),
            environment={str(key): str(value)
                         for key, value in dict(environment or {}).items()},
        )


__all__ = ["ExecutionProfileRegistry", "ResolvedProfile"]
