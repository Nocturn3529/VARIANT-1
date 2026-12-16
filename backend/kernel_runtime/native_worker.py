from __future__ import annotations

import os
import sys

from kernel_runtime import worker_main


def _offline(event, args):
    if event in {
        "socket.connect", "socket.bind", "socket.getaddrinfo", "socket.gethostbyname",
        "socket.gethostbyaddr", "socket.sendto", "socket.sendmsg", "subprocess.Popen",
        "os.system", "os.fork", "os.exec", "os.posix_spawn", "os.spawn", "os.startfile",
    }:
        raise PermissionError("Worker readiness is offline")


def _readiness() -> int:
    import importlib
    import importlib.metadata
    import json
    from pathlib import Path

    phase = "identity"
    try:
        if (not getattr(sys, "frozen", False) or sys.implementation.name != "cpython"
                or sys.version_info[:3] != (3, 13, 15)):
            raise RuntimeError
        root = Path(sys._MEIPASS).resolve(strict=True)
        executable = Path(sys.executable).resolve(strict=True)
        name = "variant1-worker.exe" if sys.platform == "win32" else "variant1-worker"
        if (root.name != "_internal" or root.parent / name != executable
                or Path(sys.argv[0]).resolve(strict=True) != executable
                or Path(sys.prefix).resolve(strict=True) != root):
            raise RuntimeError
        sys.addaudithook(_offline)

        def bundled(module):
            imported = importlib.import_module(module)
            if not Path(imported.__file__).resolve().is_relative_to(root):
                raise RuntimeError
            return imported

        phase = "profiles"
        profiles = bundled("kernel_runtime.runtime_profile")
        protocol = bundled("kernel_runtime.repl_protocol").REPL_PROTOCOL_SCHEMA
        names = [profiles.CORE_RUNTIME_PROFILE, profiles.DATA_RUNTIME_PROFILE]
        installed = {}
        for profile in names:
            state = profiles.installed_profile_state(profiles.runtime_profile(profile))
            if not state["compatible"]:
                raise RuntimeError
            installed.update(state["installed"])

        phase = "dependencies"
        for package in (*installed, "pip", "edge-tts"):
            dist = importlib.metadata.distribution(package)
            if not Path(dist.locate_file("")).resolve(strict=True).is_relative_to(root):
                raise RuntimeError
            module = bundled(package.replace("-", "_"))
            if module.__version__ != dist.version:
                raise RuntimeError
            installed[package] = dist.version
        phase = "data"
        for module in ("matplotlib.backends.backend_agg", "plotly.express", "plotly.graph_objects", "safetensors.numpy"):
            bundled(module)

        phase = "roles"
        entrypoints = {
            "repl": bundled("kernel_runtime.repl_worker").main,
            "mutation": bundled("kernel_runtime.mutation_worker").main,
            "extension": bundled("worker_entry").main,
            "install": bundled("pip._internal.cli.main").main,
            "speech": bundled("kernel_runtime.speech_worker").main,
        }
        install = bundled("pip._internal.commands.install").InstallCommand
        install_wheel = bundled("pip._internal.operations.install.wheel").install_wheel
        edge = bundled("edge_tts").Communicate
        if not all(map(callable, (*entrypoints.values(), install, install.run, install_wheel, edge, edge.stream))):
            raise RuntimeError
        report = {
            "python": ".".join(map(str, sys.version_info[:3])),
            "protocol": protocol, "profiles": names, "packages": installed, "roles": list(entrypoints),
        }
        print(json.dumps(report, sort_keys=True, separators=(",", ":")))
        return 0
    except Exception:
        print("failed " + phase)
        return 1


def main() -> int:
    args = sys.argv[1:]
    if not args:
        cache = os.environ.pop("VARIANT1_KERNEL_MATPLOTLIB_DIR", "")
        if cache:
            os.environ["MPLCONFIGDIR"] = cache
    if not args or args == ["--mutation-worker"]:
        return worker_main.main(args)
    if args == ["--python-version"]:
        print(".".join(map(str, sys.version_info[:3])))
        return 0
    worker_main._wait_for_parent_gate()
    worker_main._force_utf8_standard_streams()
    for key in ("VARIANT1_KERNEL_GATE_FILE", "VARIANT1_KERNEL_GATE_TOKEN", "VARIANT1_KERNEL_GATE_TIMEOUT_S"):
        os.environ.pop(key, None)
    if args == ["--worker-readiness"]:
        return _readiness()
    if args == ["--speech-worker"]:
        from kernel_runtime.speech_worker import main as speech

        return speech()
    if len(args) == 3 and args[0:2] == ["--extension-worker", "--config"]:
        import worker_entry

        return worker_entry.main(args[1:])
    if args[:2] == ["--extension-install", "install"]:
        from pip._internal.cli.main import main as install

        return install(args[1:])
    raise SystemExit("Unknown VARIANT-1 worker role")


if __name__ == "__main__":
    raise SystemExit(main())
