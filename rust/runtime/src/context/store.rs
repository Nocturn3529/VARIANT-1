use super::*;
use crate::artifacts::files::regular_or_missing;
use rusqlite::OpenFlags;

impl Service {
    pub(super) fn connection(&self) -> Result<Connection> {
        let directory = Directory::open(&self.root, false)?;
        let name = "session-context.sqlite3";
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = directory.path.join(format!("{name}{suffix}"));
            if regular_or_missing(&path)? {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        path.symlink_metadata()?.nlink() == 1,
                        "shared context database file"
                    );
                }
            }
        }
        let db = Connection::open_with_flags(
            directory.path.join(name),
            OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW
                | OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA temp_store=FILE;")?;
        Ok(db)
    }

    pub(super) fn initialize(&self) -> Result<()> {
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("base.sql"))?;
        for (table, name, kind) in [
            ("context_text", "text_id", "INTEGER"),
            ("context_view", "source_chat_id", "TEXT NOT NULL DEFAULT ''"),
            ("context_view", "child_id", "TEXT NOT NULL DEFAULT ''"),
        ] {
            let present: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
                [table, name],
                |r| r.get(0),
            )?;
            if !present {
                tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {name} {kind}"))?;
            }
        }
        tx.execute_batch(include_str!("schema.sql"))?;
        tx.execute_batch("WITH missing AS MATERIALIZED (
          SELECT text_key,COALESCE((SELECT max(text_id) FROM context_text),0)+row_number() OVER (ORDER BY text_key) AS id
          FROM context_text WHERE text_id IS NULL)
          UPDATE context_text SET text_id=missing.id FROM missing WHERE context_text.text_key=missing.text_key;")?;
        migrate(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn load_view(&self, chat: &str, key: &str) -> Result<View> {
        let (source,child,raw):(String,String,String)=self.connection()?.query_row(
            "SELECT coalesce(nullif(source_chat_id,''),chat_id),child_id,watermarks_json FROM context_view WHERE view_id=? AND chat_id=?",
            [key,chat],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?.context("context view unavailable or outside the calling session")?;
        let watermarks: Value = serde_json::from_str(&raw)?;
        ensure!(
            watermarks.is_object()
                && watermarks
                    .get("source_chat_id")
                    .is_none_or(|v| v == &source)
                && (child.is_empty() == (source == chat)),
            "context view ownership changed"
        );
        Ok(View {
            chat: chat.to_owned(),
            source,
            child,
            id: key.to_owned(),
            watermarks,
        })
    }

    pub(super) fn delete_chat(&self, chat: &str) -> Result<()> {
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO context_tombstone(chat_id,retired_at) VALUES(?,?)",
            params![chat, now()?],
        )?;
        tx.execute(
            "DELETE FROM context_view WHERE chat_id=?1 OR source_chat_id=?1",
            [chat],
        )?;
        for table in [
            "context_canonical_head",
            "context_canonical_latest",
            "context_stream",
            "context_record",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE source_chat_id=?"),
                [chat],
            )?;
        }
        tx.execute("DELETE FROM context_text WHERE NOT EXISTS(SELECT 1 FROM context_record r WHERE r.text_key=context_text.text_key)
             AND NOT EXISTS(SELECT 1 FROM context_source c WHERE c.text_key=context_text.text_key)",[])?;
        tx.commit()?;
        Ok(())
    }
}

pub(super) fn prepare(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TEMP TABLE staged_text(
        text_key TEXT PRIMARY KEY,search_text TEXT NOT NULL,search_folded TEXT NOT NULL) WITHOUT ROWID;
      CREATE TEMP TABLE staged(
        kind TEXT NOT NULL,ordinal INTEGER NOT NULL,source_id TEXT UNIQUE NOT NULL,version TEXT NOT NULL,
        descriptor TEXT NOT NULL,text_key TEXT NOT NULL,PRIMARY KEY(kind,ordinal)) WITHOUT ROWID;")?;
    Ok(())
}

fn stage(db: &Connection, ordinal: usize, record: &Value, key: &str) -> Result<()> {
    let descriptor = serde_json::to_string(record)?;
    db.execute(
        "INSERT INTO staged VALUES(?,?,?,?,?,?)",
        params![
            id(record, "kind")?,
            ordinal,
            text(record, "source_id", 1024)?,
            digest(&descriptor),
            descriptor,
            key
        ],
    )?;
    Ok(())
}

pub(super) fn insert(
    db: &Connection,
    ordinal: usize,
    descriptor: &Value,
    value: &str,
) -> Result<()> {
    let key = digest(value);
    db.execute(
        "INSERT OR IGNORE INTO staged_text VALUES(?,?,?)",
        params![key, value, value.case_fold().collect::<String>()],
    )?;
    stage(db, ordinal, descriptor, &key)
}

fn migrate(db: &Connection) -> Result<()> {
    let mut query=db.prepare("SELECT view_id,coalesce(nullif(source_chat_id,''),chat_id)
        FROM context_view WHERE EXISTS(SELECT 1 FROM context_source c WHERE c.view_id=context_view.view_id)
        ORDER BY created_at,view_id")?;
    let views = query
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if views.is_empty() {
        return Ok(());
    }
    prepare(db)?;
    for (view, owner) in views {
        let mut rows=db.prepare("SELECT source_id,kind,descriptor_json,text_key FROM context_source WHERE view_id=? ORDER BY kind,ordinal")?;
        let mut records = rows.query([&view])?;
        let mut last = String::new();
        let mut ordinal = 0;
        while let Some(row) = records.next()? {
            let kind = row.get_ref(1)?.as_str()?;
            if last != kind {
                last = kind.to_owned();
                ordinal = 0;
            }
            let mut descriptor: Value = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
            ensure!(
                descriptor["kind"] == kind
                    && descriptor["source_id"] == row.get_ref(0)?.as_str()?
                    && matches!(kind, "message" | "cell" | "snapshot"),
                "invalid legacy context record"
            );
            descriptor["source_chat_id"] = owner.clone().into();
            stage(db, ordinal, &descriptor, row.get_ref(3)?.as_str()?)?;
            ordinal += 1;
        }
        publish(db, &view, &owner, "legacy")?;
        db.execute("DELETE FROM context_source WHERE view_id=?", [&view])?;
        db.execute("DELETE FROM staged", [])?;
    }
    Ok(())
}

pub(super) fn publish(db: &Connection, view: &str, source: &str, identity: &str) -> Result<()> {
    db.execute_batch("INSERT INTO context_text(text_key,search_text,search_folded,text_id)
        SELECT t.text_key,t.search_text,t.search_folded,COALESCE((SELECT max(text_id) FROM context_text),0)+row_number() OVER (ORDER BY t.text_key)
        FROM staged_text t WHERE NOT EXISTS(SELECT 1 FROM context_text e WHERE e.text_key=t.text_key);")?;
    db.execute("INSERT INTO context_record(source_chat_id,source_id,kind,version,descriptor_json,text_key)
        SELECT ?,source_id,kind,version,descriptor,text_key FROM staged WHERE 1 ON CONFLICT(source_chat_id,source_id,version) DO NOTHING",[source])?;
    let mut offset = 0usize;
    for (position, kind) in ["message", "cell", "snapshot"].into_iter().enumerate() {
        let count: usize =
            db.query_row("SELECT count(*) FROM staged WHERE kind=?", [kind], |r| {
                r.get(0)
            })?;
        if count == 0 {
            continue;
        }
        let identity = if kind == "message" {
            identity
        } else {
            "native:v1"
        };
        let previous:Option<(String,usize)>=db.query_row("SELECT stream_id,count FROM context_stream WHERE source_chat_id=? AND kind=? AND identity=? ORDER BY rowid DESC LIMIT 1",
            [source,kind,identity],|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
        let target = if let Some((key, n)) = previous {
            let matches:usize=db.query_row(
                "SELECT count(*) FROM staged p JOIN context_member m ON m.ordinal=p.ordinal
                JOIN context_record r ON r.record_id=m.record_id WHERE m.stream_id=? AND r.source_chat_id=? AND p.kind=?
                AND r.kind=p.kind AND r.source_id=p.source_id AND r.version=p.version AND r.text_key=p.text_key",
                params![key,source,kind],|r|r.get(0))?;
            (matches == n.min(count)).then_some((key, n))
        } else {
            None
        };
        let (key, n) = match target {
            Some(bound) => bound,
            None => {
                let key = new_execution_id("stream")?;
                db.execute("INSERT INTO context_stream(stream_id,source_chat_id,kind,identity) VALUES(?,?,?,?)",[&key,source,kind,identity])?;
                (key, 0)
            }
        };
        if n < count {
            let added=db.execute("INSERT INTO context_member(stream_id,ordinal,record_id)
                SELECT ?,p.ordinal,r.record_id FROM staged p JOIN context_record r ON r.source_chat_id=?
                AND r.source_id=p.source_id AND r.version=p.version AND r.kind=p.kind AND r.text_key=p.text_key
                WHERE p.kind=? AND p.ordinal>=?",params![key,source,kind,n])?;
            ensure!(added == count - n, "context membership changed");
            db.execute(
                "UPDATE context_stream SET count=? WHERE stream_id=?",
                params![count, key],
            )?;
        }
        db.execute("INSERT INTO context_view_span(view_id,position,stream_id,count,offset) VALUES(?,?,?,?,?)",params![view,position,key,count,offset])?;
        offset += count;
    }
    Ok(())
}
