use super::{field, stamp, Review, SpeechHost, SpeechTarget, CREDENTIAL, STALE};
use crate::native::speech::{provider_stamp, service_key, Access};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{sync::Weak, time::Instant};
use zeroize::Zeroizing;

fn stored(access: &Access, target: &SpeechTarget, cloud: &Value) -> Option<bool> {
    let name = service_key(target.capability, target.provider).ok()?;
    let legacy = match cloud["keys"].get(&name) {
        Some(v) => !v.as_str()?.is_empty(),
        None => false,
    };
    let pooled = match cloud["credential_pools"].get(&name) {
        None => false,
        Some(rows) => match rows.as_array()?.as_slice() {
            [] => false,
            [row] if !legacy && row["enabled"] != false && !field(row, "secret").is_empty() => true,
            _ => return None,
        },
    };
    let present = pooled || legacy;
    if let Some(binding) = access.bindings.get(&name) {
        if binding.signature != provider_stamp(cloud, &name).ok()?
            || (present && !binding.permits(target, false))
        {
            return None;
        }
    } else if present
        || cloud["keys"].get(&name).is_some()
        || cloud["credential_pools"].get(&name).is_some()
    {
        return None;
    }
    Some(present)
}

pub(super) fn listing(
    voice: &Value,
    config: &Value,
    settings: &Value,
    access: Option<&Access>,
) -> Value {
    let mut items = Vec::new();
    if let Some(access) = access {
        for cap in ["stt", "tts"] {
            for row in voice[cap]["providers"].as_array().into_iter().flatten() {
                let Ok(target) = SpeechTarget::new(cap, field(row, "id"), config) else {
                    continue;
                };
                if target.requested_base != target.trusted_base
                    || row["destination"] != target.trusted_base
                {
                    continue;
                }
                if let Some(present) = stored(access, &target, &settings["cloud"]) {
                    items.push(json!({"capability":cap,"provider":target.provider,
                        "destination":target.trusted_base,"stored":present,
                        "shared_provider":target.shared_provider.unwrap_or_default()}));
                }
            }
        }
    }
    json!({"schema":"variant1.speech-credentials.v1","access":access.is_some(),"items":items})
}

impl Review {
    pub(super) fn credential(&self, mut input: Value, scope: &Weak<()>) -> Result<()> {
        let key = input
            .as_object_mut()
            .context(STALE)?
            .remove("key")
            .map(|v| match v {
                Value::String(key) => Some(Zeroizing::new(key)),
                _ => None,
            });
        let ticket = self.take(&input)?;
        let key = key.map(|v| v.context(STALE)).transpose()?;
        ensure!(
            input.as_object().is_some_and(|o| o.len() == 9)
                && input["type"] == CREDENTIAL
                && input["expected_revision"] == ticket.id
                && input["request_id"] != ticket.request
                && ticket.scope.ptr_eq(scope),
            STALE
        );
        match &key {
            Some(value) => ensure!(
                input["operation"] == "set"
                    && !value.is_empty()
                    && value.len() <= 8192
                    && value.bytes().all(|b| b.is_ascii_graphic()),
                STALE
            ),
            None => ensure!(input["operation"] == "clear", STALE),
        }
        self.speech.inspect_config(|config| {
            let voice = self.confirm(config, &ticket)?;
            let item = voice["credentials"]["items"]
                .as_array()
                .context(STALE)?
                .iter()
                .find(|row| {
                    ["capability", "provider", "destination"]
                        .iter()
                        .all(|k| row[*k] == input[*k])
                })
                .context(STALE)?;
            ensure!(key.is_some() || item["stored"] == true, STALE);
            let target =
                SpeechTarget::new(field(item, "capability"), field(item, "provider"), config)?;
            self.host
                .change_credential(&target, key.as_ref().map(|k| k.as_str()), |settings, _| {
                    ensure!(
                        stamp(settings)? == ticket.settings
                            && ticket.expires > Instant::now()
                            && ticket.scope.strong_count() != 0,
                        STALE
                    );
                    Ok(())
                })
        })?;
        self.host
            .broadcast(json!({"type":"engine","voice":self.speech.state()}));
        Ok(())
    }
}
