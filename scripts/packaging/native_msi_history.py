"""Compare the candidate with published Windows installers, including previews."""
import hashlib
import json
import re
import subprocess

from native_artifacts import MSI, msi_identity, require


def github(*args):
    return subprocess.run(["gh", "api", *args], check=True, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, timeout=90).stdout


def version_key(version):
    # The installer author validates the three Windows Installer component ranges.
    return tuple(map(int, version.split(".")))


def published_version(release, read_receipt):
    if release["draft"] is True:
        return None
    require(release["draft"] is False and release["published_at"], "Unclear release status")
    assets = release["assets"]
    names = [asset["name"] for asset in assets]
    if not (set(names) & {"native-windows.json", "windows-verifier.exe", "windows-package.json",
                          "windows-stage.json"} or any(name.lower().endswith(".msi") for name in names)):
        return None

    # Trust the repository's published asset metadata. No installer is downloaded or run.
    require(names.count("windows-package.json") == 1, "Missing or duplicate Windows release receipt")
    receipt = assets[names.index("windows-package.json")]
    require(type(receipt["id"]) is int and receipt["id"] > 0 and receipt["state"] == "uploaded"
            and 0 < receipt["size"] <= 128 * 1024, "Invalid published MSI receipt")
    raw = read_receipt(receipt["id"])
    require(len(raw) == receipt["size"] and receipt["digest"] == "sha256:" + hashlib.sha256(raw).hexdigest(),
            "Published MSI receipt differs from the release digest")
    record = json.loads(raw)
    version = record["identity"]["Version"]
    stage = record["stage"]
    app = stage["version"]
    require(record["schema"] == "variant1.windows-msi.v1" and record["test_id"] == ""
            and stage["schema"] == "variant1.installation-stage.v1" and stage["status"] == "staged"
            and (stage["platform"], stage["arch"]) == ("windows", "x86_64")
            and release["tag_name"] == f"v{app}"
            and isinstance(version, str) and record["identity"] == msi_identity(version),
            "Published MSI tag, family or registration does not match production")
    installers = [asset for asset in assets if asset["name"].lower().endswith(".msi")]
    require(len(installers) == 1 and installers[0]["state"] == "uploaded"
            and installers[0]["name"] == f"VARIANT-1-native-{app}-windows-x64-{version}.msi"
            and installers[0]["size"] == record["msi_bytes"] > 0
            and re.fullmatch("[a-f0-9]{64}", record["msi_sha256"])
            and installers[0]["digest"] == "sha256:" + record["msi_sha256"],
            "Published MSI does not match its receipt")
    return version


def check_history(repository, candidate=MSI):
    require(re.fullmatch(r"[A-Za-z0-9_-]+/[A-Za-z0-9_.-]+", repository), "Expected owner/repository")
    msi_identity(candidate)
    base = f"repos/{repository}/releases"
    pages = json.loads(github("--paginate", "--slurp", f"{base}?per_page=100"))
    require(isinstance(pages, list) and pages and all(isinstance(page, list) for page in pages),
            "Missing published release history")

    def read_receipt(asset_id):
        return github("-H", "Accept: application/octet-stream", f"{base}/assets/{asset_id}")

    versions = [version for page in pages for release in page
                if (version := published_version(release, read_receipt)) is not None]
    if not versions:
        print(f"First published native Windows installer would use {candidate}")
        return
    # Publication order can differ from MSI order, particularly with parallel preview tags.
    highest = max(versions, key=version_key)
    require(version_key(candidate) > version_key(highest),
            f"nativeMsiVersion {candidate} must be higher than published MSI {highest}")
    print(f"Windows MSI {candidate} exceeds published MSI {highest} with unchanged registration")
