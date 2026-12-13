from __future__ import annotations

import os
import sys

from kernel_runtime import worker_main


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
