use super::STALE;
use crate::native::speech::{bound_url, field, Speech, SpeechTarget};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

pub(super) fn destination(cap: &str, id: &str, cfg: &Value) -> Option<String> {
    let target = match id {
        "local" | "piper" | "kittentts" | "neutts" => return Some("local".into()),
        "edge" => return Some("Microsoft Edge".into()),
        "kokoro" => {
            let base = field(&cfg["tts"]["kokoro"], "base_url").trim_end_matches('/');
            if base.is_empty() {
                return Some("local".into());
            }
            base.to_owned()
        }
        _ => {
            let provider = SpeechTarget::new(cap, id, cfg).ok()?;
            if provider.requested_base == provider.trusted_base {
                return Some(provider.requested_base);
            }
            provider.requested_base
        }
    };
    bound_url(&target).ok()?;
    let url = reqwest::Url::parse(&target).ok()?;
    let host = url
        .host_str()?
        .trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .ok()?;
    (host.is_loopback() && matches!(url.path(), "/" | "/v1" | "/api/v1")).then_some(target)
}

pub(super) fn label(raw: &str) -> &str {
    if raw.len() <= 160
        && raw
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._- ".contains(&c))
    {
        raw
    } else {
        ""
    }
}

pub(super) fn voice(speech: &Speech, cfg: &Value) -> Result<Value> {
    let state = speech.state();
    let mut view = json!({});
    for cap in ["tts", "stt"] {
        let selected = label(field(&state[cap], "provider"));
        let mut providers = vec![];
        for row in state[cap]["providers"].as_array().context(STALE)? {
            let id = field(row, "id");
            let dest = destination(cap, id, cfg);
            let kind = if id == "kokoro" && dest.as_deref() != Some("local") {
                "cloud"
            } else {
                field(row, "kind")
            };
            let voices = row["voices"].as_array().cloned().unwrap_or_default();
            let active = if cap == "tts" {
                speech.selected_voice(id)
            } else {
                String::new()
            };
            providers.push(json!({"id":id,"name":row["name"],"kind":kind,
                "available":dest.is_some()&&row["available"]==true,
                "configured":row["configured"]==true,"destination":dest.unwrap_or_default(),
                "voice":label(&active),"voices":voices}));
        }
        let available = providers
            .iter()
            .any(|p| p["id"] == selected && p["available"] == true);
        view[cap] = json!({"provider":selected,"available":available,"providers":providers});
    }
    view["tts"]["enabled"] = state["tts"]["enabled"].clone();
    view["tts"]["speed"] = state["tts"]["speed"].clone();
    view["tts"]["voice"] = label(field(&state["tts"], "voice")).into();
    Ok(view)
}

pub(super) fn validate(view: &Value, key: &str, value: &Value) -> Result<()> {
    match key {
        "speed" => ensure!(
            value.as_f64().is_some_and(|v| (0.25..=4.0).contains(&v)),
            STALE
        ),
        "auto_tts" => ensure!(
            value == false || (value == true && view["tts"]["available"] == true),
            STALE
        ),
        "tts_provider" | "stt_provider" => {
            let cap = &key[..3];
            ensure!(
                view[cap]["providers"]
                    .as_array()
                    .context(STALE)?
                    .iter()
                    .any(|p| p["available"] == true && p["id"] == *value),
                STALE
            );
        }
        "voice" => ensure!(
            view["tts"]["providers"]
                .as_array()
                .context(STALE)?
                .iter()
                .any(|p| p["id"] == view["tts"]["provider"]
                    && p["available"] == true
                    && p["voices"]
                        .as_array()
                        .is_some_and(|choices| choices.contains(value))),
            STALE
        ),
        _ => bail!(STALE),
    }
    Ok(())
}
