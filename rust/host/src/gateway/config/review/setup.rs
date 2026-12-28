use super::super::set;
use super::controls::{authority, identity, visible, Review, REFRESH};
use super::{load, projection, save_policy, text, State};
use crate::gateway::links::unassigned;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{collections::HashSet, time::Instant};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub(super) const COMMAND: &str = "messaging:setup:save";

pub(super) fn take_secret(msg: &mut Value) -> Option<Zeroizing<String>> {
    let field = msg.as_object_mut()?.remove("value")?;
    Some(Zeroizing::new(match field {
        Value::String(secret) => secret,
        _ => String::new(),
    }))
}

pub(super) fn choices(state: &State, cfg: &Value, view: &Value, available: bool) -> Vec<Value> {
    let mut out = vec![];
    if view.get("credential_error").is_some() || !available && state.credentials.is_some() {
        return out;
    }
    for row in view["adapters"].as_array().into_iter().flatten() {
        let adapter = text(row, "id");
        if !matches!(adapter, "telegram" | "discord")
            || row["config"]["enabled"] == true
            || row["running"] != false
            || row["connected"] != false
            || row["extension"] == true
            || state
                .transports
                .get(adapter)
                .is_some_and(|binding| binding.strong_count() > 0)
        {
            continue;
        }
        let configured = row["credential_configured"] == true;
        let item = |operation: &str| json!({"adapter":adapter,"operation":operation,"configured":configured});
        out.push(item("access"));
        if !available
            || !state
                .credentials
                .as_ref()
                .is_some_and(|c| c.permits_setup())
        {
            continue;
        }
        if unassigned(state, cfg, adapter).is_ok() {
            out.push(item("set_token"));
        }
        if configured {
            out.push(item("clear_token"));
        }
    }
    out
}

fn ids(group: &Value, telegram: bool, rooms: bool) -> Result<()> {
    let list = group.as_array().context(REFRESH)?;
    ensure!(list.len() <= 128, REFRESH);
    let mut seen = HashSet::new();
    for id in list {
        let s = id.as_str().context(REFRESH)?;
        let valid = if telegram {
            s.parse::<i64>()
                .is_ok_and(|n| n != 0 && (rooms || n > 0) && n.to_string() == s)
        } else {
            s.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == s)
        };
        ensure!(valid && seen.insert(s), REFRESH);
    }
    Ok(())
}

fn access(value: &Value, telegram: bool) -> Result<()> {
    // getUpdates uses a bounded long poll. Only accept an exact reviewed
    // duration and keep an omitted setting unchanged for older clients.
    let poll = value.get("poll_timeout");
    ensure!(
        poll.is_none_or(|v| telegram && v.as_u64().is_some_and(|s| (5..=50).contains(&s))),
        REFRESH
    );
    ensure!(
        value
            .as_object()
            .is_some_and(|m| m.len() == if telegram && poll.is_none() { 3 } else { 4 })
            && (telegram || value["mention_only"].is_boolean()),
        REFRESH
    );
    ids(&value["allowed_users"], telegram, false)?;
    ids(&value["allowed_conversations"], telegram, true)?;
    let prefix = value["prefix"].as_str().context(REFRESH)?;
    ensure!(
        prefix.len() <= 128 && prefix.trim() == prefix && visible(prefix),
        REFRESH
    );
    Ok(())
}

pub(super) fn apply(
    state: &mut State,
    msg: &Value,
    token: Option<Zeroizing<String>>,
    proof: Review,
    expires: Instant,
) -> Result<Value> {
    let operation = text(msg, "operation");
    let adapter = text(msg, "adapter");
    let is_access = operation == "access";
    let is_set = operation == "set_token";
    ensure!(
        msg.as_object()
            .is_some_and(|m| m.len() == if is_access { 8 } else { 7 })
            && msg["confirmed"] == true
            && msg["client_request_id"] != proof.read_id
            && token.is_some() == is_set
            && Instant::now() < expires,
        REFRESH
    );
    let expected = text(msg, "expected_setup_guard");
    let offered = proof
        .setup
        .into_iter()
        .find(|change| bool::from(text(change, "guard").as_bytes().ct_eq(expected.as_bytes())))
        .context(REFRESH)?;
    let mut action =
        json!({"adapter":adapter,"operation":operation,"configured":msg["configured"]});
    ensure!(
        ["adapter", "operation", "configured"]
            .iter()
            .all(|&k| action[k] == offered[k]),
        REFRESH
    );
    let mut cfg = load(&state.config)?;
    let key = authority(state);
    let view = projection(state, Ok(cfg.clone()));
    ensure!(
        identity(state, &cfg, &view, key)? == proof.identity
            && choices(state, &cfg, &view, key.is_some()).contains(&action),
        REFRESH
    );
    if is_access {
        access(&msg["access"], adapter == "telegram")?;
        let before = cfg.clone();
        set(
            state,
            &mut cfg,
            &json!({"adapter":adapter,"config":msg["access"]}),
        )?;
        ensure!(
            load(&state.config)? == before && authority(state) == key && Instant::now() < expires,
            REFRESH
        );
        save_policy(state, &cfg)?;
    } else {
        if let Some(secret) = &token {
            ensure!(
                (1..=4096).contains(&secret.len())
                    && secret
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b)),
                REFRESH
            );
        }
        let next = state
            .credential_revisions
            .get(adapter)
            .copied()
            .unwrap_or_default()
            .checked_add(1)
            .context(REFRESH)?;
        let hooks = state.credentials.as_ref().context(REFRESH)?;
        hooks.save_reviewed(
            adapter,
            token.as_ref().map(|v| v.as_str()),
            key.context(REFRESH)?,
            || {
                if is_set {
                    unassigned(state, &cfg, adapter)?;
                }
                ensure!(
                    load(&state.config)? == cfg && Instant::now() < expires,
                    REFRESH
                );
                Ok(())
            },
        )?;
        state.credential_revisions.insert(adapter.to_owned(), next);
        state.failed.remove(adapter);
        action["configured"] = is_set.into();
    }
    let mut reply = projection(state, Ok(cfg));
    reply["setup_saved"] = action;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::Gateway;

    #[tokio::test]
    async fn setup_expiry_or_a_new_transport_consumes_the_entire_decision() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gateway = Gateway::open(dir.path())?;
        let mut review = None;
        let id = "f2657792-6e00-462e-9ca6-16684899f715";
        let read = json!({"type":"messaging:get","client_request_id":"085d62b1-7216-46a8-a569-517bbe91bf4a"});
        for expired in [true, false] {
            let snapshot = gateway
                .handle_operator(&read, false, &mut review)
                .await
                .unwrap();
            let item = snapshot[0]["setup_review"]["changes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["adapter"] == "telegram" && row["operation"] == "access")
                .unwrap();
            let request = json!({"type":COMMAND,"client_request_id":id,"adapter":"telegram",
                "operation":"access","configured":false,"expected_setup_guard":item["guard"],"confirmed":true,
                "access":{"allowed_users":["17"],"allowed_conversations":[],"prefix":""}});
            let _binding = if expired {
                review.as_mut().unwrap().expires = Instant::now();
                None
            } else {
                Some(gateway.transport("telegram", &[9; 32])?)
            };
            let receipt = gateway
                .handle_operator(&request, false, &mut review)
                .await
                .unwrap();
            assert_eq!(receipt[0]["client_request_id"], id);
            assert_eq!(receipt[0]["type"], "messaging:error");
            assert!(review.is_none());
            assert!(!dir.path().join("config/messaging.json").exists());
        }
        Ok(())
    }

    #[tokio::test]
    async fn telegram_poll_is_bounded_dormant_and_guarded_like_sender_rules() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gateway = Gateway::open(dir.path())?;
        let mut review = None;
        let read = json!({"type":"messaging:get","client_request_id":"085d62b1-7216-46a8-a569-517bbe91bf4a"});
        for seconds in [json!(4), json!(51), json!(false), json!("15"), json!(15)] {
            let snapshot = gateway
                .handle_operator(&read, false, &mut review)
                .await
                .unwrap();
            let change = snapshot[0]["setup_review"]["changes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["adapter"] == "telegram" && r["operation"] == "access")
                .unwrap();
            let cmd = json!({"type":COMMAND,"client_request_id":"f2657792-6e00-462e-9ca6-16684899f715","adapter":"telegram","operation":"access","configured":false,
            "expected_setup_guard":change["guard"],"confirmed":true,"access":{"allowed_users":["7"],"allowed_conversations":[],"prefix":"ask","poll_timeout":seconds}});
            let outcome = gateway
                .handle_operator(&cmd, false, &mut review)
                .await
                .unwrap();
            assert!(review.is_none());
            if seconds == 15 {
                assert_eq!(outcome[0]["setup_saved"]["operation"], "access");
                let row = outcome[0]["adapters"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["id"] == "telegram")
                    .unwrap();
                assert_eq!(row["running"], false);
                assert_ne!(row["config"]["enabled"], true);
                assert_eq!(row["config"]["poll_timeout"], 15);
                assert_eq!(row["values"]["TELEGRAM_POLL_TIMEOUT"], 15);
            } else {
                assert_eq!(outcome[0]["type"], "messaging:error");
                assert!(!dir.path().join("config/messaging.json").exists());
            }
            let replay = gateway
                .handle_operator(&cmd, false, &mut review)
                .await
                .unwrap();
            assert_eq!(replay[0]["type"], "messaging:error");
        }
        assert!(access(&json!({"allowed_users":[],"allowed_conversations":[],"prefix":"","mention_only":true,"poll_timeout":15}),false).is_err());
        Ok(())
    }
}
