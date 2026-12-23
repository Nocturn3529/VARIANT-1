from __future__ import annotations

from contextlib import chdir
from importlib import import_module
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory


def verify() -> None:
    if not sys.flags.isolated or not sys.dont_write_bytecode:
        raise RuntimeError("Run this verification using the backend interpreter with -I -B.")
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "backend"))
    from kernel_runtime.runtime_profile import (
        DATA_RUNTIME_PROFILE,
        runtime_profile,
        validate_profile_document,
    )

    profile = runtime_profile(DATA_RUNTIME_PROFILE)
    print(f"Checking {profile.profile_id} dependency versions", flush=True)
    validate_profile_document(profile.to_dict())
    with TemporaryDirectory(prefix="variant1-data-check-") as work, chdir(work):
        os.environ.update(MPLBACKEND="Agg", MPLCONFIGDIR=work)
        os.environ.pop("MATPLOTLIBRC", None)
        for package, expected in sorted(profile.packages.items()):
            print(f"Checking {package} {expected}", flush=True)
            module = import_module(package)
            if getattr(module, "__version__", None) != expected:
                raise RuntimeError(f"Unexpected loaded version for {package}.")
    print(f"Verified {profile.profile_id} {profile.digest}")


if __name__ == "__main__":
    try:
        verify()
    except Exception:
        sys.exit("Data profile check failed. Reinstall the pinned backend dependencies and retry.")
