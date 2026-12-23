from __future__ import annotations

from dataclasses import dataclass, field
from importlib import metadata
from pathlib import Path
import types

import pytest

import worker_notices as mod


@dataclass
class FakeDist:
    name: str
    version: str = "1.0"
    requires: list[str] = field(default_factory=list)
    license_files: dict[str, str] = field(default_factory=dict)
    license_meta: str = ""
    project_urls: list[str] = field(default_factory=list)

    @property
    def metadata(self):
        class MD(dict):
            def get_all(self, key, failobj=None):
                if key == "Project-URL":
                    return list(self._urls)
                return failobj

        md = MD({"Name": self.name, "License": self.license_meta, "License-Expression": ""})
        md._urls = self.project_urls
        if self.license_meta:
            md["License"] = self.license_meta
        return md

    @property
    def files(self):
        return [types.SimpleNamespace(parts=(name,)) for name in self.license_files]

    def locate_file(self, item):
        # item may be SimpleNamespace from files
        name = item.parts[0] if hasattr(item, "parts") else str(item)
        # write temp files lazily via attached root
        path = self._root / self.name / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(self.license_files[name], encoding="utf-8")
        return path


def _loader_from(dists: dict[str, FakeDist], root: Path):
    for dist in dists.values():
        dist._root = root

    def loader(name: str):
        key = name.lower().replace("_", "-")
        for cand, dist in dists.items():
            if cand.lower().replace("_", "-") == key:
                return dist
        raise metadata.PackageNotFoundError(name)

    return loader


def test_strip_comment_and_marker_eval(tmp_path):
    inv = tmp_path / "requirements.txt"
    inv.write_text(
        "\n".join(
            [
                "direct>=1  # comment ok",
                'winonly>=1 ; sys_platform == "win32"',
                'posixonly>=1 ; sys_platform == "linux"',
                "",
            ]
        ),
        encoding="utf-8",
    )
    win = mod._requirement_names(inv, environ={"sys_platform": "win32"})
    assert win == ["direct", "winonly"]
    linux = mod._requirement_names(inv, environ={"sys_platform": "linux"})
    assert linux == ["direct", "posixonly"]


def test_invalid_marker_is_hard_error(tmp_path):
    inv = tmp_path / "requirements.txt"
    inv.write_text('broken>=1 ; sys_platform === "win32"\n', encoding="utf-8")
    with pytest.raises(mod.NoticeCollectionError, match="invalid requirement|marker"):
        mod._requirement_names(inv, environ={"sys_platform": "win32"})


def test_closure_includes_indirect_and_missing_required_fails(tmp_path):
    dists = {
        "direct": FakeDist(
            "direct",
            requires=["indirect>=1"],
            license_files={"LICENSE": "direct license"},
        ),
        "indirect": FakeDist(
            "indirect",
            requires=[],
            license_files={"LICENSE": "indirect license"},
        ),
    }
    loader = _loader_from(dists, tmp_path)
    closed = mod.resolve_dependency_closure(["direct"], distribution_loader=loader)
    assert [n.lower() for n in closed] == ["direct", "indirect"]

    with pytest.raises(mod.NoticeCollectionError, match="not installed"):
        mod.resolve_dependency_closure(["missing"], distribution_loader=loader)


def test_missing_license_is_hard_error(tmp_path):
    dists = {
        "bare": FakeDist("bare", license_files={}, license_meta=""),
    }
    loader = _loader_from(dists, tmp_path)
    with pytest.raises(mod.NoticeCollectionError, match="no license"):
        mod._license_blobs(loader("bare"))


def test_licenses_package_does_not_ship_source_or_bytecode_as_notices(tmp_path):
    files = {
        "sample/licenses/__init__.py": "code",
        "sample/licenses/__pycache__/local.pyc": "build path",
        "sample/licenses/data": "unrelated",
        "sample/LICENSE.bin": "binary\x00",
        "sample-1.dist-info/licenses/AUTHORS": "authors",
        "sample/vendor/NOTICE.txt": "attribution",
    }
    for name, contents in files.items():
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents, encoding="utf-8")
    dist = types.SimpleNamespace(files=list(map(metadata.PackagePath, files)), locate_file=tmp_path.joinpath)
    assert mod._license_blobs(dist) == [
        "sample-1.dist-info/licenses/AUTHORS\nauthors",
        "sample/vendor/NOTICE.txt\nattribution",
    ]


def test_collect_notices_includes_indirect_and_cpython(tmp_path):
    inv = tmp_path / "requirements.txt"
    inv.write_text("direct>=1\n", encoding="utf-8")
    cpy = tmp_path / "LICENSE.txt"
    cpy.write_text("PYTHON LICENSE", encoding="utf-8")
    dists = {
        "direct": FakeDist(
            "direct",
            requires=["indirect==1"],
            license_files={"LICENSE": "DIRECT"},
        ),
        "indirect": FakeDist(
            "indirect",
            license_meta="MIT",
            project_urls=["Homepage, https://example.invalid/indirect"],
        ),
    }
    loader = _loader_from(dists, tmp_path)
    text = mod.collect_notices(
        project_root=tmp_path,
        inventory=inv,
        distribution_loader=loader,
        cpython_license=cpy,
    )
    assert "DIRECT" in text
    assert "MIT" in text
    assert "indirect" in text.lower()
    assert "PYTHON LICENSE" in text


def test_root_extra_includes_extra_dependencies(tmp_path):
    inv = tmp_path / "requirements.txt"
    inv.write_text("parent[fast]>=1\n", encoding="utf-8")
    specs = mod._requirement_specs(inv)
    assert specs == [("parent", frozenset({"fast"}))]
    dists = {
        "parent": FakeDist(
            "parent",
            requires=["child>=1; extra == 'fast'", "unused>=1; extra == 'slow'"],
            license_files={"LICENSE": "PARENT"},
        ),
        "child": FakeDist("child", license_files={"LICENSE": "CHILD"}),
        "unused": FakeDist("unused", license_files={"LICENSE": "UNUSED"}),
    }
    loader = _loader_from(dists, tmp_path)
    closed = mod.resolve_dependency_closure(specs, distribution_loader=loader)
    names = [n.lower() for n in closed]
    assert names == ["parent", "child"]
    assert "unused" not in names


def test_requires_dist_extras_include_base_and_extra_deps(tmp_path):
    dists = {
        "parent": FakeDist(
            "parent",
            requires=["child[fast]>=1"],
            license_files={"LICENSE": "PARENT"},
        ),
        "child": FakeDist(
            "child",
            requires=["grandchild>=1; extra == 'fast'"],
            license_files={"LICENSE": "CHILD"},
        ),
        "grandchild": FakeDist(
            "grandchild",
            license_files={"LICENSE": "GRANDCHILD"},
        ),
    }
    loader = _loader_from(dists, tmp_path)
    closed = mod.resolve_dependency_closure(["parent"], distribution_loader=loader)
    assert [n.lower() for n in closed] == ["parent", "child", "grandchild"]


def test_revisit_activates_new_extra_edges(tmp_path):
    dists = {
        "root": FakeDist(
            "root",
            requires=["child>=1", "other>=1"],
            license_files={"LICENSE": "ROOT"},
        ),
        "other": FakeDist(
            "other",
            requires=["child[fast]>=1"],
            license_files={"LICENSE": "OTHER"},
        ),
        "child": FakeDist(
            "child",
            requires=["grandchild>=1; extra == 'fast'"],
            license_files={"LICENSE": "CHILD"},
        ),
        "grandchild": FakeDist(
            "grandchild",
            license_files={"LICENSE": "GRANDCHILD"},
        ),
    }
    loader = _loader_from(dists, tmp_path)
    closed = mod.resolve_dependency_closure(["root"], distribution_loader=loader)
    names = [n.lower() for n in closed]
    assert "root" in names
    assert "child" in names
    assert "other" in names
    assert "grandchild" in names


def test_missing_extra_dependency_is_hard_error(tmp_path):
    dists = {
        "parent": FakeDist(
            "parent",
            requires=["missing-extra-dep>=1; extra == 'fast'"],
            license_files={"LICENSE": "PARENT"},
        ),
    }
    loader = _loader_from(dists, tmp_path)
    with pytest.raises(mod.NoticeCollectionError, match="not installed"):
        mod.resolve_dependency_closure(
            [("parent", frozenset({"fast"}))],
            distribution_loader=loader,
        )


def test_homepage_alone_is_not_notice_material(tmp_path):
    dist = FakeDist(
        "homepageonly",
        license_files={},
        license_meta="",
        project_urls=["Homepage, https://example.invalid/home"],
    )
    dist._root = tmp_path
    with pytest.raises(mod.NoticeCollectionError, match="no license"):
        mod._license_blobs(dist)
