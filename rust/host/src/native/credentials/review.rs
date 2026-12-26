use super::{field, pool, provider, Change, Request, INVALID};
use anyhow::{ensure, Context, Result};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::Path, sync::OnceLock};
use variant1_host::credentials::subscription;
use variant1_host::models::{ChatProfile, ModelAccess};

const APPLY: &str = "cloud:credential:apply";

// Preset labels from older builds remain available. Existing
// free-text labels can contain credentials and are never used as nicknames.
pub(super) fn local_label(value: &Value) -> Option<&'static str> {
    [
        "Personal",
        "Work",
        "Development",
        "Testing",
        "Production",
        "Research",
        "Backup",
    ]
    .into_iter()
    .find(|label| value == *label)
}

pub(super) fn valid_nickname(s: &str) -> bool {
    let lower = s.to_lowercase();
    !s.is_empty()
        && s.trim() == s
        && s.chars().count() <= 80
        && s.chars()
            .all(|c| c.is_alphanumeric() || " ._()+-".contains(c))
        && s.split_whitespace().all(|word| word.chars().count() <= 32)
        && !["sk-", "sk_", "bearer ", "ghp_", "xai-", "aiza"]
            .iter()
            .any(|prefix| lower.contains(prefix))
}

pub(super) fn requested_label(msg: &Value) -> Result<Option<String>> {
    if msg["type"] == APPLY && msg.get("nickname").is_some() {
        let label = msg["nickname"].as_str().context(INVALID)?;
        ensure!(
            msg.get("local_label").is_none()
                && valid_nickname(label)
                && !label.contains(field(msg, "key")),
            INVALID
        );
        return Ok(Some(label.to_owned()));
    }
    if msg["type"] != APPLY || msg.get("local_label").is_none() {
        return Ok(None);
    }
    let label = local_label(&msg["local_label"]).context(INVALID)?;
    ensure!(!label.contains(field(msg, "key")), INVALID);
    Ok(Some(label.to_owned()))
}

pub(super) fn operation(msg: &Value) -> &'static str {
    match field(msg, "operation") {
        "set" => "set",
        "add" => "add",
        "remove" => "remove",
        "clear" => "clear",
        "enable" => "enable",
        "priority" => "priority",
        "strategy" => "strategy",
        _ => "unknown",
    }
}

pub(in crate::native) fn count(cloud: &Value, name: &str, base: &str) -> Result<usize> {
    let rows = &cloud["credential_pools"][name];
    ensure!(rows.is_null() || rows.is_array(), INVALID);
    let mut ids = HashSet::new();
    for row in rows.as_array().into_iter().flatten() {
        let id = field(row, "id");
        ensure!(
            provider::id(id)
                && row["id"] == id
                && ids.insert(id)
                && !field(row, "secret").is_empty()
                && row
                    .get("base_url")
                    .is_none_or(|v| v.as_str().is_some_and(|url| url.is_empty()
                        || url.trim_end_matches('/') == base
                        || (name == "opencode-go"
                            && url.trim_end_matches('/') == provider::OLD_GO))),
            INVALID
        );
    }
    let primary = &cloud["keys"][name];
    if !primary.is_null() && primary != "" {
        ensure!(
            primary.as_str().is_some_and(|s| !s.trim().is_empty()) && ids.insert("legacy-primary"),
            INVALID
        );
    }
    Ok(ids.len())
}

fn guard(cloud: &Value, name: &str, base: &str, key: &Path) -> Result<String> {
    static SEED: OnceLock<Option<[u8; 32]>> = OnceLock::new();
    let seed = SEED
        .get_or_init(|| {
            let mut bytes = [0; 32];
            getrandom::fill(&mut bytes).ok().map(|_| bytes)
        })
        .as_ref()
        .context(INVALID)?;
    let mut digest = Sha256::new();
    digest.update(key.as_os_str().as_encoded_bytes());
    digest.update([0]);
    serde_json::to_writer(
        &mut digest,
        &(
            name,
            base,
            &cloud["keys"][name],
            &cloud["credential_pools"][name],
            &cloud["pool_strategies"][name],
            &cloud["credential_revisions"][name],
            &cloud["provider_options"][name],
            &cloud["oauth"][name],
            &cloud["xai_credential_policy"],
        ),
    )?;
    let mut mac = Hmac::<Sha256>::new_from_slice(seed)?;
    mac.update(&digest.finalize());
    Ok(format!("{:x}", mac.finalize().into_bytes()))
}

pub(in crate::native) fn offer(
    settings: &Value,
    name: &str,
    key: &Path,
    view: &Value,
) -> Result<Value> {
    let cloud = &settings["cloud"];
    let fixed = ChatProfile::builtin_base(name).context(INVALID)?;
    let dormant = subscription::xai_key_setup(cloud, name);
    ensure!(
        fixed.starts_with("https://")
            && provider::target(settings, name)? == fixed
            && (dormant || ModelAccess::permits_shared_key(cloud, name))
            && (cloud["oauth"][name].is_null()
                || cloud["oauth"][name]
                    .as_object()
                    .is_some_and(|m| m.is_empty())),
        INVALID
    );
    let count = count(cloud, name, fixed)?;
    let revision = view["revision"].as_u64().context(INVALID)?;
    ensure!(
        revision < u64::MAX
            && view["items"]
                .as_array()
                .is_some_and(|rows| rows.len() == count),
        INVALID
    );
    let guard = guard(cloud, name, fixed, key)?;
    // Older malformed rows can still be replaced or removed. Don't offer
    // controls based on a guessed enabled bit, priority or pool strategy.
    let strategy = &cloud["pool_strategies"][name];
    let controls = !dormant
        && (strategy.is_null()
            || matches!(strategy.as_str(), Some("" | "priority" | "round_robin")))
        && cloud["credential_pools"][name]
            .as_array()
            .into_iter()
            .flatten()
            .all(|row| {
                row.get("enabled").is_none_or(Value::is_boolean)
                    && row.get("priority").is_none_or(Value::is_i64)
            });
    let mut review = json!({"guard":guard,"base_url":fixed,"count":count,"revision":revision,
        "pool_controls":controls, "custom_nickname":controls,"single_key_strategy":controls});
    if dormant {
        review["xai_key_only"] = true.into();
    }
    Ok(review)
}

pub(super) struct Review {
    single: bool,
    key_mode_confirmed: bool,
    guard: String,
    base: String,
}

impl Review {
    pub(super) fn read(msg: &Value, request: &Request) -> Result<Option<Self>> {
        let key_mode_confirmed = msg.get("key_mode_confirmed").is_some();
        if key_mode_confirmed {
            ensure!(
                msg["type"] == APPLY
                    && request.provider == "xai"
                    && request.operation == "set"
                    && msg["key_mode_confirmed"] == true,
                INVALID
            );
        }
        if field(msg, "type") != APPLY {
            ensure!(msg.get("expected_guard").is_none(), INVALID);
            return Ok(None);
        }
        let guard = field(msg, "expected_guard");
        let base = ChatProfile::builtin_base(&request.provider).context(INVALID)?;
        ensure!(
            msg["type"] == APPLY
                && msg["provider"] == request.provider
                && msg["approved"] == true
                && msg["operation"] == request.operation
                && msg["base_url"] == base
                && !request.request.is_empty()
                && msg["request_id"] == request.request
                && request.expected.is_some()
                && msg["expected_guard"] == guard
                && guard.len() == 64
                && guard
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            INVALID
        );
        let extra = match request.operation {
            "set" | "add" => {
                let key = msg["key"].as_str().context(INVALID)?;
                ensure!(
                    (1..=16384).contains(&key.len())
                        && key.bytes().all(|b| b.is_ascii_graphic() && b != b','),
                    INVALID
                );
                1 + usize::from(requested_label(msg)?.is_some())
            }
            "remove" => {
                ensure!(msg["credential_id"].is_string(), INVALID);
                1
            }
            "enable" => {
                ensure!(
                    msg["credential_id"].is_string() && msg["enabled"].is_boolean(),
                    INVALID
                );
                2
            }
            "priority" => {
                ensure!(msg["credential_id"].is_string(), INVALID);
                super::priority(&msg["priority"])?;
                2
            }
            "strategy" => {
                ensure!(
                    matches!(msg["strategy"].as_str(), Some("priority" | "round_robin")),
                    INVALID
                );
                1 + usize::from(msg["single_key"] == true)
            }
            "clear" => 0,
            _ => anyhow::bail!(INVALID),
        };
        ensure!(
            msg.as_object().context(INVALID)?.len() == 8 + extra + usize::from(key_mode_confirmed),
            INVALID
        );
        Ok(Some(Self {
            single: msg["single_key"] == true,
            key_mode_confirmed,
            guard: guard.to_owned(),
            base: base.to_owned(),
        }))
    }

    pub(super) fn verify(
        &self,
        settings: &Value,
        key: &Path,
        request: &Request,
        change: &Change,
    ) -> Result<()> {
        let name = &request.provider;
        let view = pool::snapshot(settings, name, "")?;
        let current = offer(settings, name, key, &view)?;
        ensure!(
            current["guard"] == self.guard
                && current["base_url"] == self.base
                && current["revision"].as_u64() == request.expected,
            INVALID
        );
        let rows = view["items"].as_array().context(INVALID)?;
        let controls = current["pool_controls"] == true;
        let dormant = current["xai_key_only"] == true;
        ensure!(
            self.key_mode_confirmed == (dormant && matches!(change, Change::Save { .. })),
            INVALID
        );
        let allowed = match change {
            Change::Clear => rows.len() == 1,
            Change::Save {
                replace,
                local_label,
                ..
            } => {
                (!dormant || *replace)
                    && (controls || local_label.is_none())
                    && (if *replace {
                        rows.len() <= 1
                    } else {
                        !rows.is_empty()
                    })
            }
            Change::Remove(id) => rows.len() > 1 && rows.iter().any(|row| row["id"] == *id),
            Change::Enable(id, enabled) => {
                controls
                    && rows
                        .iter()
                        .any(|row| row["id"] == *id && row["enabled"] != *enabled)
            }
            Change::Priority(id, priority) => {
                controls
                    && rows
                        .iter()
                        .any(|row| row["id"] == *id && row["priority"] != *priority)
            }
            Change::Strategy(strategy) => {
                controls
                    && (if self.single {
                        rows.len() == 1
                    } else {
                        rows.len() > 1
                    })
                    && view["strategy"] != *strategy
            }
            Change::List => false,
        };
        ensure!(allowed, INVALID);
        Ok(())
    }
}
