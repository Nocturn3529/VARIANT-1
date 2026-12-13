use super::{digest, sha, MAX_SOURCE};
use crate::artifacts::files::{regular_or_missing, Directory};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const DATABASE: &str = "extensions.sqlite3";

pub(super) fn validate_chat(chat: &str) -> Result<()> {
    ensure!(
        !chat.is_empty() && chat.trim() == chat && !chat.contains('\0'),
        "invalid extension chat"
    );
    Ok(())
}

pub(super) fn check_chat(db: &Connection, chat: &str) -> Result<()> {
    if !chat.is_empty() {
        validate_chat(chat)?;
        ensure!(
            !db.prepare("SELECT 1 FROM extension_retired_chat_v2 WHERE chat_id=?")?
                .exists([chat])?,
            "extension chat is retired"
        );
    }
    Ok(())
}

pub(super) fn retire_chat(db: &Connection, chat: &str) -> Result<()> {
    validate_chat(chat)?;
    db.execute(
        "INSERT INTO extension_retired_chat_v2(chat_id,retired_at) VALUES(?,?) ON CONFLICT(chat_id) DO NOTHING",
        params![chat,super::store::now()],
    )?;
    Ok(())
}

pub(super) fn connect(root: &Path, write: bool) -> Result<Connection> {
    let dir = Directory::open(root, false)?;
    let path = dir.path.join(DATABASE);
    regular_or_missing(&path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        regular_or_missing(&dir.path.join(format!("{DATABASE}{suffix}")))?;
    }
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    Ok(db)
}

pub(crate) fn resolved(root: &Path, kind: &str, chat_id: &str) -> Result<Vec<Value>> {
    if !regular_or_missing(&root.join(DATABASE))? {
        return Ok(Vec::new());
    }
    let mut connection = connect(root, false)?;
    let db = connection.transaction()?;
    if !chat_id.is_empty()
        && db.prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='extension_retired_chat_v2'")?.exists([])?
    {
        check_chat(&db, chat_id)?;
    }
    let mut stmt = db.prepare(
        "WITH selected AS (
          SELECT package_id,package_digest FROM extension_pin_v2 WHERE ?1<>'' AND chat_id=?1
          UNION ALL
          SELECT a.package_id,a.package_digest FROM extension_activation_v2 AS a
          WHERE NOT EXISTS (SELECT 1 FROM extension_pin_v2 p WHERE ?1<>'' AND p.chat_id=?1 AND p.package_id=a.package_id)
        )
        SELECT p.package_id,p.name,p.version,p.package_digest,p.manifest_json,
               c.kind,c.contribution_id,c.descriptor_json,c.descriptor_digest
        FROM selected AS s JOIN extension_package_v2 p USING(package_id,package_digest)
          JOIN extension_contribution_v2 c USING(package_digest)
        WHERE p.status='ready' AND (?2='' OR c.kind=?2)
        ORDER BY c.kind,c.contribution_id,p.package_id"
    )?;
    let mut cursor = stmt.query(params![chat_id, kind])?;
    let mut result = Vec::new();
    while let Some(row) = cursor.next()? {
        let column = |n: usize| row.get::<_, String>(n);
        let manifest: Value = serde_json::from_str(&column(4)?)?;
        let descriptor: Value = serde_json::from_str(&column(7)?)?;
        let descriptor_digest = column(8)?;
        ensure!(
            digest(&descriptor)? == descriptor_digest,
            "extension descriptor digest changed"
        );
        let mut value = json!({
            "package_id":column(0)?,"package_name":column(1)?,"version":column(2)?,
            "package_digest":column(3)?,"kind":column(5)?,"id":column(6)?,
            "descriptor_digest":descriptor_digest
        });
        value["manifest"] = manifest;
        value["descriptor"] = descriptor;
        result.push(value);
    }
    Ok(result)
}

pub(super) fn relative(text: &str) -> Result<PathBuf> {
    let path = PathBuf::from(text.replace('\\', "/"));
    ensure!(
        !text.contains('\0')
            && !(cfg!(windows) && text.contains(':'))
            && path.file_name().is_some()
            && path.components().all(|c| matches!(c, Component::Normal(_))),
        "resource requires a contained relative path"
    );
    Ok(path)
}

pub(super) fn source(root: &Path, package_digest: &str) -> Result<PathBuf> {
    ensure!(
        package_digest.len() == 64 && package_digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid extension digest"
    );
    Ok(root.join("packages").join(package_digest).join("source"))
}

pub(super) fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let dir = Directory::open(path.parent().context("missing resource directory")?, false)?;
    let file = dir.read(path.file_name().context("missing resource name")?)?;
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= limit,
        "extension source exceeds 64 MiB"
    );
    Ok(data)
}

pub(crate) fn resource(root: &Path, row: &Value, resource: &str) -> Result<Value> {
    let revision = row["package_digest"]
        .as_str()
        .context("missing package revision")?;
    let source = source(root, revision)?;
    read_resource(&source, row, resource)
}

pub(super) fn read_resource(source: &Path, row: &Value, resource: &str) -> Result<Value> {
    let descriptor = &row["descriptor"];
    let entry = relative(descriptor["path"].as_str().context("missing skill path")?)?;
    let path = relative(resource)?;
    let key = path.to_string_lossy().replace('\\', "/");
    let item = descriptor["resources"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["path"] == key.as_ref()))
        .context("resource is not in the pinned skill revision")?;
    let file = source
        .join(entry.parent().context("missing skill root")?)
        .join(path);
    let bytes = read(&file, MAX_SOURCE)?;
    ensure!(
        item["sha256"] == sha(&bytes) && item["bytes"] == bytes.len(),
        "immutable skill resource digest changed"
    );
    if file.parent() == Some(source) && key.eq_ignore_ascii_case(super::manifest::MANIFEST) {
        ensure!(
            serde_json::from_slice::<Value>(&bytes)?
                .pointer("/entrypoints/mcp_servers")
                .is_none(),
            "extension server settings are not a skill resource"
        );
    }
    let text = std::str::from_utf8(&bytes).ok();
    Ok(
        json!({"package_id":row["package_id"],"package_digest":row["package_digest"],
        "skill_id":row["id"],"path":key,"sha256":item["sha256"],"bytes":bytes.len(),
        "text":text,"binary":text.is_none()}),
    )
}
