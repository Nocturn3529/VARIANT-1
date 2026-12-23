"""A context index belongs only to its profile, including on legacy reopen."""

from contextlib import closing
import os
import sqlite3

import pytest

from external_context import SessionContextService
from tests.test_rust_host import BINARY, Host
from tests.test_rust_host_profile_check import check


def service(path):
    return SessionContextService(
        database_path=str(path), sessions=None, kernel=None, artifacts=None, runtimes=None
    )


def alias(tmp_path, path, kind):
    marker = tmp_path / "private-sentinel"
    marker.touch()
    if kind == "symlink":
        try:
            path.symlink_to(marker)
        except PermissionError as exc:
            pytest.skip(f"cannot create a disposable symlink: {exc}")
    else:
        os.link(marker, path)
    return marker


@pytest.mark.parametrize("suffix", ["", "-shm", "-wal", "-journal"])
@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
def test_python_checks_context_ownership_on_open_and_reopen(tmp_path, suffix, kind):
    path = tmp_path / "data" / "session-context.sqlite3"
    reader = service(path)
    if not suffix:
        path.unlink()
    target = path.with_name(path.name + suffix)
    marker = alias(tmp_path, target, kind)
    original = path.read_bytes()
    with pytest.raises(ValueError, match="storage file"):
        service(path)
    with pytest.raises(ValueError, match="storage file"):
        reader.delete_chat("absent")
    assert marker.read_bytes() == b"" and marker.samefile(target)
    assert path.read_bytes() == original


def test_python_rejects_a_linked_parent_before_creating_an_index(tmp_path):
    target = tmp_path / "untouched"
    target.mkdir()
    try:
        (tmp_path / "link").symlink_to(target, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"cannot create a disposable symlink: {exc}")
    with pytest.raises(ValueError, match="storage directory"):
        service(tmp_path / "link" / "nested" / "session-context.sqlite3")
    assert not list(target.iterdir())


@pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
@pytest.mark.parametrize("mode", ["native", "native-trial"])
@pytest.mark.parametrize("suffix", ["", "-shm", "-wal", "-journal"])
@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
def test_live_context_index_and_stopped_profile_reject_aliases(tmp_path, mode, suffix, kind):
    profile = tmp_path / "profile"
    data = profile / "data"
    data.mkdir(parents=True)
    (profile / "config").mkdir()
    (profile / "config/llm_config.json").write_text("{}")
    path = data / "session-context.sqlite3"
    if suffix:
        service(path)
    target = path.with_name(path.name + suffix)
    marker = alias(tmp_path, target, kind)
    original = path.read_bytes()
    assert check(profile, blocked=True)["reason"] == "check_context_store"
    host = Host(profile, None, mode)
    try:
        assert host.proc.wait(timeout=15) != 0
        assert "storage file" in host.log.read_text(errors="replace")
        assert marker.read_bytes() == b"" and marker.samefile(target)
        assert path.read_bytes() == original
    finally:
        host.close()


@pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
def test_profile_rehearses_a_legacy_context_only_in_the_copy(tmp_path):
    (tmp_path / "config").mkdir()
    (tmp_path / "config/llm_config.json").write_text("{}")
    (tmp_path / "data").mkdir()
    path = tmp_path / "data/session-context.sqlite3"
    with closing(sqlite3.connect(path)) as db:
        db.executescript("""
            CREATE TABLE context_view(view_id TEXT PRIMARY KEY,chat_id TEXT,watermarks_json TEXT,created_at REAL);
            CREATE TABLE context_text(text_key TEXT PRIMARY KEY,search_text TEXT,search_folded TEXT);
            CREATE TABLE context_source(view_id TEXT,ordinal INTEGER,source_id TEXT,kind TEXT,
                descriptor_json TEXT,text_key TEXT, PRIMARY KEY(view_id,source_id));
            INSERT INTO context_view VALUES('view','chat','{}',1);
            INSERT INTO context_text VALUES('key','private-sentinel','private-sentinel');
            INSERT INTO context_source VALUES('view',0,'m1','message','{"source_id":"m1","kind":"message"}','key');
        """)
    report = check(tmp_path, upgrade=True)
    assert report["stores"]["context"] == {"views": 1, "legacy_sources": 1}
    assert report["verified_upgrades"] == ["context"]
    with closing(sqlite3.connect(path)) as db:
        db.executescript("""
            CREATE TRIGGER alter_source AFTER DELETE ON context_source BEGIN
                UPDATE context_record SET descriptor_json='{}';
            END;
        """)
    assert check(tmp_path, blocked=True, upgrade=True)["reason"] == "context_upgrade_failed"
    assert check(tmp_path)["stores"]["context"]["legacy_sources"] == 1


@pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
def test_profile_rehearses_the_python_index_and_rejects_a_missing_source(tmp_path):
    (tmp_path / "config").mkdir()
    (tmp_path / "config/llm_config.json").write_text("{}")
    path = tmp_path / "data/session-context.sqlite3"
    with service(path)._connect() as db:
        db.execute("INSERT INTO context_view(view_id,chat_id,watermarks_json,created_at) VALUES('private-sentinel','chat','{}',1)")
    assert check(tmp_path, upgrade=True)["stores"]["context"] == {"views": 1, "legacy_sources": 0}
    with closing(sqlite3.connect(path)) as db:
        db.execute("DROP TABLE context_source")
        db.commit()
    assert check(tmp_path, blocked=True)["reason"] == "check_context_store"
