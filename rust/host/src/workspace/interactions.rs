use super::{
    events, records,
    store::{clean, encode, fingerprint},
    text, WorkService,
};
use crate::sessions::{id, now};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use unicode_casefold::UnicodeCaseFold;

fn compact(value: &Value) -> String {
    text(value)
        .split(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn label(value: &Value, field: &str, limit: usize) -> Result<String> {
    let s = compact(value);
    ensure!(!s.is_empty(), "ask_user: {field} cannot be empty");
    ensure!(
        s.chars().count() <= limit,
        "ask_user: {field} must be at most {limit} characters"
    );
    Ok(s)
}

fn fields(item: &Value, allowed: &[&str], name: &str) -> Result<()> {
    let properties = item
        .as_object()
        .context("ask_user: item must be an object")?;
    let mut unknown: Vec<_> = properties
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .map(String::as_str)
        .collect();
    unknown.sort_unstable();
    ensure!(
        unknown.is_empty(),
        "ask_user: {name} has unknown fields: {}",
        unknown.join(", ")
    );
    Ok(())
}

fn normalize(questions: &Value) -> Result<Vec<Value>> {
    let questions = questions
        .as_array()
        .filter(|rows| (1..=3).contains(&rows.len()))
        .context("ask_user needs 1 to 3 questions")?;
    let mut result = Vec::new();
    for (index, q) in questions.iter().enumerate() {
        let n = index + 1;
        ensure!(q.is_object(), "ask_user: question {n} must be an object");
        fields(
            q,
            &["question", "header", "multiSelect", "options"],
            &format!("question {n}"),
        )?;
        let question = label(&q["question"], "question", 300)?;
        let header = label(&q["header"], "header", 40)?;
        let multi = match q.get("multiSelect") {
            None => false,
            Some(value) => value
                .as_bool()
                .with_context(|| format!("ask_user: question {n} multiSelect must be boolean"))?,
        };
        let options = q["options"]
            .as_array()
            .filter(|rows| (2..=4).contains(&rows.len()))
            .with_context(|| format!("ask_user: question {n} needs 2 to 4 options"))?;
        let mut seen = HashSet::new();
        let mut choices = Vec::new();
        for (index, choice) in options.iter().enumerate() {
            let k = index + 1;
            ensure!(
                choice.is_object(),
                "ask_user: question {n} option {k} must be an object"
            );
            fields(choice, &["label", "description"], &format!("option {k}"))?;
            let name = label(&choice["label"], "option label", 80)?;
            let description = label(&choice["description"], "option description", 240)?;
            let key = name.as_str().case_fold().collect::<String>();
            ensure!(
                key != "other",
                "ask_user: 'Other' is supplied by the interface"
            );
            ensure!(
                seen.insert(key),
                "ask_user: duplicate option label '{name}'"
            );
            choices.push(json!({"label":name,"description":description}));
        }
        result.push(json!({"id":format!("q{n}"),"question":question,"header":header,"multiSelect":multi,"options":choices}));
    }
    Ok(result)
}

fn normalize_answers(questions: &Value, raw: &Value) -> Option<Value> {
    let values = raw.as_object()?;
    let mut result = json!({});
    let answer = |item: &Value| compact(item).chars().take(500).collect::<String>();
    for q in questions.as_array()? {
        let name = q["id"].as_str()?;
        let Some(value) = values.get(name) else {
            continue;
        };
        if q["multiSelect"].as_bool()? {
            let mut seen = HashSet::new();
            let choices: Vec<_> = value
                .as_array()?
                .iter()
                .map(answer)
                .filter(|s| {
                    !s.is_empty() && seen.insert(s.as_str().case_fold().collect::<String>())
                })
                .collect();
            if !choices.is_empty() {
                result[name] = json!(choices);
            }
        } else {
            let s = answer(value);
            if !s.is_empty() {
                result[name] = s.into();
            }
        }
    }
    Some(result)
}

fn terminal(identity: &str, status: &str, response: &Value) -> Value {
    let answers = if status == "answered" && response["answers"].is_object() {
        response["answers"].clone()
    } else {
        json!({})
    };
    json!({"interaction_id":identity,"status":status,"answers":answers})
}

fn project(row: &Row<'_>) -> Result<Value> {
    let identity: String = row.get("interaction_id")?;
    let status: String = row.get("status")?;
    if status != "open" {
        let response = records::object(row, "response_json")?;
        return Ok(terminal(&identity, &status, &response["value"]));
    }
    let metadata = records::object(row, "metadata_json")?;
    let schema = records::object(row, "schema_json")?;
    Ok(json!({
        "type":"clarification:request","id":identity,"kind":"clarification",
        "chat_id":records::scope(row)?["chat_id"],"run_id":text(&metadata["run_id"]),
        "questions":schema.get("questions").and_then(Value::as_array).cloned().unwrap_or_default()
    }))
}

fn finish(
    db: &Connection,
    identity: &str,
    status: &str,
    response: &Value,
    scope: &Value,
    version: i64,
) -> Result<Value> {
    let timestamp = now()?;
    let next = version
        .checked_add(1)
        .context("interaction revision overflow")?;
    let changed = db.execute(
        "UPDATE work_interaction SET status=?,response_json=?,version=?,updated_at=?,resolved_at=?
        WHERE interaction_id=? AND kind='clarification' AND status='open' AND version=?",
        params![
            status,
            encode(&json!({"value":response}))?,
            next,
            timestamp,
            timestamp,
            identity,
            version
        ],
    )?;
    ensure!(changed == 1, "interaction version changed");
    events::append(
        db,
        &json!({
            "aggregate_kind":"interaction","aggregate_id":identity,"aggregate_version":next,
            "event_type":format!("interaction.{status}"),"scope":scope,"payload":{"status":status}
        }),
    )?;
    Ok(terminal(identity, status, response))
}

impl WorkService {
    pub fn open_clarification(
        &self,
        chat: &str,
        run_id: &str,
        idempotency: &str,
        scope: &Value,
        questions: &Value,
    ) -> Result<Value> {
        let questions = normalize(questions)?;
        let run = clean(run_id, 512, true)?;
        let chat = clean(chat, 512, true)?;
        let scope = records::normalized_scope(scope)?;
        ensure!(scope["chat_id"] == chat, "interaction chat scope mismatch");
        let key = idempotency.trim().chars().take(512).collect::<String>();
        let identity = if key.is_empty() {
            id("interaction")?
        } else {
            let digest = Sha256::digest(format!("run\0{run}\0clarification\0{key}").as_bytes());
            format!("interaction_{}", &format!("{digest:x}")[..32])
        };
        let prompt = questions
            .iter()
            .map(|q| q["question"].as_str().unwrap_or_default())
            .collect::<Vec<_>>()
            .join(" / ");
        let schema = json!({"questions":questions});
        let metadata = json!({"source":"ask_user","title":questions[0]["header"],"run_id":run});
        let owner = json!({"kind":"run","id":run});
        let digest = fingerprint(
            "work.interaction.request",
            &json!({
                "kind":"clarification","prompt":prompt,"schema":schema,"metadata":metadata,
                "scope":scope,"owner":owner,"expires_at":0.0
            }),
        )?;
        self.write(|db| {
            let mut statement = db.prepare_cached(
                "SELECT * FROM work_interaction WHERE interaction_id=?1 OR
                 (owner_kind='run' AND owner_id=?3 AND kind='clarification'
                  AND idempotency_key<>'' AND idempotency_key=?2)
                 ORDER BY interaction_id=?1 DESC LIMIT 1"
            )?;
            let mut rows = statement.query(params![identity, key, run])?;
            if let Some(row) = rows.next()? {
                ensure!(
                    row.get_ref("request_fingerprint")?.as_str()? == digest
                        && row.get_ref("kind")?.as_str()? == "clarification"
                        && records::scope(row)? == scope,
                    "interaction identity was reused for a different request"
                );
                return project(row);
            }
            let timestamp = now()?;
            db.execute(
                "INSERT INTO work_interaction(
                    interaction_id,kind,owner_kind,owner_id,status,prompt,schema_json,response_json,
                    metadata_json,scope_json,request_fingerprint,idempotency_key,version,expires_at,
                    created_at,updated_at,resolved_at
                ) VALUES (?,'clarification','run',?,'open',?,?,'{}',?,?,?,?,1,NULL,?,?,NULL)",
                params![
                    identity, run, prompt, encode(&schema)?, encode(&metadata)?, encode(&scope)?,
                    digest, key, timestamp, timestamp
                ],
            )?;
            let correlation = if key.is_empty() { run } else { &key };
            events::append(
                db,
                &json!({
                    "aggregate_kind":"interaction", "aggregate_id":identity, "aggregate_version":1,
                    "event_type":"interaction.requested", "scope":scope, "correlation_id":correlation,
                    "payload":{"kind":"clarification", "owner":owner, "expires_at":null}
                }),
            )?;
            Ok(json!({
                "type":"clarification:request", "id":identity, "kind":"clarification",
                "chat_id":chat, "run_id":run, "questions":questions
            }))
        })
    }

    pub fn pending_clarifications(&self, chat: &str) -> Result<Vec<Value>> {
        if chat.is_empty() {
            return Ok(Vec::new());
        }
        self.access(|db| {
            let mut statement = db.prepare_cached(
                "SELECT * FROM (
                    SELECT * FROM work_interaction WHERE status='open'
                    AND json_extract(scope_json,'$.chat_id')=?
                    ORDER BY created_at DESC,interaction_id LIMIT 1000
                 ) WHERE kind='clarification' ORDER BY created_at,interaction_id",
            )?;
            let mut rows = statement.query([chat])?;
            let mut requests = Vec::new();
            while let Some(row) = rows.next()? {
                let request = project(row)?;
                if request["chat_id"] == chat {
                    requests.push(request);
                }
            }
            Ok(requests)
        })
    }

    pub fn resolve_clarification(
        &self,
        chat: &str,
        id: &str,
        status: &str,
        answers: &Value,
    ) -> Result<Option<Value>> {
        ensure!(
            matches!(status, "answered" | "skipped" | "cancelled" | "timed_out"),
            "invalid clarification status"
        );
        if chat.is_empty() || id.is_empty() {
            return Ok(None);
        }
        self.write(|db| {
            let mut stmt = db.prepare_cached(
                "SELECT * FROM work_interaction WHERE interaction_id=?
                 AND kind='clarification' AND status='open'
                 AND json_extract(scope_json,'$.chat_id')=?",
            )?;
            let mut rows = stmt.query([id, chat])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let scope = records::scope(row)?;
            if scope["chat_id"] != chat {
                return Ok(None);
            }
            let version = row.get("version")?;
            let response = match status {
                "answered" => {
                    let schema = records::object(row, "schema_json")?;
                    let Some(normalized) = normalize_answers(&schema["questions"], answers) else {
                        return Ok(None);
                    };
                    json!({"answers":normalized,"skipped":false})
                }
                "skipped" => json!({"answers":{},"skipped":true}),
                _ => Value::Null,
            };
            drop(rows);
            Ok(Some(finish(db, id, status, &response, &scope, version)?))
        })
    }

    pub fn cancel_abandoned_clarifications(&self) -> Result<usize> {
        self.write(|db| {
            let mut count = 0;
            let mut stmt = db.prepare_cached(
                "SELECT interaction_id,scope_json,version FROM work_interaction
                 WHERE kind='clarification' AND owner_kind='run' AND status='open'
                 ORDER BY created_at,interaction_id LIMIT 1",
            )?;
            loop {
                let current = stmt
                    .query_row([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    })
                    .optional()?;
                let Some((identity, raw, version)) = current else {
                    return Ok(count);
                };
                let scope = records::normalized_scope(&serde_json::from_str(&raw)?)?;
                finish(db, &identity, "cancelled", &Value::Null, &scope, version)?;
                count += 1;
            }
        })
    }
}
