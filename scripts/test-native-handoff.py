"""Exercise one upgrade and rollback on each real host layout using synthetic profiles."""

import argparse
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory


ROOT = Path(__file__).resolve().parents[1]


def executable(value):
    path = Path(value)
    if not path.is_absolute() or path.is_symlink() or not path.is_file() or not os.access(path, os.X_OK):
        raise argparse.ArgumentTypeError("supply an absolute path to an executable file")
    return path.resolve(strict=True)


def check_launcher(home, desktop, expected_hash):
    with desktop.open("rb") as stream:
        assert file_digest(stream, "sha256").hexdigest() == expected_hash
    home.mkdir()
    trial = home / "Selected trial Ω"
    configured = home / "Configured profile"
    trial.mkdir()
    configured.mkdir()
    env = {k: os.environ[k] for k in ("SYSTEMROOT", "WINDIR", "LANG", "LC_ALL") if k in os.environ}
    for key in ("HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
                "XDG_CACHE_HOME", "TEMP", "TMP", "TMPDIR"):
        env[key] = str(home)
    env["VARIANT1_NATIVE_DATA_DIR"] = str(configured)

    def state():
        return [(p.stat().st_ino, p.stat().st_mtime_ns, p.stat().st_ctime_ns, list(p.iterdir()))
                for p in (trial, configured)]

    before = state()
    result = subprocess.run([desktop, "--trial-profile", trial], env=env, cwd=home, capture_output=True,
                            stdin=subprocess.DEVNULL, timeout=10)
    assert result.returncode == 1 and b"Trial profile conflicts with VARIANT1_NATIVE_DATA_DIR" in result.stderr
    assert state() == before and not (home / "backend.json").exists()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=executable, required=True)
    parser.add_argument("--worker", type=executable, required=True)
    parser.add_argument("--bundled", type=executable, required=True)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--production-startup", action="store_true",
                        help="also open the production desktop on fresh regular and trial profiles")
    parser.add_argument("--second-launch", action="store_true",
                        help="also verify a second invocation during each production desktop launch")
    parser.add_argument("--managed-browser", action="store_true",
                        help="include this checkout's verified local browser payload in the production package")
    parser.add_argument("--previous-host", type=executable,
                        help="also test a previous native host in this checkout, before and after the trial")
    parser.add_argument("--previous-host-sha256", help="expected digest of the previous native host")
    options = parser.parse_args()
    if (options.previous_host is None) != (options.previous_host_sha256 is None):
        parser.error("supply --previous-host and --previous-host-sha256 together")
    if options.second_launch and not options.production_startup:
        parser.error("--second-launch requires --production-startup")
    if not __debug__ or not sys.flags.isolated:
        parser.error("run with the checkout Python using -IB and assertions enabled")
    if options.out and (not options.out.parent.is_dir() or os.path.lexists(options.out)):
        parser.error("choose a new report filename in an existing directory")
    if len({options.host, options.worker, options.bundled}) != 3:
        parser.error("provide the three distinct local builds")
    desktop = options.bundled.read_bytes()
    if (b"VARIANT1_NATIVE_SETUP" in desktop or b"variant1-host" not in desktop
            or b"variant1-worker" not in desktop):
        parser.error("build the desktop with the bundled feature and without smoke")
    del desktop
    os.environ["VARIANT1_RUST_HOST"] = str(options.host)
    os.environ["VARIANT1_RUST_TEST_WORKER"] = str(options.worker)
    sys.path.insert(0, str(ROOT / "backend"))
    from tests.test_rust_host_native_stage import digest, stage, verify
    from tests.test_rust_host_release_handoff import rehearse

    builds = {"host": options.host, "desktop": options.bundled, "worker": options.worker}
    hashes = {name + "_sha256": digest(path) for name, path in builds.items()}
    assert len(set(hashes.values())) == 3
    if options.previous_host is not None:
        if options.previous_host_sha256 in hashes.values():
            parser.error("provide a previous native host distinct from all current builds")
        if digest(options.previous_host) != options.previous_host_sha256:
            parser.error("previous native host digest mismatch")
    with TemporaryDirectory(prefix="variant1-handoff-") as temporary:
        home = Path(temporary).resolve()
        suffix = ".app" if sys.platform == "darwin" else ""
        original = home / ("Stage" + suffix)
        extra = ("--managed-browser-from", ROOT) if options.managed_browser else ()
        staged = stage(home, options.bundled, options.worker, original, 0, *extra)
        assert staged["status"] == "staged" and staged["desktop_verified"] is True
        assert ("managed_browser_sha256" in staged) == options.managed_browser
        if options.managed_browser:
            browser = staged["managed_browser_sha256"]
            assert len(browser) == 64 and bytes.fromhex(browser).hex() == browser
        for key, expected in hashes.items():
            assert staged[key] == expected
        record = home / "stage.json"
        record.write_text(json.dumps(staged), encoding="utf-8")
        moved = original.rename(home / ("Moved Ω" + suffix))
        expected = {**staged, "schema": "variant1.installation-verification.v1", "status": "ok"}
        assert verify(home, moved, record) == expected
        package = moved / "Contents/Resources" if suffix else moved
        assert not (package / "backend").exists()
        ui = moved / "Contents/MacOS" if suffix else moved
        launcher = ui / ("variant1-desktop.exe" if os.name == "nt" else "variant1-desktop")
        check_launcher(home / "Launch", launcher, hashes["desktop_sha256"])
        starts = None
        if options.production_startup:
            from tests.production_desktop import rehearse_desktop
            starts = rehearse_desktop(home / "Desktop", launcher, package, staged, second_launch=options.second_launch)
            assert verify(home, moved, record) == expected
        results = []
        previous = []
        for name, root in (("source", None), ("relocated", package)):
            working = home / name
            working.mkdir()
            results.append(rehearse(working, root))
            if options.previous_host is not None:
                assert digest(options.previous_host) == options.previous_host_sha256
                earlier = home / ("Previous native " + name)
                earlier.mkdir()
                previous.append(rehearse(earlier, root, previous_host=options.previous_host))
                assert digest(options.previous_host) == options.previous_host_sha256
        assert verify(home, moved, record) == expected
        assert hashes == {name + "_sha256": digest(path) for name, path in builds.items()}
    report = {"schema": "variant1.native-handoff.v1", "staged": staged, "runs": results,
              "desktop_check": "conflicting_profiles_refused"}
    if previous:
        report["previous_native"] = {"host_sha256": options.previous_host_sha256, "runs": previous}
    if starts is not None:
        report["desktop_starts"] = starts
    raw = (json.dumps(report, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    if options.out:
        with options.out.open("xb") as output:
            output.write(raw)
        print(json.dumps({"runs": len(results) + len(previous), "sha256": sha256(raw).hexdigest()}))
    else:
        sys.stdout.buffer.write(raw)


if __name__ == "__main__":
    main()
