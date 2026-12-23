from pathlib import Path
from runpy import run_path
import sys

from PyInstaller.utils.hooks import collect_data_files, collect_submodules, copy_metadata

worker_root = Path(SPECPATH).resolve()
publication = run_path(str(worker_root / "worker_bundle.py"))
source = publication["source_identity"](worker_root)
packages = ("psutil", "duckdb", "matplotlib", "numpy", "pandas", "plotly", "pyarrow", "safetensors", "pip")
metadata = [row for package in (*packages, "edge-tts") for row in copy_metadata(package)]
analysis = Analysis(
    ["kernel_runtime/native_worker.py"],
    pathex=[".", "extensions"],
    datas=metadata + collect_data_files("pip"),
    # Windows distlib discovers bundled launcher stubs via a filesystem loader.
    module_collection_mode={"pip._vendor.distlib": "pyc"} if sys.platform == "win32" else {},
    hiddenimports=[
        "kernel_runtime.speech_worker", "edge_tts",
        "worker_entry", "source_manifest", "kernel_runtime.repl_protocol",
        "kernel_runtime.repl_writer", "kernel_runtime.repl_worker", "kernel_runtime.worker_context",
        "kernel_runtime.bridge_protocol", "kernel_runtime.worker_bridge", "kernel_runtime.capsule_worker",
        "kernel_runtime.capsule_contracts", "kernel_runtime.runtime_profile", "kernel_runtime.mutation_worker",
        "kernel_runtime.candidate_contract", "kernel_runtime.proxy_arguments",
        *packages, "plotly.express", "plotly.graph_objects", "safetensors.numpy",
        *collect_submodules("pip._internal.commands"),
        *collect_submodules("pip._vendor.rich._unicode_data"),
    ],
    hooksconfig={"matplotlib": {"backends": ["Agg"]}},
    excludes=[
        "server", "fastapi", "uvicorn", "playwright", "mcp", "extensions", "agent_engine", "model_runtime",
        "kokoro_onnx", "phonemizer", "espeakng_loader", "onnxruntime", "neutts", "kittentts", "piper", "soundfile",
        "IPython", "ipykernel", "jupyter_client", "jupyter_core", "zmq", "traitlets", "tornado",
        "comm", "debugpy", "jedi", "parso", "prompt_toolkit", "matplotlib_inline", "nest_asyncio",
        "tkinter", "torch", "scipy", "pytest", "_pytest", "hypothesis", "numpy.tests", "pandas.tests",
        "pyarrow.tests", "psutil.tests", "matplotlib.tests", "plotly.tests",
    ],
)
worker_modules = run_path(str(Path(SPECPATH) / "worker_freeze.py"))["worker_modules"]
worker = EXE(
    PYZ(worker_modules(analysis.pure, workpath)), analysis.scripts, [],
    exclude_binaries=True,
    name="variant1-worker",
    console=True,
    strip=False,
    upx=False,
)


def runtime(entries):
    result = []
    for item in entries:
        path = item[0].replace(chr(92), "/")
        if path.startswith(("pyarrow/tests/", "pyarrow/include/")):
            continue
        if ".dist-info/" not in path and path.endswith((".lib", ".h", ".hpp", ".pyx", ".pxd", ".cmake")):
            continue
        result.append(item)
    return result


bundle = COLLECT(
    worker, runtime(analysis.binaries), runtime(analysis.datas),
    name="bin", strip=False, upx=False,
)
if bundle is not None:
    directory = Path(bundle.name)
    # Include the notices in the same runtime digest as the files they describe.
    collect = run_path(str(worker_root / "worker_notices.py"))["collect_notices"]
    notices = collect(inventory=worker_root / "requirements-worker-build.lock")
    with (directory / "_internal" / "THIRD_PARTY_LICENSES.txt").open("x", encoding="utf-8", newline="\n") as file:
        file.write(notices)
    publication["publish"](directory, worker_root, source)
