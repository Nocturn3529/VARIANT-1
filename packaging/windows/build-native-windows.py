"""Package a verified Rust application as a per-user Windows x64 MSI."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import uuid
import xml.etree.ElementTree as ET


ROOT = Path(__file__).resolve().parents[2]
WIX = "http://schemas.microsoft.com/wix/2006/wi"
FAMILY = uuid.UUID("a4c5abed-033e-49c3-bde3-a79babe0c60d")
DESKTOP = "variant1-desktop.exe"
HOST = "bin/variant1-host.exe"
WORKER = "bin/variant1-worker.exe"
MANIFEST = "bin/variant1-worker.json"


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def msi_version(value):
    parts = value.split(".")
    require(len(parts) == 3 and len(value) <= 14 and all(
        re.fullmatch(r"0|[1-9][0-9]{0,4}", p) and int(p) <= limit
        for p, limit in zip(parts, (255, 255, 65535))
    ), "Use a numeric Windows Installer version (major.minor.build)")
    return value


def identity(version, test_id):
    msi_version(version)
    if test_id:
        require(re.fullmatch("[a-f0-9]{12}", test_id), "Use a fresh 12-hex-digit test ID")
    family = uuid.uuid5(FAMILY, "test/" + test_id) if test_id else FAMILY
    name = "VARIANT-1 Native" + (" Test " + test_id if test_id else "")
    return {
        "AppName": name, "Version": version, "Family": str(family).upper(),
        "ProductCode": str(uuid.uuid5(family, "msi/" + version)).upper(),
        "Registration": str(uuid.uuid5(family, "registration")).upper(),
        "RecordId": str(uuid.uuid5(family, "record/" + version)).upper(),
        "Registry": "Software\\Nocturn3529\\" + name,
    }


def verify(app, record, verifier, trusted_host, trusted_tree):
    require(app.is_dir() and record.is_file() and verifier.is_file(), "Missing stage, record or host")
    require(not any(p.is_relative_to(app) for p in (record, verifier)), "Use an external host and record")
    require(record.stat().st_size <= 16384, "Oversized stage record")
    stage = json.loads(record.read_bytes())
    require(stage.get("schema") == "variant1.installation-stage.v1"
            and stage.get("status") == "staged" and stage.get("desktop_verified") is True
            and stage.get("arch") == "x86_64" and stage.get("platform") == "windows",
            "Expected a verified Windows x64 stage")
    require(digest(verifier) == trusted_host == stage["host_sha256"]
            and re.fullmatch("[0-9a-f]{64}", trusted_tree) and stage["tree_sha256"] == trusted_tree,
            "The supplied host or tree digest differs")
    result = subprocess.run(
        [verifier, "--verify-installation", app, "--record", record],
        cwd=record.parent, stdin=subprocess.DEVNULL, capture_output=True, timeout=300,
    )
    require(result.returncode == 0 and not result.stderr, "Native installation verification failed")
    require(json.loads(result.stdout) == dict(stage, schema="variant1.installation-verification.v1", status="ok"),
            "Unexpected native verification record")
    worker = json.loads((app / MANIFEST).read_bytes())
    require(worker["contract_sha256"] == stage["worker_contract_sha256"]
            and worker["executable_sha256"] == stage["worker_sha256"] == digest(app / WORKER)
            and worker["runtime_sha256"] == stage["runtime_sha256"],
            "Worker does not match the host contract")
    return stage


def component_id(prefix, relative):
    return prefix + hashlib.sha256(relative.encode("utf-8")).hexdigest()[:40]


def harvest(app, product):
    root = ET.Element("Wix", xmlns=WIX)
    tree = ET.SubElement(ET.SubElement(root, "Fragment"), "DirectoryRef", Id="NativeApp")
    group = ET.SubElement(ET.SubElement(root, "Fragment"), "ComponentGroup", Id="Payload")

    def visit(directory, parent):
        rel = directory.relative_to(app).as_posix()
        entries = sorted(directory.iterdir(), key=lambda p: p.name.casefold())
        names = [p.name.casefold() for p in entries]
        require(len(set(names)) == len(names), "Ambiguous case-insensitive installer path")
        members = "\0".join([rel, *(p.name for p in entries if p.is_file())])
        component = component_id("C", str(product) + "/" + members)
        node = ET.SubElement(parent, "Component", Id=component, Win64="yes",
                             Guid=str(uuid.uuid5(product, "directory/" + members)).upper())
        ET.SubElement(node, "RegistryValue", Root="HKCU", Key="$(var.Registry)", Name=component,
                      Type="string", Value="[ProductCode]", KeyPath="yes")
        ET.SubElement(node, "RemoveFolder", Id="R" + component, On="uninstall")
        ET.SubElement(group, "ComponentRef", Id=component)
        count = 0
        for child in entries:
            require(not child.is_symlink() and not child.is_junction()
                    and not getattr(child.lstat(), "st_file_attributes", 0) & 0x400,
                    "Installer inputs must not be links or reparse points")
            require(child.name.isascii() and not any(c in child.name for c in "$[];"),
                    "Unsupported installer filename")
            relative = child.relative_to(app).as_posix()
            if child.is_dir():
                subdir = ET.SubElement(parent, "Directory", Id=component_id("D", relative), Name=child.name)
                count += visit(child, subdir)
            else:
                require(child.is_file() and child.stat().st_nlink == 1, "Expected a private regular file")
                fid = "NativeDesktop" if relative == DESKTOP else component_id("F", relative)
                file = ET.SubElement(node, "File", Id=fid, Name=child.name,
                                     Source="$(var.Stage)\\" + relative.replace("/", "\\"))
                if child.suffix.lower() in (".exe", ".dll", ".pyd"):
                    file.set("DefaultLanguage", "0")
                count += 1
        if not node.findall("File"):
            ET.SubElement(node, "CreateFolder")
        return count

    count = visit(app, tree)
    require(all((app / f).is_file() for f in (DESKTOP, HOST, WORKER, MANIFEST)), "Incomplete app")
    return ET.ElementTree(root), count


def license_rtf(app):
    license_text = (app / "LICENSE").read_text(encoding="utf-8")
    escaped = re.sub(r"([\\{}])", r"\\\1", license_text).replace("\n", "\\par\n")
    return ("{\\rtf1\\ansi\\deff0 " + escaped + "}").encode("ascii", "replace")


def build(args):
    require(sys.platform == "win32", "Build this MSI on Windows")
    app, host, record, wix = (p.resolve(strict=True) for p in (args.app, args.host, args.record, args.wix))
    output = args.out.absolute()
    require(output.suffix.lower() == ".msi" and output.parent.is_dir()
            and not output.resolve().is_relative_to(app), "Choose an external MSI output")
    receipt = output.with_suffix(".msi.json")
    require(not any(os.path.lexists(p) for p in (output, receipt)), "Choose a new MSI and receipt name")
    info = identity(args.msi_version, args.test_id)
    stage = verify(app, record, host, args.host_sha256, args.tree_sha256)
    require(re.fullmatch("[a-zA-Z0-9.+-]+", stage["version"]), "Invalid application version")
    tree, count = harvest(app, uuid.UUID(info["ProductCode"]))
    tools = [wix / name for name in ("candle.exe", "light.exe", "WixUIExtension.dll")]
    require(all(t.is_file() for t in tools), "Provide the WiX 3.14 binaries directory")
    with tempfile.TemporaryDirectory(prefix="v1msi-", dir=output.parent) as tmp:
        work = Path(tmp)
        tree.write(work / "payload.wxs", encoding="utf-8", xml_declaration=True)
        (work / "license.rtf").write_bytes(license_rtf(app))
        variables = dict(info, Stage=app, AppVersion=stage["version"], Record=record,
                         Verifier=host, License=work / "license.rtf", Icon=ROOT / "assets/branding/icon.ico")
        subprocess.run([tools[0], "-nologo", "-arch", "x64", "-ext", tools[2],
                        *(f"-d{k}={v}" for k, v in variables.items()),
                        ROOT / "packaging/windows/native.wxs", "payload.wxs"], cwd=work, check=True)
        package = work / "application.msi"
        # ICE91 only concerns per-machine installs into user-specific folders.
        subprocess.run([tools[1], "-nologo", "-ext", tools[2], "-cultures:en-us", "-spdb", "-sice:ICE91",
                        "-out", package, "native.wixobj", "payload.wixobj"], cwd=work, check=True)
        require(verify(app, record, host, args.host_sha256, args.tree_sha256) == stage,
                "Stage changed during packaging")
        proof = dict(schema="variant1.windows-msi.v1", identity=info, test_id=args.test_id,
                     stage=stage, files=count, worker_manifest_sha256=digest(app / MANIFEST),
                     record_sha256=digest(record), msi_sha256=digest(package),
                     msi_bytes=package.stat().st_size, tools={p.name: digest(p) for p in tools})
        package.rename(output)
        with receipt.open("x", encoding="utf-8") as stream:
            json.dump(proof, stream, indent=2)
            stream.write("\n")
    return proof


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    for flag in ("app", "host", "record", "wix", "out"):
        cli.add_argument("--" + flag, type=Path, required=True)
    for flag in ("host-sha256", "tree-sha256", "msi-version"):
        cli.add_argument("--" + flag, required=True)
    cli.add_argument("--test-id", default="", help="Isolate a qualification product family and shortcuts")
    print(json.dumps(build(cli.parse_args())))
