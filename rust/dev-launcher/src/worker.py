import sys
from pathlib import Path


def check():
    if not sys.flags.isolated or not sys.dont_write_bytecode or sys.implementation.name != "cpython":
        raise RuntimeError
    worker_root = Path(sys.argv[1]).resolve(strict=True)
    if not Path(sys.prefix).samefile(worker_root / ".venv"):
        raise RuntimeError
    sys.path.insert(0, str(worker_root))
    from kernel_runtime.native_worker import _offline
    sys.addaudithook(_offline)
    from kernel_runtime import mutation_worker, repl_worker, runtime_profile, worker_main
    for role in (mutation_worker, repl_worker, worker_main):
        if not callable(role.main) or not Path(role.__file__).resolve().is_relative_to(worker_root):
            raise RuntimeError
    core = runtime_profile.runtime_profile(runtime_profile.CORE_RUNTIME_PROFILE)
    data = runtime_profile.runtime_profile(runtime_profile.DATA_RUNTIME_PROFILE)
    for profile in (core, data):
        runtime_profile.validate_profile_document(profile.to_dict())
    import psutil
    if (psutil.__version__ != core.packages["psutil"]
            or not Path(psutil.__file__).resolve().is_relative_to(Path(sys.prefix).resolve())):
        raise RuntimeError
    if sys.argv[2:] == ["--check"]:
        from importlib import import_module

        for package, version in sorted(data.packages.items()):
            if getattr(import_module(package), "__version__", None) != version:
                raise RuntimeError
    print(repl_worker.REPL_PROTOCOL_SCHEMA)


if __name__ == "__main__":
    try:
        check()
    except Exception:
        sys.exit(1)
