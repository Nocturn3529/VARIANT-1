use super::{history::History, platform, STALE};
use crate::gateway::{
    config,
    links::{identity::offline, store, stored},
    text, State,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) fn bot_id(adapter: &str, id: &str) -> bool {
    match adapter {
        "telegram" => id
            .parse::<i64>()
            .is_ok_and(|n| n > 0 && n.to_string() == id),
        "discord" => id
            .parse::<u64>()
            .is_ok_and(|n| n > 0 && n.to_string() == id),
        _ => false,
    }
}

fn ids<'a>(
    name: &str,
    items: impl Iterator<Item = &'a Value>,
    rooms: bool,
    limit: usize,
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        let id = match item {
            Value::String(s) => s.clone(),
            Value::Number(n) if n.is_u64() || n.is_i64() => n.to_string(),
            _ => anyhow::bail!(STALE),
        };
        let valid = bot_id(name, &id)
            || (rooms
                && name == "telegram"
                && id
                    .parse::<i64>()
                    .is_ok_and(|n| n < 0 && n.to_string() == id));
        ensure!(valid && out.len() < limit && seen.insert(id.clone()), STALE);
        out.push(id);
    }
    Ok(out)
}

fn access(cfg: &Value, name: &str) -> Result<Value> {
    let row = &cfg["adapters"][name];
    let list = |k: &str, rooms| ids(name, row[k].as_array().into_iter().flatten(), rooms, 128);
    let pairs = cfg["pairing"]["approved"]
        .as_array()
        .context(STALE)?
        .iter()
        .filter(|p| p["platform"] == name)
        .map(|p| &p["user_id"]);
    Ok(json!({"allow_all":row["allow_all"]==true,
        "mention_only":name=="discord" && row["mention_only"]==true,
        "prefix_required":!text(row,"prefix").is_empty(),
        "allowed_users":list("allowed_users",false)?,
        "allowed_conversations":list("allowed_conversations",true)?,
        "paired_users":ids(name,pairs,false,512)?}))
}

#[derive(PartialEq)]
struct Scope {
    key: [u8; 32],
    rules: [u8; 32],
}

impl Scope {
    fn capture(s: &State, cfg: &Value, name: &str) -> Result<Self> {
        ensure!(platform(name) && config::enabled(cfg, name), STALE);
        let key = s.credentials.as_ref().context(STALE)?.live_key(name)?;
        let mut digest = Sha256::new();
        serde_json::to_writer(
            &mut digest,
            &(&cfg["adapters"][name], s.credential_revisions.get(name)),
        )?;
        for entry in cfg["pairing"]["approved"]
            .as_array()
            .context(STALE)?
            .iter()
            .filter(|r| r["platform"] == name)
        {
            serde_json::to_writer(&mut digest, entry)?;
        }
        Ok(Self {
            key,
            rules: digest.finalize().into(),
        })
    }
}

#[derive(PartialEq)]
pub(super) struct Grant {
    pub name: String,
    pub credentials: [u8; 32],
    bot: String,
    scope: Scope,
    config: [u8; 32],
    access: Value,
    history: History,
}

impl Grant {
    pub fn read(s: &State, name: &str, input: &str) -> Result<Option<Self>> {
        ensure!(
            platform(name) && !s.transports.get(name).is_some_and(|v| v.strong_count() > 0),
            STALE
        );
        let grant = Self::capture(s, name, input)?;
        if let Some(grant) = grant.as_ref() {
            grant.recheck(s)?;
        }
        Ok(grant)
    }

    fn capture(s: &State, name: &str, input: &str) -> Result<Option<Self>> {
        let cfg = config::load(&s.config)?;
        let scope = Scope::capture(s, &cfg, name)?;
        let credentials = s.credentials.as_ref().context(STALE)?.authority()?;
        let access = access(&cfg, name)?;
        let history = offline::inspect(s, |db| History::read(db, &cfg, name))?;
        let bot = if let Some(owner) = &history.owner {
            ensure!(input.is_empty(), STALE);
            owner.clone()
        } else {
            if input.is_empty() {
                return Ok(None);
            }
            input.to_owned()
        };
        ensure!(bot_id(name, &bot), STALE);
        let mut digest = Sha256::new();
        serde_json::to_writer(&mut digest, &(s.policy_revision, &cfg))?;
        Ok(Some(Self {
            name: name.to_owned(),
            credentials,
            bot,
            scope,
            config: digest.finalize().into(),
            access,
            history,
        }))
    }

    pub fn recheck(&self, s: &State) -> Result<()> {
        let input = if self.history.owner.is_some() {
            ""
        } else {
            &self.bot
        };
        ensure!(
            Self::capture(s, &self.name, input)?.as_ref() == Some(self),
            STALE
        );
        Ok(())
    }

    pub fn describe(&self, frame: &mut Value) {
        frame["bot_id"] = json!(self.bot);
        frame["prior_identity"] = self.history.owner.is_some().into();
        frame["access"] = self.access.clone();
        frame["credential"] = "saved_bot_token".into();
        frame["queue"] = self.history.counts.clone();
    }
}

pub(in crate::gateway) struct Permit {
    grant: Grant,
    verified: AtomicBool,
}

impl Permit {
    pub(super) fn new(grant: Grant) -> Self {
        Self {
            grant,
            verified: AtomicBool::new(false),
        }
    }

    pub(in crate::gateway) fn check(&self, s: &State) -> Result<()> {
        let name = self.grant.name.as_str();
        let cfg = config::load(&s.config)?;
        ensure!(Scope::capture(s, &cfg, name)? == self.grant.scope, STALE);
        if self.verified.load(Ordering::SeqCst) {
            let db = &s.writer.as_ref().context(STALE)?.db;
            ensure!(stored(db, name, "bot_user_id")? == self.grant.bot, STALE);
        }
        Ok(())
    }

    pub(in crate::gateway::links) fn before_contact(&self, state: &State) -> Result<()> {
        ensure!(!self.verified.load(Ordering::SeqCst), STALE);
        self.grant.recheck(state)
    }

    pub(in crate::gateway::links) fn verify(&self, s: &mut State, id: &str) -> Result<()> {
        ensure!(
            id == self.grant.bot && !self.verified.load(Ordering::SeqCst),
            STALE
        );
        self.grant.recheck(s)?;
        let name = &self.grant.name;
        let cfg = config::load(&s.config)?;
        s.writer()?.write(|db| {
            ensure!(
                History::read(Some(db), &cfg, name)? == self.grant.history,
                STALE
            );
            if self.grant.history.owner.is_none() {
                store(db, name, "bot_user_id", &json!(id))?;
            }
            Ok(())
        })?;
        self.verified.store(true, Ordering::SeqCst);
        Ok(())
    }
}
