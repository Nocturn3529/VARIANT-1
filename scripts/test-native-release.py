"""Offline tests of release assembly. Fixtures contain no executable payloads."""
import hashlib
import json
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET

sys.path.insert(0, str(Path(__file__).resolve().parent))
import native_artifacts as release
import native_packaging as packaging

SHA = "a" * 40
PIN = "1" * 64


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
                shutil.copyfile(release.ROOT / "scripts/install-linux-native.py", assets["helper"])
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
