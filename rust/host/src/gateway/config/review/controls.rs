use super::super::{set, stop_disabled};
use super::{
    ensure, json, load, policy, projection, save_policy, text, Context, Digest, Instant, Result,
    Sha256, State, Value,
};
use subtle::ConstantTimeEq;

pub(super) const COMMAND: &str = "messaging:policy:set";
pub(super) const REFRESH: &str = "Refresh Messaging and review the requested setting again.";

pub(super) struct Review {
    pub(super) read_id: String,
    pub(super) setup: Vec<Value>,
    pub(super) identity: [u8; 32],
    changes: Vec<Value>,
}

pub(super) fn authority(state: &State) -> Option<[u8; 32]> {
    state.credentials.as_ref()?.authority().ok()
}

pub(super) fn identity(
    state: &State,
    cfg: &Value,
    view: &Value,
    key: Option<[u8; 32]>,
) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    serde_json::to_writer(
        &mut digest,
        &(
            policy(state, cfg)?,
            cfg,
            &view["adapters"],
            &view["credential_error"],
            key,
        ),
    )?;
    Ok(digest.finalize().into())
}

pub(super) fn visible(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() || matches!(c,'\u{00ad}'|'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
}

fn permits(state: &State, cfg: &Value, row: &Value, has_key: bool) -> bool {
    let name = text(row, "id");
    let config = &row["config"];
    has_key
        && matches!(name, "telegram" | "discord")
        && row["configured"] == true
        && row["credential_configured"] == true
        && row["credential_required"] == true
        && row["running"] == false
        && row["connected"] == false
        && row["extension"] != true
        && !state
            .transports
            .get(name)
            .is_some_and(|binding| binding.strong_count() > 0)
        && visible(text(config, "prefix"))
        && ["allowed_users", "allowed_conversations"]
            .iter()
            .all(|key| {
                config[key]
                    .as_array()
                    .is_none_or(|list| list.iter().all(|v| v.as_str().is_none_or(visible)))
            })
        && cfg["pairing"]["approved"].as_array().is_some_and(|list| {
            list.iter()
                .filter(|pair| pair["platform"] == name)
                .all(|pair| pair["user_id"].as_str().is_none_or(visible))
        })
}

fn change(adapter: &str, field: &str, previous: bool) -> Value {
    json!({"adapter":adapter,"field":field,"previous":previous,"value":!previous})
}

fn options(state: &State, cfg: &Value, view: &Value, available: bool) -> Result<Vec<Value>> {
    let rows = view["adapters"].as_array().context(REFRESH)?;
    let global = cfg["enabled"] == true;
    let mut out = vec![];
    if global
        || cfg["adapters"]
            .as_object()
            .context(REFRESH)?
            .iter()
            .filter(|(_, row)| row["enabled"] == true)
            .all(|(id, _)| {
                rows.iter()
                    .any(|row| row["id"] == *id && permits(state, cfg, row, available))
            })
    {
        out.push(change("", "enabled", global));
    }
    for row in rows {
        let adapter = text(row, "id");
        if !state.catalog.iter().any(|entry| entry["id"] == adapter) {
            continue;
        }
        let enabled = row["config"]["enabled"] == true;
        let allow_all = row["config"]["allow_all"] == true;
        let ready = permits(state, cfg, row, available);
        if enabled || ready {
            out.push(change(adapter, "enabled", enabled));
        }
        if allow_all || !enabled && ready {
            out.push(change(adapter, "allow_all", allow_all));
        }
    }
    Ok(out)
}

pub(super) fn offer(
    state: &State,
    cfg: &Value,
    read_id: &str,
    reply: &mut Value,
    expires: Instant,
    key: Option<[u8; 32]>,
) -> Result<Review> {
    let identity = identity(state, cfg, reply, key)?;
    let mut changes = options(state, cfg, reply, key.is_some())?;
    let mut setup = super::setup::choices(state, cfg, reply, key.is_some());
    for item in changes.iter_mut().chain(&mut setup) {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(REFRESH))?;
        item["guard"] = bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .into();
    }
    let remaining = expires
        .saturating_duration_since(Instant::now())
        .as_millis() as u64;
    ensure!(
        remaining > 0 && load(&state.config)? == *cfg && authority(state) == key,
        REFRESH
    );
    reply["policy_review"] = json!({"schema":"variant1.messaging-policy.v1","changes":changes,
        "remaining_ms":remaining,"activation":"separate"});
    reply["setup_review"] = json!({"schema":"variant1.messaging-setup.v1","changes":setup,
        "remaining_ms":remaining,"activation":"separate"});
    Ok(Review {
        setup,
        read_id: read_id.to_owned(),
        identity,
        changes,
    })
}

pub(super) fn apply(
    state: &mut State,
    msg: &Value,
    proof: Review,
    expires: Instant,
) -> Result<Value> {
    ensure!(
        msg.as_object().is_some_and(|m| m.len() == 8)
            && msg["confirmed"] == true
            && msg["client_request_id"] != proof.read_id
            && Instant::now() < expires,
        REFRESH
    );
    let expected = text(msg, "expected_policy_guard");
    let mut offered = proof
        .changes
        .into_iter()
        .find(|row| bool::from(text(row, "guard").as_bytes().ct_eq(expected.as_bytes())))
        .context(REFRESH)?;
    offered.as_object_mut().context(REFRESH)?.remove("guard");
    ensure!(
        ["adapter", "field", "previous", "value"]
            .iter()
            .all(|&k| msg[k] == offered[k]),
        REFRESH
    );
    let mut cfg = load(&state.config)?;
    let key = authority(state);
    let snapshot = projection(state, Ok(cfg.clone()));
    ensure!(
        identity(state, &cfg, &snapshot, key)? == proof.identity
            && options(state, &cfg, &snapshot, key.is_some())?.contains(&offered),
        REFRESH
    );
    let original = cfg.clone();
    let adapter = text(&offered, "adapter");
    let field = text(&offered, "field");
    let patch = if adapter.is_empty() {
        json!({"enabled":offered["value"]})
    } else {
        json!({"adapter":adapter,"config":{(field):offered["value"]}})
    };
    set(state, &mut cfg, &patch)?;
    ensure!(
        load(&state.config)? == original && authority(state) == key && Instant::now() < expires,
        REFRESH
    );
    save_policy(state, &cfg)?;
    stop_disabled(state, &cfg);
    let mut result = projection(state, Ok(cfg));
    result["policy_saved"] = offered;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::Gateway;

    #[tokio::test]
    async fn expired_guard_and_changed_transport_cannot_publish_settings() -> Result<()> {
        let root = tempfile::tempdir()?;
        let config = root.path().join("config");
        std::fs::create_dir(&config)?;
        let gateway = Gateway::open(root.path())?;
        let mut review = None;
        let read = json!({"type":"messaging:get","client_request_id":"2c78c9ba-9f03-48ef-88c1-3f6f904aed45"});
        for expire in [true, false] {
            let reply = gateway
                .handle_operator(&read, false, &mut review)
                .await
                .unwrap();
            let mut action = reply[0]["policy_review"]["changes"][0].clone();
            assert_eq!(action["adapter"], "");
            action["type"] = COMMAND.into();
            action["client_request_id"] = "f6ecc455-1e3a-4359-b111-24209e366c01".into();
            action["confirmed"] = true.into();
            action["expected_policy_guard"] =
                action.as_object_mut().unwrap().remove("guard").unwrap();
            let _local = if expire {
                review.as_mut().unwrap().expires = Instant::now();
                None
            } else {
                Some(gateway.transport("telegram", &[7u8; 32])?)
            };
            let result = gateway
                .handle_operator(&action, false, &mut review)
                .await
                .unwrap();
            assert!(review.is_none());
            assert_eq!(result[0]["type"], "messaging:error");
            assert_eq!(result[0]["client_request_id"], action["client_request_id"]);
            assert!(!config.join("messaging.json").exists());
        }
        Ok(())
    }
}
