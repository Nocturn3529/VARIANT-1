"""Offline tests of release assembly. Fixtures contain no executable payloads."""
import hashlib
import json
from pathlib import Path
import re
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "packaging"))
import native_artifacts as release
import native_msi_history as history
import native_packaging as packaging

SHA = "a" * 40
PIN = "1" * 64


class MsiHistory(unittest.TestCase):
    def setUp(self):
        self.receipts = {}

    def published(self, version, *, app="1.0.0", edit=None):
        proof = dict(schema="variant1.windows-msi.v1", identity=release.msi_identity(version),
                     test_id="", msi_sha256=PIN, msi_bytes=100,
                     stage=dict(schema="variant1.installation-stage.v1", status="staged",
                                platform="windows", arch="x86_64", version=app))
        if edit:
            edit(proof)
        raw = json.dumps(proof).encode()
        key = len(self.receipts) + 1
        self.receipts[key] = raw
        return dict(draft=False, published_at="2026-01-01", prerelease="-" in app, tag_name=f"v{app}", assets=[
            dict(name="windows-package.json", state="uploaded", id=key, size=len(raw),
                 digest="sha256:" + hashlib.sha256(raw).hexdigest()),
            dict(name=f"VARIANT-1-native-{app}-windows-x64-{version}.msi", state="uploaded",
                 size=100, digest="sha256:" + PIN),
        ])

    def check(self, pages, candidate):
        base = "repos/owner/app/releases"

        def api(*args):
            if args == ("--paginate", "--slurp", base + "?per_page=100"):
                return json.dumps(pages).encode()
            key = int(args[-1].split("/")[-1])
            self.assertEqual(args, ("-H", "Accept: application/octet-stream", f"{base}/assets/{key}"))
            return self.receipts[key]

        with patch.object(history, "github", api):
            history.check_history("owner/app", candidate)

    def test_bootstrap_ignores_drafts_and_legacy_releases(self):
        self.check([[]], "0.1.1")
        self.check([[dict(draft=True), dict(draft=False, published_at="2025-01-01",
                                            assets=[dict(name="latest.yml"), dict(name="setup.exe")])]], "0.1.1")
        with self.assertRaisesRegex(ValueError, "Missing published release history"):
            self.check([], "0.1.1")
        with self.assertRaisesRegex(ValueError, "numeric Windows Installer"):
            self.check([[]], "1.0.65536")

    def test_must_exceed_highest_numeric_msi_across_published_previews_and_stable(self):
        pages = [[self.published("0.1.9")], [self.published("0.1.10", app="1.0.1-preview.2")]]
        for candidate in ["0.0.65535", "0.1.9", "0.1.10"]:
            with self.subTest(candidate=candidate), self.assertRaisesRegex(ValueError, "higher than published MSI"):
                self.check(pages, candidate)
        self.check(pages, "0.1.11")
        self.check(pages, "0.2.0")

    def test_untrusted_or_inconsistent_windows_metadata_fails_closed(self):
        for edit in [
            lambda proof: proof.update(test_id="123456789abc"),
            lambda proof: proof["identity"].update(Family="changed"),
            lambda proof: proof["identity"].update(Registration="changed"),
            lambda proof: proof["identity"].update(ProductCode="changed"),
            lambda proof: proof["stage"].update(platform="linux"),
        ]:
            with self.assertRaisesRegex(ValueError, "production"):
                self.check([[self.published("0.1.9", edit=edit)]], "0.1.10")
        for edit in [
            lambda row: row.update(tag_name="v9.9.9"),
            lambda row: row["assets"].pop(0),
            lambda row: row["assets"].pop(),
            lambda row: row["assets"][0].update(digest=None),
            lambda row: row["assets"][1].update(digest="sha256:" + "2" * 64),
            lambda row: row["assets"][1].update(name="other.msi"),
        ]:
            row = self.published("0.1.9")
            edit(row)
            with self.assertRaises(ValueError):
                self.check([[row]], "0.1.10")


class Delivery(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.inputs = self.root / "inbox"

    def fixture(self, platform, *, test_id="", contract=PIN, lean=False):
        folder = self.inputs / f"native-{platform}"
        folder.mkdir(parents=True)
        stage = dict(schema="variant1.installation-stage.v1", version=release.VERSION,
                     status="staged", desktop_verified=True, platform=platform,
                     arch=release.PLATFORMS[platform][1], tree_sha256=PIN, desktop_sha256=PIN,
                     worker_sha256=PIN, worker_contract_sha256=contract, runtime_sha256=PIN,
                     host_sha256=hashlib.sha256(b"host").hexdigest())
        if not lean:
            stage.update(managed_browser_sha256=PIN, desktop_driver_sha256=PIN)
        names = release.asset_names(platform, stage)
        assets = {k: folder / name for k, name in names.items()}
        release.write(assets["stage"], stage)
        assets["inspector"].write_bytes(b"host")
        assets["installer"].write_bytes(b"data")
        if platform == "windows":
            receipt = dict(schema="variant1.windows-msi.v1", stage=stage,
                           record_sha256=release.digest(assets["stage"]),
                           identity=release.msi_identity(), test_id=test_id,
                           msi_bytes=4, msi_sha256=release.digest(assets["installer"]))
        else:
            receipt = dict(file=names["installer"], bytes=4, sha256=release.digest(assets["installer"]),
                           stage_sha256=release.digest(assets["stage"]), version=release.VERSION,
                           tree_sha256=PIN, host_sha256=stage["host_sha256"])
            if platform == "linux":
                receipt.update(schema="variant1.linux-appimage.v1", extract_verified=True)
                shutil.copyfile(release.ROOT / "packaging/linux/install-linux-native.py", assets["helper"])
            else:
                receipt.update(schema="variant1.macos-archive.v1", arch="aarch64")
        release.write(assets["receipt"], receipt)
        manifest = folder / release.manifest_name(platform)
        release.write(manifest, dict(schema="variant1.native-release.v1", revision=SHA,
                                     platform=platform, version=release.VERSION,
                                     assets=release.describe(folder, names)))
        return folder, assets, release.digest(manifest)

    def test_collect_verified_platforms(self):
        out = self.root / "release"
        for name in release.PLATFORMS:
            folder, _, pin = self.fixture(name)
            release.inspect(folder, name, SHA, pin=pin)
        release.collect(self.inputs, out, SHA)
        checks = (out / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(16, len(checks))
        for line in checks:
            sha, name = line.split("  ")
            self.assertEqual(sha, release.digest(out / name))

    def test_mixed_worker_contracts_refused(self):
        for name in release.PLATFORMS:
            self.fixture(name, contract="2" * 64 if name == "windows" else PIN)
        with self.assertRaisesRegex(ValueError, "contract"):
            release.collect(self.inputs, self.root / "release", SHA)

    def test_reject_substitutions_before_unpacking(self):
        for name in release.PLATFORMS:
            folder, paths, pin = self.fixture(name)
            with self.assertRaisesRegex(ValueError, "pin"):
                release.inspect(folder, name, SHA, pin="0" * 64)
            with self.assertRaisesRegex(ValueError, "revision"):
                release.inspect(folder, name, "b" * 40, pin=pin)
            for path in paths.values():
                old = path.read_bytes()
                path.write_bytes(old + b" " if path.suffix == ".json" else b"changed")
                with self.assertRaises(ValueError):
                    release.inspect(folder, name, SHA, pin=pin)
                path.write_bytes(old)
            (folder / "latest.yml").touch()
            with self.assertRaisesRegex(ValueError, "Unexpected"):
                release.inspect(folder, name, SHA, pin=pin)

    def test_reject_lean_or_qa_package(self):
        folder, _, _ = self.fixture("windows", test_id="123456789abc")
        with self.assertRaisesRegex(ValueError, "MSI"):
            release.inspect(folder, "windows", SHA)
        folder, _, _ = self.fixture("linux", lean=True)
        with self.assertRaisesRegex(ValueError, "Missing"):
            release.inspect(folder, "linux", SHA)
        release.inspect(folder, "linux", SHA, full=False)

    def test_shipped_font_texts_match_the_upstream_notices(self):
        document = (release.ROOT / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
        packaging.check_font_notices(document)
        blocks = re.findall(r"^```text\n(.*?)^```$", document, re.MULTILINE | re.DOTALL)
        self.assertEqual(len(blocks), 5)
        for block in blocks:
            with self.subTest(notice=block.splitlines()[0]):
                with self.assertRaisesRegex(ValueError, "font notice"):
                    packaging.check_font_notices(document.replace(block, block.split("\n", 1)[1]))

    def test_extracted_notices_include_worker_pins_and_cpython(self):
        notice = self.root / "THIRD_PARTY_NOTICES.md"
        source = (release.ROOT / notice.name).read_text(encoding="utf-8")
        notice.write_text(source, encoding="utf-8", newline="\r\n")
        worker = self.root / "bin/_internal/THIRD_PARTY_LICENSES.txt"
        worker.parent.mkdir(parents=True)
        versions = {"psutil": "6.1.1"}
        with self.assertRaisesRegex(ValueError, "Missing worker notices"):
            packaging.check_notices(self.root, versions)
        text = ("Dependency notices for the Python build environment (worker/requirements-worker-build.lock).\n"
                f"\npsutil 6.1.1\n{'-' * 60}\nLICENSE\nSample license\n"
                f"\nCPython\n{'-' * 60}\nSample interpreter license\n")
        for old, changed, error in [
            ("requirements-worker-build.lock", "requirements.lock", "dependency lock"),
            ("CPython", "Unknown", "CPython"),
            ("6.1.1", "6.1.0", "psutil"),
            ("LICENSE", "\x00", "text notices"),
        ]:
            worker.write_text(text.replace(old, changed), encoding="utf-8")
            with self.subTest(old=old), self.assertRaisesRegex(ValueError, error):
                packaging.check_notices(self.root, versions)
        worker.write_text(text, encoding="utf-8")
        packaging.check_notices(self.root, versions)
        notice.write_text("See the source checkout", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "differ from source"):
            packaging.check_notices(self.root, versions)
        notice.unlink()
        with self.assertRaisesRegex(ValueError, "Missing native notices"):
            packaging.check_notices(self.root, versions)

    def test_decompiled_msi_uses_file_ids_and_native_root(self):
        doc = ET.fromstring("""
            <Product xmlns="http://schemas.microsoft.com/wix/2006/wi">
              <Directory Id="LocalAppDataFolder">
                <Directory Id="NativeApp" Name="app">
                  <Directory Id="D" Name="bin"><Component><File Id="F" Name="worker.exe"/></Component></Directory>
                  <Component><File Id="NativeDesktop" Name="variant1-desktop.exe"/></Component>
                </Directory>
                <Component><File Id="StageRecord" Name="installation.json"/></Component>
              </Directory>
            </Product>""")
        payload = self.root / "File"
        payload.mkdir()
        (payload / "F").write_bytes(b"worker")
        (payload / "NativeDesktop").write_bytes(b"display")
        dest = self.root / "application"
        packaging.copy_msi_payload(doc, self.root, dest)
        self.assertEqual(b"worker", (dest / "bin/worker.exe").read_bytes())
        self.assertEqual(b"display", (dest / "variant1-desktop.exe").read_bytes())
        self.assertFalse((dest / "installation.json").exists())
        doc.find(".//{*}File").set("Name", "../moved")
        with self.assertRaisesRegex(ValueError, "member"):
            packaging.copy_msi_payload(doc, self.root, self.root / "invalid")


if __name__ == "__main__":
    unittest.main()
