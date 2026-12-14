use super::{field, Catalog, CoolingDown, Policy, Recovery};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Weak,
    time::{Duration, Instant},
};
use variant1_host::models::{ChatProfile, ModelCatalog, RequestKind, ResponseError, StreamError};

const MAX_DELAY: u64 = 14_400;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    provider: String,
    model: String,
    wire: String,
}

impl Key {
    fn new(route: &Value, profile: &ChatProfile) -> Self {
        let provider = field(route, "provider");
        Self {
            provider: provider.into(),
            model: profile.model().into(),
            wire: profile.wire_identity(provider, ""),
        }
    }
}

struct Deadline {
    observed: Instant,
    expires: Instant,
    count: u32,
}

#[derive(Default)]
pub(super) struct Cooldowns {
    generation: Weak<ModelCatalog>,
    entries: HashMap<Key, Deadline>,
}

impl Cooldowns {
    fn bind(&mut self, generation: &Weak<ModelCatalog>) {
        if !self.generation.ptr_eq(generation) {
            self.entries.clear();
            self.generation = generation.clone();
        }
    }

    fn remaining(&self, key: &Key) -> u64 {
        self.entries.get(key).map_or(0, |item| {
            item.expires
                .saturating_duration_since(Instant::now())
                .as_secs_f64()
                .ceil() as u64
        })
    }

    fn failed(&mut self, key: Key, retry_after: Option<u64>) -> u64 {
        let now = Instant::now();
        self.entries
            .retain(|_, item| now.duration_since(item.observed).as_secs() <= MAX_DELAY);
        let count = self.entries.get(&key).map_or(0, |item| item.count);
        let delay = retry_after
            .filter(|seconds| *seconds > 0)
            .unwrap_or_else(|| 60u64 << count.min(8))
            .min(MAX_DELAY);
        let expires = now + Duration::from_secs(delay);
        let expires = self
            .entries
            .get(&key)
            .map_or(expires, |prior| prior.expires.max(expires));
        self.entries.insert(
            key,
            Deadline {
                observed: now,
                expires,
                count: count.saturating_add(1),
            },
        );
        expires.saturating_duration_since(now).as_secs_f64().ceil() as u64
    }
}

pub(in crate::native) struct Permit<'a> {
    owner: &'a Recovery,
    policy: &'a Policy,
    key: Key,
    generation: Weak<ModelCatalog>,
    issued: Instant,
}

impl Recovery {
    pub(in crate::native) fn admit<'a>(
        &'a self,
        policy: &'a Policy,
        route: &Value,
        profile: &ChatProfile,
        catalog: &Catalog,
    ) -> Result<Permit<'a>> {
        let key = Key::new(route, profile);
        let generation = catalog.model_generation();
        if policy.config["enabled"] == true {
            let mut cooldowns = self
                .cooldowns
                .lock()
                .ok()
                .context("Provider cooldowns unavailable.")?;
            cooldowns.bind(&generation);
            let remaining = cooldowns.remaining(&key);
            ensure!(remaining == 0, CoolingDown(remaining));
        }
        Ok(Permit {
            owner: self,
            policy,
            key,
            generation,
            issued: Instant::now(),
        })
    }
}

impl Permit<'_> {
    pub(in crate::native) fn finish(
        self,
        catalog: &Catalog,
        frame: &Value,
        receipt: &Value,
        error: Option<ResponseError>,
        first_chat_request: bool,
        history: &[Value],
    ) -> Option<Value> {
        if self.policy.config["enabled"] != true
            || self.owner.policy().revision != self.policy.revision
            || !self.generation.ptr_eq(&catalog.model_generation())
        {
            return None;
        }
        let mut deadlines = self.owner.cooldowns.lock().ok()?;
        if !deadlines.generation.ptr_eq(&self.generation) {
            return None;
        }
        let status = match error {
            None if frame["outcome"] == "succeeded" => {
                if deadlines
                    .entries
                    .get(&self.key)
                    .is_some_and(|entry| self.issued >= entry.observed)
                {
                    deadlines.entries.remove(&self.key);
                }
                return None;
            }
            Some(ResponseError::Status(status)) if receipt["limits"]["status_code"] == status => {
                status
            }
            Some(ResponseError::Stream(StreamError::ProviderError))
                if receipt["limits"]["status_code"] == 200
                    && receipt["limits"]["stream_error"] == true =>
            {
                u16::try_from(receipt["limits"]["stream_status_code"].as_u64()?).ok()?
            }
            _ => return None,
        };
        let reason = match status {
            401 => "authentication",
            402 => "quota",
            404 => "model_unavailable",
            429 => "rate_limit",
            _ => return None,
        };
        let cooldown = if matches!(status, 402 | 429) {
            let after = field(&receipt["limits"], "retry_after").parse().ok();
            deadlines.failed(self.key.clone(), after)
        } else {
            0
        };
        drop(deadlines);
        if !first_chat_request
            || frame["run"]["source"] != "chat"
            || frame["outcome"] != "failed"
            || frame["ttft_ms"].is_number()
            || !frame["usage"].is_null()
        {
            return None;
        }
        let config = &self.policy.config;
        let remaining = config["max_attempts"].as_u64()?.saturating_sub(1);
        let mut seen = HashSet::from([self.key.clone()]);
        let mut eligible = Vec::new();
        let mut unavailable = Vec::new();
        for (index, route) in config["fallback_routes"].as_array()?.iter().enumerate() {
            let rejected = |reason: &str| json!({"index":index,"reason":reason});
            let Some(normalized) = catalog.normalized_route(route) else {
                unavailable.push(rejected("unavailable"));
                continue;
            };
            if normalized["mode"] == "local" {
                unavailable.push(rejected("manual_local_selection_required"));
                continue;
            }
            let Some(profile) = catalog.profile_for(&normalized) else {
                unavailable.push(rejected("unavailable"));
                continue;
            };
            let key = Key::new(&normalized, &profile);
            if !seen.insert(key.clone()) {
                unavailable.push(rejected("duplicate_route"));
                continue;
            }
            if self.owner.cooldowns.lock().ok()?.remaining(&key) > 0 {
                unavailable.push(rejected("cooldown"));
                continue;
            }
            if catalog
                .snapshot()
                .preflight(RequestKind::Chat, &normalized, history, None)
                .is_err()
            {
                unavailable.push(rejected("context"));
                continue;
            }
            if remaining == 0 {
                unavailable.push(rejected("attempt_budget_exhausted"));
                continue;
            }
            eligible.push(normalized);
        }
        if !self.generation.ptr_eq(&catalog.model_generation())
            || self.owner.policy().revision != self.policy.revision
        {
            return None;
        }
        Some(json!({
            "type":"provider-recovery:offer","session_id":frame["run"]["session_id"],
            "run_id":frame["run"]["run_id"], "manifest_id":frame["manifest_id"],
            "revision":self.policy.revision,"reason":reason,"status_code":status,
            "cooldown_seconds":cooldown,"remaining_attempts":remaining,
            "automatic":false,"confirmation_required":true,
            "eligible":eligible,"unavailable":unavailable
        }))
    }
}
