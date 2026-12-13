import hashlib
import importlib.metadata
import os
import plistlib
import runpy
import subprocess
import sys
from pathlib import Path
from types import CodeType, FunctionType, SimpleNamespace

import pytest

from worker_freeze import worker_modules


_MODULE = "matplotlib.font_manager"
_BACKEND = Path(__file__).resolve().parents[1]


@pytest.fixture
def modules():
    source = importlib.metadata.distribution("matplotlib").locate_file("matplotlib/font_manager.py")
    return [(_MODULE, str(source), "PYMODULE")]


def _function(code, name, namespace):
    body = next(c for c in code.co_consts if isinstance(c, CodeType) and c.co_name == name)
    return FunctionType(body, namespace)


def _probe(code, tmp_path, *, times_out, ignore_fonts=False):
    calls = []
    fonts = tmp_path / "Library" / "Fonts"
    fonts.mkdir(parents=True, exist_ok=True)
    local = fonts / "local.ttf"
    extra = tmp_path / "registered.ttf"
    local.touch()
    extra.touch()

    def check_output(command, *, timeout):
        assert command == ["system_profiler", "-xml", "SPFontsDataType"]
        assert timeout == 2
        calls.append(command)
        if times_out:
            raise subprocess.TimeoutExpired(command, timeout)
        return plistlib.dumps([{"_items": [{"path": str(extra)}]}])

    def list_fonts(path, suffixes):
        assert suffixes == ["ttf"]
        return Path(path).glob("*.ttf")

    namespace = {
        "subprocess": SimpleNamespace(check_output=check_output, TimeoutExpired=subprocess.TimeoutExpired,
                                      CalledProcessError=subprocess.CalledProcessError),
        "plistlib": plistlib,
        "sys": SimpleNamespace(platform="darwin"),
        "os": SimpleNamespace(path=os.path, getenv={
            "MPL_IGNORE_SYSTEM_FONTS": "1" if ignore_fonts else "",
        }.get),
        "Path": Path,
        "get_fontext_synonyms": lambda kind: [kind],
        "_get_fontconfig_fonts": list,
        "OSXFontDirectories": [str(fonts)],
        "X11FontDirectories": [],
        "list_fonts": list_fonts,
    }
    namespace["_get_macos_fonts"] = _function(code, "_get_macos_fonts", namespace)
    find_fonts = _function(code, "findSystemFonts", namespace)
    found = set(find_fonts(None, "ttf"))
    if ignore_fonts:
        assert not calls and not found
    else:
        assert len(calls) == 1
        assert found == ({str(local)} if times_out else {str(local), str(extra)})
    assert find_fonts([str(fonts)], "ttf") == [str(local)]


@pytest.mark.parametrize("platform", ["win32", "linux"])
def test_other_platforms_keep_the_original_module_cache(platform, tmp_path, modules):
    assert worker_modules(modules, tmp_path, platform=platform) is modules
    assert not list(tmp_path.iterdir())


def test_frozen_worker_rejects_missing_duplicate_or_changed_inputs(tmp_path, modules):
    for entries in ([], modules * 2):
        with pytest.raises(RuntimeError, match="exactly one"):
            worker_modules(entries, tmp_path, platform="darwin")
    changed = tmp_path / "font_manager.py"
    changed.write_bytes(Path(modules[0][1]).read_bytes() + b"\n")
    with pytest.raises(RuntimeError, match="3.11.1.*changed"):
        worker_modules([(_MODULE, str(changed), "PYMODULE")], tmp_path, platform="darwin")
    assert list(tmp_path.iterdir()) == [changed]


def test_frozen_probe_preserves_success_fallback_and_explicit_font_policy(tmp_path, modules):
    source = Path(modules[0][1])
    before = source.read_bytes()
    sibling = ("unrelated", "unrelated.py", "PYMODULE")
    modules.append(sibling)
    entries = worker_modules(modules, tmp_path, platform="darwin")
    assert entries is not modules
    assert modules == [(_MODULE, str(source), "PYMODULE"), sibling]
    assert entries[1] == sibling
    frozen = Path(entries[0][1])
    assert frozen.parent == tmp_path and source.read_bytes() == before
    code = compile(frozen.read_bytes(), str(frozen), "exec")
    _probe(code, tmp_path, times_out=False)
    _probe(code, tmp_path, times_out=True)
    _probe(code, tmp_path, times_out=True, ignore_fonts=True)


@pytest.mark.skipif(sys.platform != "darwin", reason="The actual spec only transforms macOS workers")
def test_worker_spec_archives_the_bounded_probe_even_with_cached_analysis(tmp_path, modules, monkeypatch):
    pytest.importorskip("PyInstaller")
    from PyInstaller.building.api import PYZ
    from PyInstaller.config import CONF
    from PyInstaller.loader.pyimod01_archive import ZlibArchiveReader
    from PyInstaller.utils import hooks

    source = Path(modules[0][1])
    before = hashlib.sha256(source.read_bytes()).digest()
    original_code = compile(source.read_bytes(), str(source), "exec")
    monkeypatch.setitem(CONF, "workpath", str(tmp_path))
    monkeypatch.setitem(CONF, "code_cache", {id(modules): {_MODULE: original_code}})
    monkeypatch.setattr(PYZ, "invcnum", 0)
    for item in ("collect_data_files", "collect_submodules", "copy_metadata"):
        monkeypatch.setattr(hooks, item, lambda *a: [])
    result = runpy.run_path(str(_BACKEND / "variant1_worker.spec"), init_globals={
        "SPECPATH": str(_BACKEND), "workpath": str(tmp_path), "PYZ": PYZ,
        "Analysis": lambda *a, **kw: SimpleNamespace(pure=modules, scripts=[], binaries=[], datas=[]),
        "EXE": lambda archive, *a, **kw: archive,
        "COLLECT": lambda *a, **kw: None,
    })
    archive = ZlibArchiveReader(result["worker"].name)
    _probe(archive.extract(_MODULE), tmp_path, times_out=True)
    assert CONF["code_cache"][id(modules)][_MODULE] is original_code
    assert hashlib.sha256(source.read_bytes()).digest() == before
