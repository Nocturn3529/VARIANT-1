import hashlib
import sys
from pathlib import Path
from tempfile import NamedTemporaryFile


_MODULE = "matplotlib.font_manager"
_SOURCE_SHA256 = "c74b56aa853001b159c521a0524bf63c334d45788ce754ccedde788adfc1904c"
_PROBE = b'subprocess.check_output(["system_profiler", "-xml", "SPFontsDataType"])'
_FALLBACK = b"except (OSError, subprocess.CalledProcessError, plistlib.InvalidFileException):"


def worker_modules(modules, workpath, *, platform=sys.platform):
    if platform != "darwin":
        return modules
    entries = list(modules)
    indices = [i for i, entry in enumerate(entries) if entry[0] == _MODULE]
    if len(indices) != 1:
        raise RuntimeError("The macOS worker requires exactly one matplotlib.font_manager module")
    index = indices[0]
    name, source, kind = entries[index]
    if not source or Path(source).name != "font_manager.py" or kind != "PYMODULE":
        raise RuntimeError("Expected the Matplotlib 3.11.1 font_manager.py source in the worker archive")
    data = Path(source).read_bytes()
    if (hashlib.sha256(data).hexdigest() != _SOURCE_SHA256
            or data.count(_PROBE) != 1 or data.count(_FALLBACK) != 1):
        raise RuntimeError("Matplotlib 3.11.1 font_manager.py changed. Review the macOS font probe before freezing.")
    data = data.replace(_PROBE, _PROBE[:-1] + b", timeout=2)")
    data = data.replace(_FALLBACK, _FALLBACK[:-2] + b", subprocess.TimeoutExpired):")
    target = Path(workpath) / "worker_font_manager.py"
    with NamedTemporaryFile(dir=workpath, delete=False) as stage:
        stage.write(data)
    Path(stage.name).replace(target)
    entries[index] = name, str(target), kind
    return entries
