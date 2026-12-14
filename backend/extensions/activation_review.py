from __future__ import annotations

import hashlib
import json
from pathlib import Path
import re
import sqlite3

from core_invariants import canonical_json_bytes
from .manifests_v2 import load_extension_manifest, source_manifest


_CHANGED = "Plugin choices changed. Refresh the list and review this version again."


def _revision(db: sqlite3.Connection) -> str:
    digest = hashlib.sha256()
    for query in (
        "SELECT coalesce(max(sequence),0) FROM extension_event_v2",
        "SELECT package_id,package_digest,chat_id,catalog_revision,pinned_at "
        "FROM extension_pin_v2 ORDER BY package_id,chat_id",
        "SELECT package_id,source_digest,chat_id,source_path,mounted_at "
        "FROM extension_dev_mount_v2 ORDER BY package_id,chat_id",
        "SELECT package_id,package_digest,predecessor_digest,catalog_revision,activated_at "
        "FROM extension_activation_v2 ORDER BY package_id",
    ):
        digest.update(query.encode())
        for row in db.execute(query):
            digest.update(canonical_json_bytes(list(row)))
    return digest.hexdigest()


def _item(db: sqlite3.Connection, package_id: str, revision: str) -> dict:
    row = db.execute(
        "SELECT p.version,p.package_digest,coalesce(a.package_digest,''),coalesce(old.version,''),"
        "(SELECT count(*) FROM extension_pin_v2 WHERE package_id=p.package_id),"
        "(SELECT count(*) FROM extension_dev_mount_v2 WHERE package_id=p.package_id) "
        "FROM extension_package_v2 p LEFT JOIN extension_activation_v2 a USING(package_id) "
        "LEFT JOIN extension_package_v2 old ON old.package_id=p.package_id "
        "AND old.package_digest=a.package_digest WHERE p.package_id=? AND p.status='ready' "
        "ORDER BY p.installed_at DESC,p.version DESC LIMIT 1", (package_id,),
    ).fetchone()
    if not row or bool(row[2]) != bool(row[3]):
        raise ValueError(_CHANGED)
    kinds = [kind for kind, in db.execute(
        "SELECT DISTINCT kind FROM extension_contribution_v2 WHERE package_digest=? ORDER BY kind",
        (row[1],),
    )]
    return {
        "schema": "variant1.plugin-activation.v1", "revision": revision,
        "package_id": package_id, "version": row[0], "package_digest": row[1],
        "active_digest": row[2], "active_version": row[3], "pins": row[4],
        "dev_mounts": row[5], "kinds": kinds,
    }


def attach(db: sqlite3.Connection, rows: list[dict]) -> None:
    db.execute("BEGIN")
    revision = _revision(db)
    for row in rows:
        if row["status"] != "ready":
            continue
        item = _item(db, row["package_id"], revision)
        if (any(item[k] != row[k] for k in ("version", "package_digest", "active_digest"))
                or item["kinds"] != row["contribution_kinds"]):
            raise ValueError(_CHANGED)
        row["activation_review"] = item


def validate(db: sqlite3.Connection, package_id: str, expected: dict, enabled: bool) -> str:
    item = _item(db, package_id, _revision(db))
    if canonical_json_bytes(expected) != canonical_json_bytes(item):
        raise ValueError(_CHANGED)
    if enabled and item["active_digest"] == item["package_digest"]:
        raise ValueError(_CHANGED)
    if not enabled and not (item["active_digest"] or item["pins"]):
        raise ValueError(_CHANGED)
    return item["package_digest"]


def verify(db: sqlite3.Connection, root: Path, item: dict, contributions) -> None:
    digest = item["package_digest"]
    if not re.fullmatch("[a-f0-9]{64}", digest):
        raise ValueError(_CHANGED)
    source = root / "packages" / digest / "source"
    if source.resolve(strict=True) != source:
        raise ValueError(_CHANGED)
    files, actual = source_manifest(source)
    if actual != digest:
        raise ValueError(_CHANGED)
    manifest = load_extension_manifest(source)
    raw, stored = db.execute(
        "SELECT manifest_json,source_manifest_json FROM extension_package_v2 "
        "WHERE package_id=? AND package_digest=? AND status='ready'",
        (item["package_id"], digest),
    ).fetchone()
    if (manifest.package_id != item["package_id"] or manifest.version != item["version"]
            or canonical_json_bytes(manifest.to_dict()) != canonical_json_bytes(json.loads(raw))
            or canonical_json_bytes(files) != canonical_json_bytes(json.loads(stored))):
        raise ValueError(_CHANGED)
    expected = sorted(contributions(source, manifest), key=lambda row: (row["kind"], row["id"]))
    recorded = [
        {"kind": kind, "id": name, "descriptor": json.loads(data), "descriptor_digest": sha}
        for kind, name, data, sha in db.execute(
            "SELECT kind,contribution_id,descriptor_json,descriptor_digest "
            "FROM extension_contribution_v2 WHERE package_digest=? ORDER BY kind,contribution_id",
            (digest,),
        )
    ]
    if canonical_json_bytes(recorded) != canonical_json_bytes(expected):
        raise ValueError(_CHANGED)
