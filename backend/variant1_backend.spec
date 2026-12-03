# -*- mode: python ; coding: utf-8 -*-
"""
PyInstaller spec for the VARIANT-1 backend.

Freezes backend/server.py (and its sibling modules + all pip dependencies) into
a self-contained Variant1Backend executable so the installed app needs NO Python
on the target machine. Built via `node scripts/build-backend.js` (or directly:
`python -m PyInstaller --noconfirm --clean variant1_backend.spec` from backend/).

Output: backend/dist/Variant1Backend/ with Variant1Backend.exe, Variant1Kernel.exe
and one shared _internal/. The Electron packaging step (package.json) copies that
folder to <resources>/backend/, where main.js launches Variant1Backend.exe and the
backend launches Variant1Kernel.exe next to itself.

The two executables are frozen from separate analyses, so each keeps its own
module archive and excludes: the kernel never carries host services and the
backend never carries model-side analytics. Only native libraries and data
files are shared, which avoids shipping the Python runtime and common
extension modules twice.

Notes:
- Offline speech engines/weights are not bundled. Cloud speech uses HTTP clients;
  local Kokoro connects to a user-owned server. MCP and web/document/capture
  libraries use exact first-party imports plus maintained PyInstaller hooks.
- console=True keeps ``sys.stdout``/``sys.stderr`` usable for Uvicorn and lets
  Electron capture backend diagnostics into ``logs/main.log``. Electron starts
  the process with ``windowsHide: true``, so this does not open a terminal.
"""

from PyInstaller.utils.hooks import (
    collect_submodules,
    copy_metadata,
)

datas = []
datas += [("model_runtime/hermes_auth_worker.py", "model_runtime")]
binaries = []
hiddenimports = []


hiddenimports += collect_submodules("work_fabric")
hiddenimports += collect_submodules("chat_sessions")
hiddenimports += collect_submodules("execution_hosts")
hiddenimports += collect_submodules("peers")
hiddenimports += collect_submodules("coding")
hiddenimports += collect_submodules("chat_goals")
hiddenimports += collect_submodules("artifacts")
datas += [("artifacts/fonts", "artifacts/fonts")]
hiddenimports += collect_submodules("web_search")
hiddenimports += collect_submodules("browser_fabric")
hiddenimports += collect_submodules("desktop_fabric")
hiddenimports += collect_submodules("extensions")
hiddenimports += collect_submodules("speech")
hiddenimports += collect_submodules("messaging_gateway")
hiddenimports += collect_submodules("edge_tts")
datas += copy_metadata("edge-tts")
hiddenimports += [
    "uvicorn.logging", "uvicorn.loops.auto", "uvicorn.protocols.http.auto",
    "uvicorn.protocols.websockets.auto", "uvicorn.lifespan.on",
]

hiddenimports += [
    "paths", "llm_router", "security.secretstore",
    "model_runtime.vision", "speech.local_stt",
    "speech.local_tts", "speech.xai", "tools", "builtin_tools",
    "extensions.mcp_v2",
    "model_runtime", "model_runtime.capabilities", "model_runtime.context",
    "model_runtime.engine_manager", "model_runtime.hardware",
    "model_runtime.llama_server", "model_runtime.message_graph",
    "model_runtime.request_manifest",
    "model_runtime.telemetry", "tool_discovery", "model_providers",
    "messaging_gateway.credentials", "observability.cloud_usage", "xai_oauth",
    "openai_codex_oauth", "llm_openai_codex_responses",
    "messaging_gateway", "messaging_gateway.adapters.telegram",
    "messaging_gateway.adapters.discord",
    "kernel_runtime", "kernel_runtime.manager", "kernel_runtime.bridge_protocol",
    "kernel_runtime.repl_protocol",
    "kernel_runtime.output", "kernel_runtime.job_object",
    "kernel_runtime.bridge", "kernel_runtime.integration",
    "kernel_runtime.capsules", "kernel_runtime.capsule_contracts",
    "kernel_runtime.cell_ledger", "kernel_runtime.capabilities",
]


a = Analysis(
    ["server.py"],
    pathex=["."],
    binaries=binaries,
    datas=datas,
    hiddenimports=hiddenimports,
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=[
        "tkinter", "torch", "kokoro",
        "kokoro_onnx", "phonemizer", "espeakng_loader", "onnxruntime",
        "neutts", "kittentts", "piper", "soundfile",
        "IPython", "ipykernel", "jupyter_client", "jupyter_core", "zmq",
        "traitlets", "tornado", "comm", "debugpy", "jedi", "parso",
        "prompt_toolkit", "matplotlib_inline", "nest_asyncio",
        "duckdb", "matplotlib", "pandas", "plotly", "pyarrow", "safetensors", "scipy",
        "pytest", "_pytest", "hypothesis",
    ],
    noarchive=False,
)

pyz = PYZ(a.pure)

exe = EXE(
    pyz,
    a.scripts,
    [],
    exclude_binaries=True,
    name="Variant1Backend",
    debug=False,
    bootloader_ignore_signals=False,
    strip=False,
    upx=False,
    console=True,
    disable_windowed_traceback=False,
    argv_emulation=False,
    target_arch=None,
    codesign_identity=None,
    entitlements_file=None,
)

kernel_datas = []
kernel_hiddenimports = [
    "kernel_runtime.repl_protocol",
    "kernel_runtime.repl_worker",
    "kernel_runtime.worker_context",
    "kernel_runtime.bridge_protocol",
    "kernel_runtime.worker_bridge",
    "kernel_runtime.capsule_worker",
    "kernel_runtime.capsule_contracts",
    "kernel_runtime.runtime_profile",
    "kernel_runtime.mutation_worker",
    "kernel_runtime.candidate_contract",
    "kernel_runtime.proxy_arguments",
    "psutil",
    "numpy",
    "pandas",
    "pyarrow",
    "duckdb",
    "matplotlib",
    "plotly",
    "plotly.express",
    "plotly.graph_objects",
    "safetensors",
    "safetensors.numpy",
]

for distribution in (
    "psutil",
    "duckdb",
    "matplotlib",
    "numpy",
    "pandas",
    "plotly",
    "pyarrow",
    "safetensors",
):
    kernel_datas += copy_metadata(distribution)

kernel = Analysis(
    ["kernel_runtime/worker_main.py"],
    pathex=["."],
    binaries=[],
    datas=kernel_datas,
    hiddenimports=kernel_hiddenimports,
    hookspath=[],
    hooksconfig={"matplotlib": {"backends": ["Agg"]}},
    runtime_hooks=[],
    excludes=[
        "server", "fastapi", "uvicorn", "playwright", "mcp", "kokoro_onnx",
        "phonemizer", "espeakng_loader", "onnxruntime", "neutts", "kittentts", "piper", "soundfile",
        "IPython", "ipykernel", "jupyter_client", "jupyter_core", "zmq",
        "traitlets", "tornado", "comm", "debugpy", "jedi", "parso",
        "prompt_toolkit", "matplotlib_inline", "nest_asyncio", "tkinter",
        "torch", "scipy", "pytest", "_pytest", "hypothesis",
        "numpy.tests", "pandas.tests", "pyarrow.tests", "psutil.tests",
        "matplotlib.tests", "plotly.tests",
    ],
    noarchive=False,
)

kernel.datas = [row for row in kernel.datas if not row[0].replace("\\", "/").startswith("pyarrow/tests/")]

kernel_pyz = PYZ(kernel.pure)

kernel_exe = EXE(
    kernel_pyz,
    kernel.scripts,
    [],
    exclude_binaries=True,
    name="Variant1Kernel",
    debug=False,
    bootloader_ignore_signals=False,
    strip=False,
    upx=False,
    console=True,
    disable_windowed_traceback=False,
    argv_emulation=False,
    target_arch=None,
    codesign_identity=None,
    entitlements_file=None,
)

_BUILD_ONLY_SUFFIXES = (".lib", ".h", ".hpp", ".pyx", ".pxd", ".cmake")


def _runtime_only(toc):
    kept = []
    for row in toc:
        dest = row[0].replace("\\", "/")
        if ".dist-info/" not in dest and (
            dest.endswith(_BUILD_ONLY_SUFFIXES) or dest.startswith("pyarrow/include/")
        ):
            continue
        kept.append(row)
    return kept


coll = COLLECT(
    exe,
    _runtime_only(a.binaries),
    _runtime_only(a.datas),
    kernel_exe,
    _runtime_only(kernel.binaries),
    _runtime_only(kernel.datas),
    strip=False,
    upx=False,
    upx_exclude=[],
    name="Variant1Backend",
)
