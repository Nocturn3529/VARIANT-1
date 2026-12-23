"""Exercise a unique pair of test MSIs on Windows x64 without using a real VARIANT profile."""

import argparse
import ctypes
from ctypes import wintypes as win
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def require(ok, message):
    if not ok:
        raise AssertionError(message)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def msi(name, *types, result=win.UINT):
    fn = getattr(ctypes.WinDLL("msi"), "Msi" + name)
    fn.argtypes = types
    fn.restype = result
    return fn


def product(code, field):
    read = msi("GetProductInfoW", win.LPCWSTR, win.LPCWSTR, win.LPWSTR, ctypes.POINTER(win.DWORD))
    buffer = ctypes.create_unicode_buffer(32768)
    length = win.DWORD(len(buffer))
    require(read(code, field, buffer, ctypes.byref(length)) == 0, f"Cannot read {field}")
    return buffer.value


def product_state(code):
    return msi("QueryProductStateW", win.LPCWSTR, result=ctypes.c_int)(code)


def verification_failed(log):
    data = log.read_bytes()
    text = data.decode("utf-16" if data.startswith(b"\xff\xfe") else "mbcs", errors="replace")
    return any("VerifyNativePayload" in line and "returned actual error code 1 " in line
               for line in text.splitlines())


def known_folder(identifier):
    call = ctypes.WinDLL("shell32").SHGetFolderPathW
    call.argtypes = win.HWND, ctypes.c_int, win.HANDLE, win.DWORD, win.LPWSTR
    call.restype = ctypes.c_long
    path = ctypes.create_unicode_buffer(260)
    require(call(None, identifier, None, 0, path) == 0, "Missing Windows shell folder")
    return Path(path.value)


def installer_ui(msi_file, root, log, interrupt):
    msi("SetInternalUI", win.UINT, win.LPVOID)(2, None)
    require(msi("EnableLogW", win.DWORD, win.LPCWSTR, win.DWORD)(0x3fff, str(log), 0) == 0,
            "Cannot log MSI transaction")
    callback = ctypes.WINFUNCTYPE(ctypes.c_int, win.LPVOID, win.UINT, win.LPCWSTR)
    observed = False
    expected = json.loads(msi_file.with_suffix(".msi.json").read_bytes())["record_sha256"]

    @callback
    def notify(_, message, text):
        nonlocal observed
        if observed or message >> 24 != 10:  # INSTALLMESSAGE_PROGRESS
            return 0
        if interrupt:
            try:
                if digest(root / "installation.json") != expected:
                    return 0
            except OSError:
                return 0
            (log.parent / "in-flight.json").write_text(json.dumps({"record_sha256": expected}))
        observed = True
        return 2  # IDCANCEL

    msi("SetExternalUIW", callback, win.DWORD, win.LPVOID, result=win.LPVOID)(notify, 1 << 10, None)
    rc = msi("InstallProductW", win.LPCWSTR, win.LPCWSTR)(str(msi_file), "REBOOT=ReallySuppress")
    require(observed and rc == 1602, f"Expected a user cancellation, got {rc}")


def shell_links(links):
    command = (
        "$ErrorActionPreference='Stop'; $s=New-Object -ComObject WScript.Shell; "
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; "
        "$items=ConvertFrom-Json -InputObject $env:V1_LINKS; foreach($item in $items) { "
        "$l=$s.CreateShortcut($item); @($l.TargetPath,$l.WorkingDirectory,$l.Arguments) "
        "| ConvertTo-Json -Compress }"
    )
    result = subprocess.run(
        [Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe",
         "-NoProfile", "-NonInteractive", "-Command", command],
        env=dict(os.environ, V1_LINKS=json.dumps(list(map(str, links)))),
        check=True, capture_output=True, encoding="utf-8-sig", timeout=30,
    )
    return [json.loads(row) for row in result.stdout.splitlines()]


class Package:
    def __init__(self, package, checksum, inspector):
        from runpy import run_path

        self.file = package.resolve(strict=True)
        self.inspector = inspector.resolve(strict=True)
        self.info = json.loads(self.file.with_suffix(".msi.json").read_bytes())
        self.id = self.info["test_id"]
        require(self.file.suffix == ".msi" and digest(self.file) == checksum == self.info["msi_sha256"],
                "MSI digest mismatch")
        require(self.id and self.info["schema"] == "variant1.windows-msi.v1",
                "Only uniquely named qualification builds are accepted")
        build = run_path(str(Path(__file__).resolve().parents[2] / "packaging/windows/build-native-windows.py"))
        self.identity = build["identity"](self.info["identity"]["Version"], self.id)
        require(self.identity == self.info["identity"], "Unexpected test identity")
        self.code = "{" + self.identity["ProductCode"] + "}"
        self.stage = self.info["stage"]
        require(digest(self.inspector) == self.stage["host_sha256"], "Independent host mismatch")
        self.base = known_folder(28) / (self.identity["AppName"] + " Desktop")
        self.root = self.base / self.identity["Version"]
        self.app = self.root / "app"
        self.links = [known_folder(i) / (self.identity["AppName"] + ".lnk") for i in (16, 2)]

    def verify(self):
        import winreg

        require(product_state(self.code) == 5, "Missing Windows Installer registration")
        require(product(self.code, "AssignmentType") == "0", "Expected current-user installation")
        require(product(self.code, "InstalledProductName") == self.identity["AppName"], "Unexpected name")
        require(product(self.code, "VersionString") == self.identity["Version"], "Unexpected product version")
        require(self.root.samefile(product(self.code, "InstallLocation")), "Unexpected MSI directory")
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, self.identity["Registry"]) as entry:
            require(self.root.samefile(winreg.QueryValueEx(entry, "InstallLocation")[0]), "Wrong registration")
            require(winreg.QueryValueEx(entry, "Version")[0] == self.stage["version"], "Wrong app version")
        require(all(p.is_file() for p in self.links), "Missing Desktop or Start Menu link")
        actual = shell_links(self.links)
        require(len(actual) == 2, "Could not inspect shortcuts")
        for target, cwd, extra in actual:
            require((self.app / "variant1-desktop.exe").samefile(target)
                    and self.app.samefile(cwd) and not extra, "Incorrect shortcut")
        record = self.root / "installation.json"
        require(digest(record) == self.info["record_sha256"], "Changed installation record")
        require(digest(self.app / "bin/variant1-worker.json") == self.info["worker_manifest_sha256"],
                "Changed worker manifest")
        require(digest(self.inspector) == self.stage["host_sha256"], "Changed inspector")
        result = subprocess.run([self.inspector, "--verify-installation", self.app, "--record", record],
                                capture_output=True, timeout=300, check=True)
        require(json.loads(result.stdout) == dict(self.stage, status="ok",
                schema="variant1.installation-verification.v1"), "Installed tree mismatch")
        return self.stage["tree_sha256"]

    def absent(self):
        import winreg

        require(product_state(self.code) == -1, "MSI registration still present")
        require(not any(os.path.lexists(path) for path in [self.base, *self.links]),
                "Test directory or shortcut still present")
        try:
            key = winreg.OpenKey(winreg.HKEY_CURRENT_USER, self.identity["Registry"])
        except FileNotFoundError:
            return
        with key:
            raise AssertionError("Product key still present")

    def run(self, out, name, action="/i", expected=0):
        require(digest(self.file) == self.info["msi_sha256"], "Package changed")
        if action != "/i":
            require(product_state(self.code) == 5 and self.root.samefile(product(self.code, "InstallLocation")),
                    "Repair and removal require the exact installed test product")
        log = out / (name + ".log")
        require(not log.exists(), "Use a fresh evidence location")
        result = subprocess.run([Path(os.environ["SystemRoot"]) / "System32/msiexec.exe", action,
                                 self.code if action == "/x" else self.file, "/qn", "/norestart",
                                 "/l*v", log], timeout=900)
        require(result.returncode == expected, f"{name} returned {result.returncode}, see {log}")


def run(args):
    if args.startup:
        require(__debug__, "Production desktop checks require Python assertions")
        sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "worker"))
        from tests.production_desktop import rehearse_desktop

    old = Package(args.previous, args.previous_sha256, args.previous_host)
    new = Package(args.candidate, args.candidate_sha256, args.candidate_host)
    require(old.id == new.id and old.code != new.code, "Expected the same unique family and two builds")
    require(tuple(map(int, old.identity["Version"].split("."))) < tuple(map(int, new.identity["Version"].split("."))),
            "Candidate MSI version must be newer")
    require(old.stage["tree_sha256"] != new.stage["tree_sha256"], "Expected distinct payloads")
    out = args.out.resolve()
    require(not out.is_relative_to(new.base), "Store the evidence outside the installation")
    if args.event:
        require(product_state(old.code) == 5 and product_state(new.code) == -1, "Expected the old test MSI")
        installer_ui(new.file, new.root, out / (args.event + ".log"), args.event == "interrupt")
        return
    checks = {}

    def record(name, data):
        checks[name] = data
        report = {"test_id": old.id, "old": old.info["msi_sha256"], "new": new.info["msi_sha256"],
                  "checks": checks}
        (out / "checks.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
        print(name, data, flush=True)

    if args.finish:
        prior = json.loads((out / "checks.json").read_bytes())
        require(prior["old"] == old.info["msi_sha256"] and prior["new"] == new.info["msi_sha256"],
                "Different test pair")
        checks.update(prior["checks"])
        require(checks.get("repair") == new.stage["tree_sha256"] and product_state(old.code) == -1,
                "Expected the repaired candidate and no earlier registration")
        record("after_app_use", new.verify())
    else:
        out.mkdir()
        old.absent()
        new.absent()
        old.run(out, "clean")
        record("clean", old.verify())
        for mode in ("cancel", "interrupt"):
            require(not os.path.lexists(new.root), "Candidate directory exists before upgrade")
            child = subprocess.run([sys.executable, "-IB", *sys.argv, "--event", mode], timeout=900)
            if mode == "cancel":
                require(child.returncode == 0 and product_state(new.code) == -1, "Cancellation failed")
                record("cancel_preserved", old.verify())
            else:
                require(child.returncode == 0 and (out / "in-flight.json").exists(),
                        "No evidence of interrupted publication")
                require(product_state(new.code) == -1, "New product survived interruption")
                record("interrupted_rollback", old.verify())
        require(not os.path.lexists(new.root), "Candidate directory survived interruption")
        new.root.mkdir()
        new.app.mkdir()
        fault = new.app / ("unexpected-" + old.id)
        with fault.open("xb") as stream:
            stream.write(b"foreign test file")
        try:
            new.run(out, "reject", expected=1603)
            require(product_state(new.code) == -1 and product_state(old.code) == 5, "Failed upgrade changed registration")
            require(verification_failed(out / "reject.log"),
                    "Expected the embedded verifier to reject the candidate")
            require(fault.read_bytes() == b"foreign test file", "Foreign file changed")
        finally:
            if fault.is_file() and fault.read_bytes() == b"foreign test file":
                fault.unlink()
                new.app.rmdir()
                new.root.rmdir()
        record("failed_upgrade_rollback", old.verify())
        new.run(out, "upgrade")
        require(product_state(old.code) == -1 and not os.path.lexists(old.root), "Previous product still present")
        record("upgrade", new.verify())
        old.run(out, "downgrade", expected=1603)
        record("downgrade_blocked", new.verify())
        manifest = new.app / "bin/variant1-worker.json"
        manifest.rename(out / "missing-worker.json")
        new.run(out, "repair", "/faums")
        record("repair", new.verify())
        if args.pause:
            return
    new.run(out, "uninstall", "/x")
    old.absent()
    new.absent()
    record("uninstall", True)
    old.run(out, "rollback")
    record("rollback", old.verify())
    old.run(out, "remove", "/x")
    old.absent()
    new.run(out, "clean-candidate")
    record("clean_candidate", new.verify())
    if args.startup:
        with tempfile.TemporaryDirectory(prefix="msi-", dir=out) as temp:
            launches = rehearse_desktop(Path(temp) / "Desktop", new.app / "variant1-desktop.exe",
                                         new.app, new.stage, second_launch=True, first_launch=True)
            record("desktop", launches)
        record("after_startup", new.verify())
    new.run(out, "remove-candidate", "/x")
    old.absent()
    new.absent()
    record("removed", True)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    for side in ("previous", "candidate"):
        cli.add_argument("--" + side, type=Path, required=True)
        cli.add_argument("--" + side + "-sha256", required=True)
        cli.add_argument("--" + side + "-host", type=Path, required=True)
    cli.add_argument("--out", type=Path, required=True)
    cli.add_argument("--startup", action="store_true", help="Exercise the clean candidate on a graphical desktop")
    phases = cli.add_mutually_exclusive_group()
    phases.add_argument("--pause", action="store_true", help="Keep the repaired QA installation for launch checks")
    phases.add_argument("--finish", action="store_true", help="Verify after use, uninstall and rehearse rollback")
    cli.add_argument("--event", choices=("cancel", "interrupt"), help=argparse.SUPPRESS)
    if sys.platform != "win32" or ctypes.sizeof(win.LPVOID) != 8:
        cli.error("Requires Windows x64")
    options = cli.parse_args()
    if options.startup and options.pause:
        cli.error("Use --startup with --finish or a full run")
    run(options)
