"""POSIX worker retirement can run at the same time as a resource sample."""

import os
from types import SimpleNamespace

import psutil
import pytest

from process_tree import OwnedProcessTree


pytestmark = pytest.mark.skipif(os.name == "nt", reason="POSIX process groups")


@pytest.fixture
def owner(monkeypatch):
    tree = OwnedProcessTree()
    groups = {101: 101, 102: 101, 103: 101, 104: 104, 106: 101}

    def group(pid):
        if pid not in groups:
            raise ProcessLookupError
        return groups[pid]

    monkeypatch.setattr(os, "getpgid", group)
    monkeypatch.setattr(os, "killpg", lambda *_: pytest.fail("read-only snapshot"))
    monkeypatch.setattr(psutil, "pids", lambda: [101, 102, 103, 104, 105, 106])
    tree.assign_pid(101)
    return tree


def test_concurrent_resource_snapshot_cannot_erase_retirement_status(owner, monkeypatch):
    cached = {pid: SimpleNamespace(pid=pid) for pid in psutil.pids()}
    statuses = {101: psutil.STATUS_RUNNING, 102: psutil.STATUS_ZOMBIE, 103: psutil.STATUS_SLEEPING}
    checked = []

    def sample(attrs):
        for pid, proc in cached.items():
            proc.info = {"pid": pid}
            if "status" in attrs:
                proc.info["status"] = statuses.get(pid)
                owner.member_pids()
            yield proc

    def process(pid):
        checked.append(pid)
        if pid == 106:
            raise psutil.NoSuchProcess(pid)
        return SimpleNamespace(status=lambda: statuses[pid])

    monkeypatch.setattr(psutil, "process_iter", sample)
    monkeypatch.setattr(psutil, "Process", process)
    assert owner.member_pids() == [101, 102, 103, 106]
    assert owner.active_process_count() == 2
    assert checked == [101, 102, 103, 106]


def test_inaccessible_owned_member_still_prevents_successful_retirement(owner, monkeypatch):
    def denied(pid):
        raise psutil.AccessDenied(pid)

    monkeypatch.setattr(psutil, "Process", denied)
    assert owner.active_process_count() == 4
