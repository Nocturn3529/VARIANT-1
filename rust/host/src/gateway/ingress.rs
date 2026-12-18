use super::{config, identifier, text, valid_adapter, State, Transport};
use crate::sessions::now;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use variant1_kernel_supervisor::bridge::canonicalize;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct MessageId {
    pub adapter: String,
    pub conversation_id: String,
    pub message_id: String,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct RouteKey {
    pub adapter: String,
    pub conversation_id: String,
    pub message_thread_id: Option<u64>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Admission {
    pub id: MessageId,
    pub status: String,
    pub duplicate: bool,
    pub attempts: u64,
}

fn validate_target(adapter: &str, conversation: &str) -> Result<()> {
    ensure!(valid_adapter(adapter), "invalid messaging adapter");
    identifier(conversation)?;
    ensure!(
        !conversation.contains(":topic:"),
        "ambiguous messaging route"
    );
    Ok(())
}

impl MessageId {
    pub fn ticket_id(&self) -> String {
        let value = format!(
            "{}\0{}\0{}",
            self.adapter, self.conversation_id, self.message_id
        );
        format!("message_{:x}", Sha256::digest(value.as_bytes()))
    }

    pub(super) fn validate(&self) -> Result<()> {
        validate_target(&self.adapter, &self.conversation_id)?;
        identifier(&self.message_id)?;
        Ok(())
    }

    pub(super) fn parts(&self) -> [&str; 3] {
        [&self.adapter, &self.conversation_id, &self.message_id]
    }
}

impl RouteKey {
    pub fn validate(&self) -> Result<()> {
        validate_target(&self.adapter, &self.conversation_id)?;
        ensure!(
            self.message_thread_id
                .is_none_or(|n| self.adapter == "telegram" && n > 0),
            "invalid messaging topic"
        );
        Ok(())
    }

    pub fn key(&self) -> String {
        let mut key = format!("{}:{}", self.adapter, self.conversation_id);
        if let Some(topic) = self.message_thread_id {
            key.push_str(&format!(":topic:{topic}"));
        }
        key
    }
}

pub(super) struct Record {
    pub admission: Admission,
    pub route: RouteKey,
    pub payload: Value,
    pub fingerprint: String,
}

fn route_key(id: &MessageId, metadata: &Value) -> Result<RouteKey> {
    let topic = &metadata["message_thread_id"];
    let thread = if id.adapter == "telegram" && !topic.is_null() {
        Some(
            topic
                .as_u64()
                .filter(|v| *v > 0)
                .context("invalid Telegram thread")?,
        )
    } else {
        None
    };
    Ok(RouteKey {
        adapter: id.adapter.clone(),
        conversation_id: id.conversation_id.clone(),
        message_thread_id: thread,
    })
}

fn fingerprint(payload: &Value) -> Result<String> {
    let mut args = payload.clone();
    let fields = args.as_object_mut().context("invalid message payload")?;
    fields.remove("original_text");
    fields.remove("original_discord_authorization");
    let mut request = json!({"operation":"messaging.ingress.v1","arguments":args});
    canonicalize(&mut request)?;
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&request)?)
    ))
}

pub(super) fn load(db: &Connection, id: &MessageId) -> Result<Option<Record>> {
    let mut statement = db.prepare_cached(
        "SELECT status,attempts,request_fingerprint,payload_json FROM messaging_ingress
        WHERE adapter=? AND conversation_id=? AND message_id=?",
    )?;
    let mut rows = statement.query(id.parts())?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let raw = row.get_ref("payload_json")?.as_str()?;
    ensure!(raw.len() <= 4 << 20, "messaging payload too large");
    let payload: Value = serde_json::from_str(raw)?;
    let hash: String = row.get("request_fingerprint")?;
    ensure!(
        id.adapter == text(&payload, "adapter")
            && id.conversation_id == text(&payload, "conversation_id")
            && id.message_id == text(&payload, "message_id")
            && hash == fingerprint(&payload)?,
        "messaging identity changed"
    );
    identifier(text(&payload, "user_id"))?;
    let route = route_key(id, &payload["metadata"])?;
    let admission = Admission {
        id: id.clone(),
        status: row.get("status")?,
        attempts: row.get("attempts")?,
        duplicate: false,
    };
    Ok(Some(Record {
        admission,
        payload,
        route,
        fingerprint: hash,
    }))
}

pub(super) fn payload(adapter: &str, raw: &Value, prefix: &str) -> Result<(MessageId, Value)> {
    ensure!(
        raw.is_object() && raw.get("adapter").is_none_or(|v| v == adapter),
        "adapter mismatch"
    );
    let id = MessageId {
        adapter: adapter.into(),
        conversation_id: text(raw, "conversation_id").into(),
        message_id: text(raw, "message_id").into(),
    };
    id.validate()?;
    let user = identifier(text(raw, "user_id"))?;
    let original = raw["text"].as_str().context("message text required")?;
    ensure!(original.len() <= 1 << 20, "message too large");
    let cleaned = original.trim();
    let cleaned = cleaned.strip_prefix(prefix).unwrap_or(cleaned).trim_start();
    ensure!(
        raw.get("attachments")
            .is_none_or(|a| a.as_array().is_some_and(Vec::is_empty)),
        "messaging attachments unavailable"
    );
    let metadata = raw.get("metadata").cloned().unwrap_or_else(|| json!({}));
    ensure!(
        metadata.is_object()
            && metadata
                .get("attachment_count")
                .is_none_or(|v| v.as_u64() == Some(0))
            && !metadata
                .as_object()
                .unwrap()
                .keys()
                .any(|k| k.starts_with("_variant1"))
            && serde_json::to_vec(&metadata)?.len() <= 65536,
        "invalid message metadata"
    );
    route_key(&id, &metadata)?;
    for name in ["user_name", "conversation_name", "reply_to"] {
        ensure!(
            raw.get(name)
                .is_none_or(|v| v.as_str().is_some_and(|s| s.len() <= 4096)),
            "invalid message field"
        );
    }
    let mut value = json!({"adapter":adapter,"conversation_id":id.conversation_id,"message_id":id.message_id,
        "user_id":user,"text":cleaned,"original_text":original,
        "user_name":text(raw,"user_name"),"conversation_name":text(raw,"conversation_name"),
        "reply_to":text(raw,"reply_to"),"metadata":metadata,"attachments":[]});
    if adapter == "discord" {
        let mut authorization = json!({});
        for key in ["mentioned", "reply_to_bot"] {
            if let Some(marker) = value["metadata"].as_object_mut().unwrap().remove(key) {
                ensure!(marker.is_boolean(), "invalid Discord authorization");
                authorization[key] = marker;
            }
        }
        value["original_discord_authorization"] = authorization;
    }
    Ok((id, value))
}

pub(super) fn advance(db: &Connection, adapter: &str, cursor: Option<i64>) -> Result<()> {
    if let Some(next) = cursor {
        ensure!(next >= 0, "invalid adapter cursor");
        db.execute("INSERT INTO messaging_adapter_cursor(adapter,cursor,updated_at) VALUES(?,?,?)
            ON CONFLICT(adapter) DO UPDATE SET cursor=MAX(cursor,excluded.cursor), updated_at=excluded.updated_at",
            params![adapter,next,now()?])?;
    }
    Ok(())
}

pub(super) fn receive(
    state: &mut State,
    adapter: &str,
    raw: &Value,
    cursor: Option<i64>,
) -> Result<Admission> {
    match authorize(state, adapter, raw, cursor, false)? {
        Ok((id, input)) => commit(state, id, input, cursor),
        Err(rejected) => Ok(rejected),
    }
}

fn authorize(
    state: &mut State,
    adapter: &str,
    raw: &Value,
    cursor: Option<i64>,
    media: bool,
) -> Result<Result<(MessageId, Value), Admission>> {
    let mut cfg = config::load(&state.config)?;
    let (id, input) = payload(adapter, raw, text(&cfg["adapters"][adapter], "prefix"))?;
    ensure!(
        config::enabled(&cfg, adapter),
        "messaging adapter is disabled"
    );
    let allowed = config::allowed(&cfg, &input);
    if !allowed || (!media && text(&input, "text").is_empty()) {
        if !allowed && config::request_pairing(&state.config, &mut cfg, &input)? {
            state.pending.send_replace(true);
        }
        state.increment("received");
        state.increment("rejected");
        state.writer()?.write(|db| advance(db, adapter, cursor))?;
        return Ok(Err(Admission {
            id,
            status: "rejected".into(),
            attempts: 0,
            duplicate: false,
        }));
    }
    Ok(Ok((id, input)))
}

fn source_hash(sources: &[Value]) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(sources)?)
    ))
}

pub(super) fn preflight(
    state: &mut State,
    adapter: &str,
    raw: &Value,
    cursor: Option<i64>,
    sources: &[Value],
) -> Result<Option<super::media::Destination>> {
    let Ok((id, input)) = authorize(state, adapter, raw, cursor, true)? else {
        return Ok(None);
    };
    if let Some(prior) = load(&state.writer()?.db, &id)? {
        let stored = &prior.payload;
        let rows = stored["attachments"]
            .as_array()
            .context("invalid message attachments")?;
        ensure!(
            prior.route == route_key(&id, &input["metadata"])?
                && [
                    "user_id",
                    "original_text",
                    "original_discord_authorization",
                    "reply_to"
                ]
                .iter()
                .all(|key| stored[key] == input[key])
                && stored["metadata"]["guild_id"] == input["metadata"]["guild_id"]
                && if let Some(omitted) = stored["metadata"].get("unavailable_media_digest") {
                    *omitted == source_hash(sources)?
                } else {
                    rows.len() == sources.len()
                        && rows.iter().zip(sources).all(|(row, source)| {
                            row["source_id"] == source["source_id"]
                                && row["name"] == source["name"]
                                && (source["size"].is_null() || row["size"] == source["size"])
                                && (source["mime"] == "" || row["mime"] == source["mime"])
                        })
                },
            "message identity was reused with different media"
        );
        state.writer()?.write(|db| advance(db, adapter, cursor))?;
        state.increment("received");
        state.increment("duplicates");
        return Ok(None);
    }
    Ok(Some(super::media::Destination::new(state, &id)?))
}

const OMITTED: &str = "[One or more attachments were unavailable.]";

pub(super) fn receive_media(
    state: &mut State,
    adapter: &str,
    raw: &Value,
    cursor: Option<i64>,
    items: Vec<Value>,
    omitted: Option<&[Value]>,
) -> Result<()> {
    let Ok((id, mut input)) = authorize(state, adapter, raw, cursor, true)? else {
        return Ok(());
    };
    ensure!(
        items.len() <= super::media::LIMIT && (!items.is_empty() || omitted.is_some()),
        "invalid media admission"
    );
    let mut body = text(&input, "text").to_string();
    if let Some(sources) = omitted {
        input["metadata"]["unavailable_media_digest"] = source_hash(sources)?.into();
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(OMITTED);
    } else if body.is_empty() {
        body = "Please inspect the attached item or items.".into();
    }
    ensure!(body.len() <= 1 << 20, "message too large");
    input["text"] = body.into();
    input["metadata"]["attachment_count"] = items.len().into();
    input["attachments"] = Value::Array(items);
    commit(state, id, input, cursor)?;
    Ok(())
}

fn commit(
    state: &mut State,
    id: MessageId,
    input: Value,
    cursor: Option<i64>,
) -> Result<Admission> {
    state.increment("received");
    let adapter = id.adapter.clone();
    let hash = fingerprint(&input)?;
    let result=state.writer()?.write(|db|{
        let admission=if let Some(mut prior)=load(db,&id)?{
            ensure!(prior.fingerprint==hash,"message identity was reused with different content");
            prior.admission.duplicate=true;
            prior.admission
        }else{
            let at=now()?;
            let raw=serde_json::to_string(&input)?;
            ensure!(raw.len()<=4<<20,"messaging payload too large");
            db.execute("INSERT INTO messaging_ingress(adapter,conversation_id,message_id,request_fingerprint,payload_json,status,created_at,updated_at)
                VALUES(?,?,?,?,?,'admitted',?,?)",params![adapter,id.conversation_id,id.message_id,hash,raw,at,at])?;
            Admission{id,status:"admitted".into(),attempts:0,duplicate:false}
        };
        advance(db,&adapter,cursor)?;
        Ok(admission)
    })?;
    if result.duplicate {
        state.increment("duplicates");
    }
    Ok(result)
}

impl Transport {
    pub async fn receive(&self, proof: &[u8], envelope: &Value) -> Result<Admission> {
        self.receive_with_cursor(proof, envelope, None).await
    }

    pub async fn receive_with_cursor(
        &self,
        proof: &[u8],
        envelope: &Value,
        cursor: Option<i64>,
    ) -> Result<Admission> {
        self.authenticate(proof)?;
        let raw = envelope.clone();
        self.run(move |state, adapter| receive(state, adapter, &raw, cursor))
            .await
    }

    pub async fn cursor(&self, proof: &[u8]) -> Result<i64> {
        self.authenticate(proof)?;
        self.run(|state, adapter| {
            Ok(state
                .writer()?
                .db
                .query_row(
                    "SELECT cursor FROM messaging_adapter_cursor WHERE adapter=?",
                    [adapter],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_default())
        })
        .await
    }

    pub async fn pending(&self, proof: &[u8], limit: usize) -> Result<Vec<MessageId>> {
        self.authenticate(proof)?;
        self.run(move|state,adapter|{
            if !config::enabled(&config::load(&state.config)?,adapter) {
                return Ok(Vec::new());
            }
            let mut stmt=state.writer()?.db.prepare_cached("SELECT conversation_id,message_id FROM messaging_ingress WHERE adapter=?
                AND (status IN ('admitted','routing','reconciling') OR (status='unknown' AND updated_at<=?))
                ORDER BY updated_at,conversation_id,message_id LIMIT ?")?;
            let mut out=Vec::new();
            let mut rows=stmt.query(params![adapter,now()?-30.,limit.clamp(1,1000)])?;
            while let Some(row)=rows.next()? {
                let id=MessageId{adapter:adapter.to_owned(),conversation_id:row.get(0)?,message_id:row.get(1)?};
                id.validate()?;
                out.push(id);
            }
            Ok(out)
        }).await
    }
}
