use super::{Adapter, Direction, Identity, Start, hex};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashSet, time::Duration};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    pub allow_all: bool,
    pub mention_only: bool,
    pub prefix_required: bool,
    pub allowed_users: Vec<String>,
    pub allowed_conversations: Vec<String>,
    pub paired_users: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Queue {
    pub model_turns: u64,
    pub reconcile: u64,
    pub queued_replies: u64,
    pub unconfirmed_sends: u64,
    pub held: u64,
}

pub(super) enum Response {
    NeedId,
    Unavailable,
    Review(Identity, Duration, Option<Box<Start>>, &'static str),
    Decision(Identity, &'static str),
}

fn valid_ids(entries: &[String], limit: usize, adapter: Adapter, rooms: bool) -> bool {
    let mut seen = HashSet::new();
    entries.len() <= limit
        && entries
            .iter()
            .all(|entry| adapter.valid_id(entry, rooms) && seen.insert(entry))
}

fn start(v: &Value, adapter: Adapter) -> Option<Box<Start>> {
    let access = &v["access"];
    for (field, max) in [
        ("allowed_users", 128),
        ("allowed_conversations", 128),
        ("paired_users", 512),
    ] {
        let items = access[field].as_array()?;
        if items.len() > max
            || items
                .iter()
                .any(|id| id.as_str().is_none_or(|s| s.len() > 20))
        {
            return None;
        }
    }
    let rules: Rules = serde_json::from_value(access.clone()).ok()?;
    let queue: Queue = serde_json::from_value(v["queue"].clone()).ok()?;
    if v["credential"] != "saved_bot_token"
        || adapter == Adapter::Telegram && rules.mention_only
        || !valid_ids(&rules.allowed_users, 128, adapter, false)
        || !valid_ids(&rules.allowed_conversations, 128, adapter, true)
        || !valid_ids(&rules.paired_users, 512, adapter, false)
        || [
            queue.model_turns,
            queue.reconcile,
            queue.queued_replies,
            queue.unconfirmed_sends,
            queue.held,
        ]
        .iter()
        .any(|n| *n > 1_000_000)
    {
        return None;
    }
    Some(Box::new(Start {
        prior_identity: v["prior_identity"].as_bool()?,
        rules,
        queue,
    }))
}

pub(super) fn parse(v: &Value) -> Option<(Adapter, Response)> {
    let count = v.as_object()?.len();
    if v["type"] != "messaging:live:result" || !v["client_request_id"].is_string() {
        return None;
    }
    let adapter = match v["adapter"].as_str()? {
        "telegram" => Adapter::Telegram,
        "discord" => Adapter::Discord,
        _ => return None,
    };
    let op = v["operation"].as_str()?;
    let status = v["status"].as_str()?;
    let bot = v["bot_id"].as_str()?;
    let action = v["action"].as_str()?;
    let connection = v["connection_id"].as_str()?;
    let proof = v["review_id"].as_str()?;
    if op == "review"
        && count == 9
        && [bot, action, connection, proof]
            .iter()
            .all(|s| s.is_empty())
    {
        return Some((
            adapter,
            match status {
                "unavailable" => Response::Unavailable,
                "bot_id_required" => Response::NeedId,
                _ => return None,
            },
        ));
    }
    if !adapter.valid_id(bot, false) || !hex(connection, 64) || !hex(proof, 64) {
        return None;
    }
    let direction = match action {
        "start" => Direction::Start,
        "stop" => Direction::Stop,
        _ => return None,
    };
    let identity = Identity {
        direction,
        bot_id: bot.into(),
        connection_id: connection.into(),
        review_id: Zeroizing::new(proof.into()),
    };
    let response = match (op, status) {
        ("review", "review") => {
            let millis = v["remaining_ms"]
                .as_u64()
                .filter(|ms| (1..=120000).contains(ms))?;
            let (review, phase) = match (direction, v["phase"].as_str()?, count) {
                (Direction::Start, "offline", 15) => (Some(start(v, adapter)?), "Offline"),
                (Direction::Stop, "starting", 11) => (None, "Starting"),
                (Direction::Stop, "connected", 11) => (None, "Connected"),
                (Direction::Stop, "reconnecting", 11) => (None, "Reconnecting"),
                (Direction::Stop, "ended", 11) => (None, "Ended"),
                _ => return None,
            };
            Response::Review(identity, Duration::from_millis(millis), review, phase)
        }
        ("decide", _) if count == 9 => Response::Decision(
            identity,
            match (direction, status) {
                (Direction::Start, "starting") => {
                    "Verification requested. Read the connection again to check whether it started."
                }
                (Direction::Stop, "stopped") => {
                    "Connection stopped. Work already in flight may still complete."
                }
                (_, "refused") => {
                    "No change made. Read the connection again before another review."
                }
                (_, "unconfirmed") => super::UNKNOWN,
                _ => return None,
            },
        ),
        _ => return None,
    };
    Some((adapter, response))
}
