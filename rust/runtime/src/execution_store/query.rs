use super::*;
use model::{INT_FIELDS, TEXT_FIELDS};
use rusqlite::{params_from_iter, types::Value as Bind};
use std::collections::HashSet;

#[derive(Clone, Copy)]
enum Access<'a> {
    Any,
    Work(&'a Value),
    Chat(&'a str),
}

impl<'a> Access<'a> {
    fn scope(scope: Option<&'a Value>) -> Self {
        scope.map_or(Self::Any, Self::Work)
    }

    fn assert(self, record: &Value) -> Result<()> {
        let owner = &record["owner"];
        let record_scope = &owner["scope"];
        match self {
            Self::Any => {}
            Self::Chat(chat) => {
                let chat = chat.trim();
                ensure!(
                    !chat.is_empty()
                        && record_scope["chat_id"] == chat
                        && (owner["kind"] != "chat" || owner["id"] == chat),
                    "execution record is outside the selected chat"
                );
            }
            Self::Work(supplied) => {
                let caller = normalize_scope(supplied)?;
                for key in TEXT_FIELDS.into_iter().chain(INT_FIELDS) {
                    let pinned = &record_scope[key];
                    ensure!(
                        pinned == "" || pinned == 0 || pinned == &caller[key],
                        "execution record is outside the owning WorkScope"
                    );
                }
            }
        }
        Ok(())
    }

    fn predicate(self, args: &mut Vec<Bind>) -> Result<String> {
        match self {
            Self::Any => Ok("1".into()),
            Self::Chat(chat) => {
                let chat = chat.trim();
                if chat.is_empty() {
                    return Ok("0".into());
                }
                args.push(chat.to_owned().into());
                args.push(chat.to_owned().into());
                Ok(
                    "json_extract(scope_json,'$.chat_id')=? AND (owner_kind!='chat' OR owner_id=?)"
                        .into(),
                )
            }
            Self::Work(supplied) => {
                let requested = normalize_scope(supplied)?;
                let mut clauses = Vec::new();
                for key in TEXT_FIELDS {
                    clauses.push(format!(
                        "COALESCE(json_extract(scope_json,'$.{key}'),'') IN ('',?)"
                    ));
                    args.push(
                        requested[key]
                            .as_str()
                            .context("invalid scope text")?
                            .to_owned()
                            .into(),
                    );
                }
                for key in INT_FIELDS {
                    clauses.push(format!("(COALESCE(json_extract(scope_json,'$.{key}'),0)=0 OR CAST(json_extract(scope_json,'$.{key}') AS INTEGER)=?)"));
                    args.push(
                        requested[key]
                            .as_i64()
                            .context("invalid scope integer")?
                            .into(),
                    );
                }
                Ok(clauses.join(" AND "))
            }
        }
    }
}

impl ExecutionStore {
    pub fn get(&self, kind: &str, id: &str, scope: Option<&Value>) -> Result<Value> {
        self.lookup(Kind::parse(kind)?, id, Access::scope(scope))
    }

    pub fn get_for_chat(&self, kind: &str, id: &str, chat: &str) -> Result<Value> {
        self.lookup(Kind::parse(kind)?, id, Access::Chat(chat))
    }

    fn lookup(&self, kind: Kind, id: &str, access: Access<'_>) -> Result<Value> {
        let record = self.read(|db| kind.get(db, id))?;
        access.assert(&record)?;
        Ok(record)
    }

    pub fn list(
        &self,
        kind: &str,
        owner_kind: &str,
        owner_id: &str,
        scope: Option<&Value>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        self.records(
            Kind::parse(kind)?,
            owner_kind,
            owner_id,
            Access::scope(scope),
            limit,
        )
    }

    pub fn list_for_chat(&self, kind: &str, chat: &str, limit: usize) -> Result<Vec<Value>> {
        self.records(Kind::parse(kind)?, "", "", Access::Chat(chat), limit)
    }

    fn records(
        &self,
        kind: Kind,
        owner_kind: &str,
        owner_id: &str,
        access: Access<'_>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        let mut args = Vec::new();
        let mut predicate = access.predicate(&mut args)?;
        for (column, value) in [("owner_kind", owner_kind), ("owner_id", owner_id)] {
            if !value.is_empty() {
                predicate.push_str(&format!(" AND {column}=?"));
                args.push(value.to_owned().into());
            }
        }
        args.push((limit.clamp(1, 1000) as i64).into());
        self.read(|db| {
            let mut stmt = db.prepare(&format!(
                "SELECT * FROM {} WHERE {predicate} ORDER BY created_at DESC LIMIT ?",
                kind.table()
            ))?;
            let mut rows = stmt.query(params_from_iter(args))?;
            let mut records = Vec::new();
            while let Some(row) = rows.next()? {
                let record = kind.inventory(row)?;
                access.assert(&record)?;
                records.push(record);
            }
            Ok(records)
        })
    }

    pub fn list_events(
        &self,
        kind: &str,
        id: &str,
        after: i64,
        scope: Option<&Value>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        self.events(kind, id, after, Access::scope(scope), limit)
    }

    pub fn list_events_for_chat(&self, chat: &str, after: i64, limit: usize) -> Result<Vec<Value>> {
        self.events("", "", after, Access::Chat(chat), limit)
    }

    fn events(
        &self,
        kind: &str,
        id: &str,
        after: i64,
        access: Access<'_>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        let mut clauses = vec![String::from("sequence>?")];
        let mut args = vec![Bind::Integer(after.max(0))];
        for (column, value) in [("entity_kind", kind), ("entity_id", id)] {
            if !value.is_empty() {
                clauses.push(format!("{column}=?"));
                args.push(value.to_owned().into());
            }
        }
        if !matches!(access, Access::Any) {
            let mut visibility = Vec::new();
            for k in [Kind::Terminal, Kind::Process] {
                let rule = access.predicate(&mut args)?;
                visibility.push(format!("(entity_kind='{}' AND EXISTS (SELECT 1 FROM {} WHERE {}=entity_id AND {rule}))", k.name(), k.table(), k.key()));
            }
            clauses.push(format!("({})", visibility.join(" OR ")));
        }
        args.push((limit.clamp(1, 1000) as i64).into());
        self.read(|db| {
            let sql = format!("SELECT * FROM execution_event WHERE {} ORDER BY sequence LIMIT ?", clauses.join(" AND "));
            let mut stmt = db.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(args))?;
            let mut events = Vec::new();
            while let Some(row) = rows.next()? {
                events.push(json!({
                    "schema":"variant1.execution-event.v1","sequence":row.get::<_,i64>("sequence")?,
                    "event_id":row.get::<_,String>("event_id")?,
                    "entity":{"kind":row.get::<_,String>("entity_kind")?,"id":row.get::<_,String>("entity_id")?},
                    "type":row.get::<_,String>("event_type")?, "revision":row.get::<_,i64>("revision")?,
                    "payload":object(row,"payload_json")?, "created_at":row.get::<_,f64>("created_at")?
                }));
            }
            Ok(events)
        })
    }

    pub fn input_receipts(&self, kind: &str, id: &str) -> Result<Vec<Value>> {
        Kind::parse(kind)?;
        self.read(|db| Self::recent_inputs(db, kind, id, 16))
    }

    pub(super) fn recent_inputs(
        db: &Connection,
        kind: &str,
        id: &str,
        limit: usize,
    ) -> Result<Vec<Value>> {
        let mut stmt = db.prepare(
            "SELECT payload_json FROM execution_event WHERE entity_kind=? AND entity_id=?
                AND event_type LIKE ? ORDER BY sequence DESC LIMIT 128",
        )?;
        let mut rows = stmt.query(params![kind, id, format!("{kind}.input_%")])?;
        let mut seen = HashSet::new();
        let mut receipts = Vec::new();
        while let Some(row) = rows.next()? {
            let value = object(row, "payload_json")?;
            if let Some(key) = value["write_id"].as_str().filter(|s| !s.is_empty()) {
                if seen.insert(key.to_owned()) {
                    receipts.push(value);
                    if receipts.len() == limit {
                        break;
                    }
                }
            }
        }
        Ok(receipts)
    }

    pub fn live_ids_for_chat(&self, chat: &str) -> Result<(Vec<String>, Vec<String>)> {
        let chat = chat.trim();
        if chat.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        self.read(|db| {
            let ids = |kind: Kind| -> Result<Vec<String>> {
                let key = kind.key();
                let mut stmt = db.prepare(&format!(
                    "SELECT {key} FROM {} WHERE state IN {}
                    AND json_extract(scope_json,'$.chat_id')=? ORDER BY {key}",
                    kind.table(),
                    kind.live_states()
                ))?;
                let rows = stmt.query_map([chat], |r| r.get::<_, String>(0))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            };
            Ok((ids(Kind::Terminal)?, ids(Kind::Process)?))
        })
    }
}
