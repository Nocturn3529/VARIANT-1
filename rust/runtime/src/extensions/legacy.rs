use super::{digest, manifest, store};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::collections::BTreeSet;

const LEGACY: &[&str] = &[
    "extension_skill_source",
    "extension_skill_usage",
    "extension_skill_proposal",
    "extension_app_source",
    "extension_app_state",
];
const ARCHIVE: &str = "extension_retired_package_v2";
const SELECTED: &str = "package_digest IN (SELECT package_digest FROM temp.legacy_selection)";

fn exists(db: &Connection, name: &str) -> Result<bool> {
    let entry = db
        .query_row(
            "SELECT name,type FROM pragma_table_list WHERE schema='main' AND name=? COLLATE NOCASE",
            [name],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((actual, kind)) = entry else {
        return Ok(false);
    };
    ensure!(
        name == actual && kind == "table",
        "unsafe legacy extension table"
    );
    Ok(true)
}

pub(super) fn check_source(db: &Connection, hash: &str) -> Result<()> {
    ensure!(
        !exists(db, ARCHIVE)?
            || !db
                .prepare("SELECT 1 FROM extension_retired_package_v2 WHERE package_digest=?")?
                .exists([hash])?,
        "this legacy extension revision was retired. Publish a new version before installing"
    );
    Ok(())
}

fn select(db: &Connection, table: &str) -> Result<()> {
    let columns = db
        .prepare("SELECT lower(name) FROM pragma_table_xinfo(?)")?
        .query_map([table], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    ensure!(
        columns.contains("package_id"),
        "legacy extension source has no package identity"
    );
    let optional = |name: &'static str| if columns.contains(name) { name } else { "NULL" };
    let mut inputs = db.prepare(&format!(
        "SELECT DISTINCT package_id,{},{},{} FROM main.{table}",
        optional("package_digest"),
        optional("package_version"),
        optional("version")
    ))?;
    let mut inputs = inputs.query([])?;
    let mut matches = db.prepare(
        "SELECT package_digest,version,manifest_json,source_manifest_json FROM extension_package_v2
         WHERE package_id=?1 AND (?2 IS NULL OR package_digest=?2)
           AND (?3 IS NULL OR version=?3) LIMIT 2",
    )?;
    while let Some(row) = inputs.next()? {
        let id = row.get::<_, String>(0)?;
        let hash = row.get::<_, Option<String>>(1)?;
        let version = row.get::<_, Option<String>>(2)?;
        let alias = row.get::<_, Option<String>>(3)?;
        ensure!(
            manifest::identifier(&id).is_ok()
                && (version.is_none() || alias.is_none() || version == alias),
            "invalid legacy extension identity"
        );
        let version = version.or(alias);
        let mut found = matches.query(params![id, hash, version])?;
        let Some(package) = found.next()? else {
            ensure!(
                !db.prepare(
                    "SELECT 1 FROM extension_package_v2 WHERE package_id=?1 OR package_digest=?2
                     UNION ALL SELECT 1 FROM extension_dev_mount_v2 WHERE package_id=?1 OR source_digest=?2"
                )?.exists(params![id,hash])?,
                "legacy extension identity conflicts with installed revisions"
            );
            continue;
        };
        let hash = package.get::<_, String>(0)?;
        let version = package.get::<_, String>(1)?;
        let metadata: Value = serde_json::from_str(&package.get::<_, String>(2)?)?;
        let files: Value = serde_json::from_str(&package.get::<_, String>(3)?)?;
        ensure!(
            found.next()?.is_none(),
            "legacy extension source matches several revisions. Identify the exact package digest or version"
        );
        ensure!(
            metadata["schema_version"] == 2
                && metadata["id"] == id
                && metadata["version"] == version
                && files.as_array().is_some_and(|items| !items.is_empty())
                && digest(&files)? == hash,
            "legacy extension package metadata does not match its identity"
        );
        db.execute(
            "INSERT INTO temp.legacy_selection VALUES(?,?) ON CONFLICT(package_digest) DO NOTHING",
            params![id, hash],
        )?;
    }
    Ok(())
}

fn archive(
    db: &Connection,
    table: &str,
    destination: &str,
    selection: &str,
    mutation: &str,
) -> Result<()> {
    let rows = format!("SELECT * FROM main.{table} WHERE {selection}");
    db.execute_batch(&format!("CREATE TABLE main.{destination} AS {rows}"))?;
    let copies = format!("SELECT * FROM main.{destination}");
    let count: u64 = db.query_row(
        &format!("SELECT count(*) FROM main.{destination}"),
        [],
        |r| r.get(0),
    )?;
    ensure!(
        !db.prepare(&format!("{rows} EXCEPT {copies}"))?.exists([])?
            && !db.prepare(&format!("{copies} EXCEPT {rows}"))?.exists([])?,
        "legacy extension archive verification failed"
    );
    let before = db.total_changes();
    let changed = db.execute(&format!("{mutation} WHERE {selection}"), [])?;
    ensure!(
        changed as u64 == count
            && db.total_changes() - before == count
            && !db.prepare(&rows)?.exists([])?,
        "unexpected changes while archiving legacy extensions"
    );
    Ok(())
}

fn validate_grants(db: &Connection) -> Result<()> {
    ensure!(
        !db.prepare(
            "SELECT 1 FROM (
                SELECT package_id,package_digest FROM extension_activation_v2
                UNION ALL SELECT package_id,package_digest FROM extension_pin_v2
            ) AS grant_row LEFT JOIN extension_package_v2 p USING(package_id,package_digest)
            WHERE p.package_id IS NULL
            UNION ALL SELECT 1 FROM extension_dev_mount_v2 m
                JOIN temp.legacy_selection s ON s.package_digest=m.source_digest
                WHERE s.package_id<>m.package_id
            UNION ALL SELECT 1 FROM extension_activation_v2 a
                JOIN temp.legacy_selection s ON s.package_digest=a.predecessor_digest
                WHERE s.package_id<>a.package_id"
        )?
        .exists([])?,
        "extension grants do not match the installed packages"
    );
    Ok(())
}

fn retire_packages(db: &Connection) -> Result<()> {
    for (name, selection) in [
        ("activation", SELECTED),
        ("pin", SELECTED),
        (
            "dev_mount",
            "source_digest IN (SELECT package_digest FROM temp.legacy_selection)",
        ),
        ("contribution", SELECTED),
    ] {
        archive(
            db,
            &format!("extension_{name}_v2"),
            &format!("extension_retired_{name}_v2"),
            selection,
            &format!("DELETE FROM main.extension_{name}_v2"),
        )?;
    }
    archive(
        db,
        "extension_activation_v2",
        "extension_retired_predecessor_v2",
        "predecessor_digest IN (SELECT package_digest FROM temp.legacy_selection)",
        "UPDATE main.extension_activation_v2 SET predecessor_digest=''",
    )?;
    archive(
        db,
        "extension_package_v2",
        ARCHIVE,
        SELECTED,
        "DELETE FROM main.extension_package_v2",
    )?;
    db.execute_batch("CREATE UNIQUE INDEX extension_retired_digest_v2 ON extension_retired_package_v2(package_digest)")?;
    store::validate_dependencies(db)?;
    Ok(())
}

fn validate_archive(db: &Connection) -> Result<()> {
    if exists(db, ARCHIVE)? {
        ensure!(
            !db.prepare(
                "SELECT 1 FROM extension_retired_package_v2 r JOIN (
                    SELECT package_digest FROM extension_package_v2
                    UNION ALL SELECT package_digest FROM extension_activation_v2
                    UNION ALL SELECT package_digest FROM extension_pin_v2
                    UNION ALL SELECT package_digest FROM extension_contribution_v2
                    UNION ALL SELECT source_digest FROM extension_dev_mount_v2
                ) AS live USING(package_digest)"
            )?.exists([])?,
            "an archived extension revision is present in the live catalog. Resolve the conflicting grants before opening"
        );
    }
    Ok(())
}

pub(super) fn has_sources(db: &Connection) -> Result<bool> {
    for table in LEGACY {
        if exists(db, table)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn retire(db: &Connection) -> Result<()> {
    validate_archive(db)?;
    let mut tables = Vec::new();
    for &table in LEGACY {
        if exists(db, table)? {
            tables.push(table);
        }
    }
    if tables.is_empty() {
        return Ok(());
    }
    db.execute_batch(
        "CREATE TEMP TABLE legacy_selection(package_id TEXT NOT NULL, package_digest TEXT PRIMARY KEY);
         CREATE TEMP TABLE live_extension_schema AS SELECT type,name,sql FROM main.sqlite_schema
            WHERE tbl_name GLOB 'extension_*_v2';"
    )?;
    for &table in &tables {
        if table.ends_with("_source") {
            select(db, table)?;
        }
    }
    validate_grants(db)?;
    if db
        .prepare("SELECT 1 FROM temp.legacy_selection")?
        .exists([])?
    {
        retire_packages(db)?;
    }
    for table in tables {
        db.execute_batch(&format!(
            "ALTER TABLE main.{table} RENAME TO retired_{table}"
        ))?;
    }
    let before = db.total_changes();
    store::revision(db)?;
    ensure!(
        db.total_changes() == before + 1
            && !db.prepare("PRAGMA foreign_key_check")?.exists([])?
            && !db.prepare("SELECT * FROM temp.live_extension_schema EXCEPT SELECT type,name,sql FROM main.sqlite_schema")?.exists([])?,
        "legacy migration would break the extension catalog"
    );
    validate_archive(db)
}
