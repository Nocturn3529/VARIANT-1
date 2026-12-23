"""Offline packaging checks. These tests never register an MSI."""

import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch
import uuid
import xml.etree.ElementTree as ET


build = runpy.run_path(str(Path(__file__).resolve().parents[2] / "packaging/windows/build-native-windows.py"))
identity = build["identity"]
ns = {"w": build["WIX"]}


class WindowsPackage(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.app = self.root / "app"
        (self.app / "bin").mkdir(parents=True)
        for role in ("HOST", "WORKER", "MANIFEST", "DESKTOP"):
            (self.app / build[role]).write_bytes(role.encode())

    def harvest(self, version="1.2.3"):
        product = uuid.UUID(identity(version, "")["ProductCode"])
        tree, count = build["harvest"](self.app, product)
        return ET.fromstring(ET.tostring(tree.getroot())), count

    def test_identity_and_version(self):
        original = identity("0.1.103", "")
        revision = identity("0.1.104", "")
        self.assertEqual(original, identity("0.1.103", ""))
        for key in ("AppName", "Registry", "Registration", "Family"):
            self.assertEqual(original[key], revision[key])
        for key in ("RecordId", "ProductCode"):
            self.assertNotEqual(original[key], revision[key])
        for invalid in ("0.1.1-preview.4", "0.01.1", "256.1.1", "0.256.0", "0.0.65536", "1.0"):
            with self.assertRaises(ValueError, msg=invalid):
                identity(invalid, "")

    def test_qa_product_is_disjoint(self):
        identities = [identity("0.1.104", suffix) for suffix in ("", "0123456789ab", "abcde0123456")]
        for key in identities[0].keys() - {"Version"}:
            self.assertEqual(3, len({i[key] for i in identities}))
        for suffix in (" ", "ABCDEF123456", "../other-key", "a" * 13):
            with self.assertRaises(ValueError):
                identity("0.1.104", suffix)

    def test_complete_payload_and_version_specific_component_ownership(self):
        (self.app / "bin" / "empty").mkdir()
        tree, count = self.harvest()
        self.assertEqual(count, 4)
        self.assertEqual(len(tree.findall(".//w:File", ns)), count)
        self.assertEqual(len(tree.findall(".//w:CreateFolder", ns)), 1)

        def components(doc):
            return {node.get("Guid") for node in doc.findall(".//w:Component", ns)}

        self.assertEqual(len(components(tree)), 3)
        self.assertEqual(components(tree), components(self.harvest()[0]))
        self.assertFalse(components(tree) & components(self.harvest("1.2.4")[0]))

    def test_missing_worker_is_rejected(self):
        (self.app / build["WORKER"]).unlink()
        with self.assertRaisesRegex(ValueError, "Incomplete app"):
            self.harvest()

    def test_linked_payload_is_rejected(self):
        (self.app / "other.exe").hardlink_to(self.app / build["WORKER"])
        with self.assertRaisesRegex(ValueError, "private regular file"):
            self.harvest()

    def test_verifier_must_be_external_and_pinned_before_execution(self):
        inspector = self.root / "inspector.exe"
        inspector.write_bytes(b"fixture")
        record = self.root / "record.json"
        record.write_text(json.dumps(dict(schema="variant1.installation-stage.v1", status="staged",
            platform="windows", arch="x86_64", desktop_verified=True,
            tree_sha256="a" * 64, host_sha256="b" * 64)))
        with patch("subprocess.run") as launch:
            for host in (self.app / build["HOST"], inspector):
                with self.assertRaises(ValueError):
                    build["verify"](self.app, record, host, "b" * 64, "a" * 64)
            launch.assert_not_called()


if __name__ == "__main__":
    unittest.main()
