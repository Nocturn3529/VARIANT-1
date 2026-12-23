mod content;
pub(super) use content::{compare, summary, Verified};

use super::{child, history, rehearsal, stores::require, Check, Directory};
use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::json;
use variant1_runtime::artifacts::ArtifactStore;

fn present(db: &Connection, table: &str) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 FROM sqlite_schema WHERE name=? COLLATE NOCASE")?
        .exists([table])?)
}

fn count(db: &Connection, table: &str, columns: &str, key: &[&str]) -> Result<u64> {
    if table != "artifact_grant" && !present(db, table)? {
        return Ok(0);
    }
    require(db, &[table])?;
    let keys = db
        .prepare("SELECT name FROM pragma_table_info(?) WHERE pk>0 ORDER BY pk")?
        .query_map([table], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(keys == key, "unrecognized artifact key");
    db.prepare(&format!("SELECT {columns} FROM {table}"))?;
    Ok(db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
}

const GRANT: &str = "scope,ref,sha256,bytes,media_type,kind,created_at";
const OBJECT: &str = "ref,sha256,bytes,media_type,kind,created_at";
const SEMANTIC_KEY: &[&str] = &["scope", "ref", "media_type", "kind"];

impl Check {
    pub(super) fn artifact_inventory(&mut self, data: &Directory) -> Result<()> {
        self.step = "check_artifact_store";
        let Some(astb) = child(data, "astb")? else {
            return Ok(());
        };
        let Some(folder) = child(&astb, "artifacts")? else {
            return Ok(());
        };
        let Some(db) = self.open_inventory(&folder, "artifact-grants.sqlite3")? else {
            return Ok(());
        };
        let grants = count(&db, "artifact_grant", GRANT, &["scope", "ref"])?;
        let objects = count(&db, "artifact_object", OBJECT, &["ref"])?;
        let semantic = count(&db, "artifact_semantic_grant", GRANT, SEMANTIC_KEY)?;
        let retired = count(
            &db,
            "artifact_retired_scope",
            "scope,retired_at",
            &["scope"],
        )?;
        if self.verify_upgrade || self.verify_artifacts {
            self.step = rehearsal::failure("artifacts");
            let (_, copy) = rehearsal::verify(&db, "artifacts")?;
            if self.verify_artifacts {
                self.step = "artifact_content_unverified";
                self.artifacts = Some(content::verify(&folder, db, &copy)?);
            }
        }
        self.stores.insert("artifacts".to_owned(), json!({
            "objects":objects, "grants":grants, "semantic_grants":semantic, "retired_scopes":retired
        }));
        Ok(())
    }
}

pub(super) fn rehearse(source: &Connection, copy: &mut Connection) -> Result<()> {
    let mut expected = Vec::new();
    for (table, columns, key) in [
        ("artifact_object", "ref", &["ref"][..]),
        (
            "artifact_semantic_grant",
            "scope,ref,media_type,kind",
            SEMANTIC_KEY,
        ),
    ] {
        let existed = present(source, table)?;
        let keys = if existed {
            format!("SELECT {columns} FROM artifact_grant UNION SELECT {columns} FROM {table}")
        } else {
            format!("SELECT DISTINCT {columns} FROM artifact_grant")
        };
        let rows: u64 =
            source.query_row(&format!("SELECT count(*) FROM ({keys})"), [], |r| r.get(0))?;
        expected.push((table, key, existed, rows));
    }
    ArtifactStore::verify_upgrade(copy)?;
    rehearsal::unchanged(
        source,
        copy,
        "SELECT * FROM artifact_grant ORDER BY scope,ref",
    )?;
    let retired = "SELECT * FROM artifact_retired_scope ORDER BY scope";
    if present(source, "artifact_retired_scope")? {
        rehearsal::unchanged(source, copy, retired)?;
    } else {
        ensure!(!copy.prepare(retired)?.exists([])?, "unexpected retirement");
    }
    for (table, key, existed, rows) in expected {
        if existed {
            history::records(source, copy, table, key)?;
        }
        let actual: u64 =
            copy.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
        ensure!(actual == rows, "unexpected artifact records");
    }
    Ok(())
}
