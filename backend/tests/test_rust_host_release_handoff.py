"""Prove the production Python startup, Rust trial copy and direct Python rollback."""

from contextlib import contextmanager
import json
from pathlib import Path
import shutil

import psutil
import pytest
from websockets.sync.client import connect

from artifacts import ContentAddressedArtifactStore
from tests import test_rust_host as host
from tests.test_rust_host import BINARY, finish, frame, inventory, loopback_provider, submit, worker_reply
from tests.test_rust_host_catalog_controls import catalog
from tests.test_rust_host_electron_profile import desktop, selected
from tests.test_rust_host_packaged import SUFFIX
from tests.test_rust_host_profile_check import snapshot
from tests.test_rust_host_profile_handoff import review
from tests.test_rust_host_profile_owner import direct
from tests.test_rust_host_profile_transition import check_chat


pytestmark = pytest.mark.skipif(not BINARY, reason="requires a Rust host executable")


def current(ws):
    ws.send('{"type":"chat:sessions"}')
    sid = frame(ws, "chat:sessions")["active_id"]
    ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
    session = frame(ws, "chat:session")["session"]
    assert session["id"] == sid
    return session


@contextmanager
def python_chat(profile):
    with direct(profile):
        data = json.loads((profile / "python.json").read_bytes())
        url = f"ws://127.0.0.1:{data['port']}/ws?token={data['token']}"
        with connect(url, open_timeout=8, close_timeout=2, compression=None, proxy=None,
                     max_size=16 * 1024**2) as ws:
            assert frame(ws, "hello", ready=True).get("service_runtime") != "native"
            yield ws, current(ws)


@contextmanager
def use_host(binary, package):
    with pytest.MonkeyPatch.context() as patch:
        if package:
            environment = host.environment

            def installed(path, owner):
                return {**environment(path, owner), "VARIANT1_RUST_PACKAGED": "1"}

            patch.setattr(host, "environment", installed)
            patch.setattr(host, "ROOT", package)
        patch.setattr(host, "BINARY", str(binary))
        yield


@contextmanager
def trial_chat(profile, binary, package):
    with use_host(binary, package):
        with host.running(profile, mode="native" if package else "native-trial",
                          packaged_trial=bool(package)) as running:
            assert running.call("GET", "/health").json()["work"]["scheduler_running"] is False
            with running.ws() as ws:
                frame(ws, "hello", service_runtime="native", trial_profile=True)
                yield ws, current(ws)
            running.shutdown()


def turn(ws, sid, ticket, message):
    submit(ws, sid, ticket, message)
    assert finish(ws, sid, ticket) == "Answer from test-A"


def reject_duplicates(ws, sid, *tickets):
    for ticket in tickets:
        submit(ws, sid, ticket, "different request")
        frame(ws, "chat:rejected", ticket_id=ticket, error="submission_ticket_conflict")
    return len(tickets)


@contextmanager
def previous_chat(profile, binary, package):
    with use_host(binary, package):
        with host.running(profile, mode="native") as running:
            assert running.call("GET", "/health").json()["work"]["scheduler_running"] is True
            with running.ws() as ws:
                frame(ws, "hello", service_runtime="native", trial_profile=False)
                yield ws, current(ws)
            running.shutdown()


def cell(effect, sid, frozen):
    return {"code": (
        f"import sys\nassert bool(getattr(sys, 'frozen', False)) is {frozen}\n"
        f"assert session.status()['chat_id'] == {sid!r}\n"
        f"with open({str(effect)!r}, 'a') as f: f.write('x')\nprint(6 * 7)"
    )}


def checked_worker(ws, provider, package):
    result = worker_reply(provider)
    assert result["status"] == "ok" and result["text"].strip() == "42"
    row, = inventory(ws)
    worker = psutil.Process(row["pid"])
    if package:
        assert Path(worker.exe()).samefile(package / "bin" / ("variant1-worker" + SUFFIX))
    return worker


def rehearse_interrupted_install(home, package, inspector, interrupt_and_restore):
    binary = package / "bin" / ("variant1-host" + SUFFIX)
    assert inspector.is_file() and not inspector.is_relative_to(package)
    profile = desktop(home / "Installed profile")
    backup = home / "Before interruption"
    marker = home / "one-time-effect"
    prompt = "Before interrupted update"
    with loopback_provider(home) as provider:
        shutil.copytree(home / "config", profile / "config")
        with previous_chat(profile, binary, package) as (ws, session):
            sid = session["id"]
            check_chat(session, sid, [])
            provider.tool = cell(marker, sid, True)
            turn(ws, sid, "before", prompt)
            provider.tool = None
            worker = checked_worker(ws, provider, package)
        assert not worker.is_running() and marker.read_bytes() == b"x"
        assert len(provider.calls) == 2
        saved = ContentAddressedArtifactStore(str(profile / "data/astb/artifacts")).put_bytes(
            b"retained before interruption", scope="chat:" + sid, kind="attachment", media_type="text/plain"
        )
        copied = selected(inspector, profile, "copy", backup)
        original, untouched = snapshot(profile), snapshot(backup)
        interrupt_and_restore()
        assert snapshot(profile) == original
        verified = selected(inspector, profile, "check", "--verify-copy", backup,
                            "--verify-upgrade", "--verify-artifacts")
        assert verified["verified_copy"] == copied["verified_copy"]
        with previous_chat(profile, binary, package) as (ws, session):
            check_chat(session, sid, [prompt])
            assert len(session["messages"]) == 2
            rejected = reject_duplicates(ws, sid, "before")
            assert not inventory(ws)
        assert len(provider.calls) == 2 and marker.read_bytes() == b"x"
        report = selected(inspector, backup, "check", "--verify-history", profile,
                          "--verify-upgrade", "--verify-artifacts")
        assert report["verified_history"]["extended_branches"] == 0
        receipts = report["verified_receipts"]
        assert receipts == {
            "run_settlements": 1, "budget_events": 1, "budget_charges": 1,
            "tool_admissions": 1, "tool_outcomes": 1,
        }
        artifacts = report["verified_artifacts"]
        assert artifacts["status"] == "retained"
        assert artifacts["retained"]["objects"] >= 1 and artifacts["retained"]["grants"] >= 1
        assert report["trial_profile"]["artifact_integrity"]["bytes"] >= saved.bytes
        assert snapshot(backup) == untouched
        return {
            "reopened_previous": True, "messages": len(session["messages"]),
            "provider_calls": len(provider.calls), "cell_executions": marker.stat().st_size,
            "rejected_duplicates": rejected, "verified_receipts": receipts,
            "retained_artifacts": artifacts["retained"], "backup_unchanged": True,
        }


def rehearse(home, package=None, *, previous_host=None, previous_package=None,
             install_candidate=None, restore_previous=None):
    assert not previous_package or previous_host == previous_package / "bin" / ("variant1-host" + SUFFIX)
    assert (install_candidate is None) == (restore_previous is None)
    if install_candidate is not None:
        assert package is not None and package == previous_package

    def previous(profile):
        if previous_host is None:
            return python_chat(profile)
        return previous_chat(profile, previous_host, previous_package)

    binary = package / "bin" / ("variant1-host" + SUFFIX) if package else Path(BINARY)
    source = desktop(home / "Previous profile Ω")
    trial = home / "Working copy 東京"
    prior = home / "Before rollback"
    effect = home / "cell-result"
    returned = home / "rollback-cell"
    with loopback_provider(home) as provider:
        shutil.copytree(home / "config", source / "config")
        prompts = ["Before upgrade Ω"]
        with previous(source) as (ws, session):
            sid = session["id"]
            check_chat(session, sid, [])
            assert not provider.calls
            turn(ws, sid, "initial", prompts[0])
        saved = ContentAddressedArtifactStore(str(source / "data/astb/artifacts")).put_bytes(
            b"handoff fixture", scope="chat:" + sid, kind="attachment", media_type="text/plain"
        )
        original = snapshot(source)
        if install_candidate is not None:
            install_candidate()
        assert selected(binary, source, "check", "--verify-upgrade", "--verify-artifacts")["host_locks_verified"]
        copied = selected(binary, source, "copy", trial)
        assert not (trial / "Preferences").exists()
        ready = selected(binary, source, "check", "--verify-copy", trial, "--verify-upgrade", "--verify-artifacts")
        assert ready["verified_copy"] == copied["verified_copy"]
        assert ready["artifact_integrity"]["objects"] >= 1
        with trial_chat(trial, binary, package) as (ws, session):
            check_chat(session, sid, prompts)
            if previous_host is None:
                review(ws, sid, 1)
            else:
                assert catalog(ws)["rebase_required"] is False
            assert len(provider.calls) == 1
            provider.tool = cell(effect, sid, bool(package))
            prompts.append("Run one cell")
            turn(ws, sid, "trial", prompts[-1])
            provider.tool = None
            worker = checked_worker(ws, provider, package)
        assert not worker.is_running()
        assert len(provider.calls) == 3 and effect.read_bytes() == b"x"
        with trial_chat(trial, binary, package) as (ws, session):
            check_chat(session, sid, prompts)
            rejections = reject_duplicates(ws, sid, "initial", "trial")
            assert not inventory(ws)
        after = selected(binary, source, "check", "--verify-history", trial, "--verify-upgrade", "--verify-artifacts")
        assert after["verified_history"]["extended_branches"] == 1
        assert after["verified_receipts"]["run_settlements"] == 1
        assert after["verified_receipts"]["budget_charges"] == 1
        baseline = selected(binary, trial, "copy", prior)
        compared = selected(binary, trial, "check", "--verify-copy", prior, "--verify-upgrade", "--verify-artifacts")
        assert baseline["verified_copy"] == compared["verified_copy"]
        saved_backup = snapshot(prior)
        if restore_previous is not None:
            binary = restore_previous()
            assert binary.is_file() and not binary.is_relative_to(previous_package)
            recovered = selected(binary, trial, "check", "--verify-copy", prior, "--verify-upgrade", "--verify-artifacts")
            assert recovered["verified_copy"] == baseline["verified_copy"]
        with previous(trial) as (ws, session):
            check_chat(session, sid, prompts)
            if previous_host is not None:
                assert catalog(ws)["rebase_required"] is False
            rejections += reject_duplicates(ws, sid, "initial", "trial")
            assert len(provider.calls) == 3
            prompts.append("After rollback")
            if previous_package:
                provider.tool = cell(returned, sid, True)
            turn(ws, sid, "rollback", prompts[-1])
            provider.tool = None
            if previous_package:
                old_worker = checked_worker(ws, provider, previous_package)
        if previous_package:
            assert not old_worker.is_running() and returned.read_bytes() == b"x"
        with previous(trial) as (ws, session):
            check_chat(session, sid, prompts)
            rejections += reject_duplicates(ws, sid, "rollback")
        final = selected(binary, source, "check", "--verify-history", trial, "--verify-upgrade", "--verify-artifacts")
        assert final["verified_history"]["extended_branches"] == 1
        assert final["verified_receipts"] == after["verified_receipts"]
        rollback = selected(binary, prior, "check", "--verify-history", trial, "--verify-upgrade", "--verify-artifacts")
        assert rollback["verified_history"]["extended_branches"] == 1
        assert rollback["verified_receipts"] == {
            "run_settlements": 2, "budget_events": 2, "budget_charges": 2,
            "tool_admissions": 1, "tool_outcomes": 1,
        }
        for report in (after, final, rollback):
            assert report["verified_artifacts"]["status"] == "retained"
            assert report["verified_artifacts"]["retained"]["grants"] >= 1
            assert report["trial_profile"]["artifact_integrity"]["bytes"] >= saved.bytes
            assert saved.sha256 not in json.dumps(report)
        assert snapshot(source) == original
        assert snapshot(prior) == saved_backup
        assert len(provider.calls) == 4 + int(bool(previous_package)) and effect.read_bytes() == b"x"
        if previous_package:
            assert returned.read_bytes() == b"x"
        assert len(session["messages"]) == 6 and rejections == 5
        return {
            "layout": "relocated" if package else "source",
            "turns": len(prompts), "messages": len(session["messages"]),
            "provider_calls": len(provider.calls), "cell_executions": effect.stat().st_size,
            **({"rollback_cell_executions": returned.stat().st_size} if previous_package else {}),
            "rejected_duplicates": rejections, "verified_receipts": rollback["verified_receipts"],
            "original_unchanged": True,
            **({"backup_unchanged": True, "retained_artifacts": rollback["verified_artifacts"]["retained"]}
               if install_candidate is not None else {}),
        }


def test_direct_python_to_native_and_back(tmp_path):
    rehearse(tmp_path)
