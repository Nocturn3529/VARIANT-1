use super::{catalog::Snapshot, field, Native};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use variant1_host::models::{AdmittedRequest, InputSize};

#[derive(Clone, Default)]
pub(super) struct Sample {
    mode: String,
    provider: String,
    model: String,
    captured_at: Option<f64>,
    manifest_id: String,
    measurement: &'static str,
    total: u64,
    cached: Option<u64>,
    reserve: u32,
    weights: InputSize,
}

impl Sample {
    pub(super) fn measured(route: &Value, admitted: &AdmittedRequest, frame: &Value) -> Self {
        let counts = &frame["usage"];
        let input = counts["input_tokens"].as_u64();
        let total = input.map_or(admitted.prompt_tokens, |raw| {
            counts["prompt_token_volume"].as_u64().unwrap_or(raw)
        });
        Self {
            mode: field(route, "mode").into(),
            provider: field(route, "provider").into(),
            model: field(route, "model").into(),
            captured_at: frame["captured_at"].as_f64(),
            manifest_id: field(frame, "manifest_id").into(),
            measurement: if input.is_some() {
                "provider_reported"
            } else if admitted.exact {
                "llama_input_tokens"
            } else {
                "estimated"
            },
            total,
            cached: counts["cached_input_tokens"]
                .as_u64()
                .filter(|&n| input.is_some() && n <= total),
            reserve: admitted.output_reserve,
            weights: admitted.input_size,
        }
    }

    fn matches(&self, route: &Value) -> bool {
        route["mode"] == self.mode
            && route["provider"] == self.provider
            && route["model"] == self.model
    }

    fn projected(history: &[Value]) -> Self {
        let total = InputSize::projected(history);
        Self {
            total,
            measurement: "estimated_projection",
            weights: InputSize {
                messages: total,
                ..InputSize::default()
            },
            ..Self::default()
        }
    }

    fn categories(&self, limit: Option<u64>) -> Vec<Value> {
        let weights = [
            self.weights.messages,
            self.weights.tools,
            self.weights.other,
        ];
        let sum = u128::from(self.weights.total()).max(1);
        let numerators = weights.map(|weight| u128::from(weight) * u128::from(self.total));
        let mut tokens = numerators.map(|n| (n / sum) as u64);
        let mut order = [0, 1, 2];
        order.sort_by_key(|&i| std::cmp::Reverse((numerators[i] % sum, weights[i])));
        let remaining = self.total - tokens.iter().sum::<u64>();
        for i in order.into_iter().take(remaining as usize) {
            tokens[i] += 1;
        }
        [
            ("messages", "Messages", tokens[0]),
            ("tools", "Tools", tokens[1]),
            ("skills", "Skills", 0),
            ("mcps", "MCPs", 0),
            ("plugins", "Plugins", 0),
            ("memory", "Memory", 0),
            ("other", "Other", tokens[2]),
        ]
        .into_iter()
        .map(|(id, label, n)| json!({"id":id,"label":label,"tokens":n,"percent":percent(n,limit)}))
        .collect()
    }
}

fn percent(count: u64, limit: Option<u64>) -> f64 {
    limit.filter(|&n| n > 0).map_or(0., |n| {
        ((count.min(n) as f64 * 1000.) / n as f64).round_ties_even() / 10.
    })
}

impl Native {
    pub(super) async fn input_meter(
        &self,
        chat: &str,
        request: &str,
        route: &Value,
        catalog: &Snapshot<'_>,
    ) -> Result<Value> {
        let model = catalog.resolve(route);
        let local = catalog.local_status(route);
        let limit = local
            .as_ref()
            .and_then(|s| s["effective_context"].as_u64())
            .or_else(|| model.and_then(|m| m.limit))
            .filter(|&n| n > 0);
        let options = model.map(|m| m.reasoning_options()).unwrap_or_default();
        let previous = self
            .usage
            .lock()
            .unwrap()
            .get(chat)
            .filter(|s| s.matches(route))
            .cloned();
        let sample = if let Some(sample) = previous {
            sample
        } else if let Some(pin) = catalog.projection_route(route) {
            let id = chat.to_owned();
            let expected = route.clone();
            self.db(move |store| {
                let head = store.head(&id)?;
                ensure!(
                    store.model_route(&id)?.as_ref() == Some(&expected),
                    "model changed"
                );
                let view = store.inspect_projection(&head, &pin)?;
                let messages = view["messages"]
                    .as_array()
                    .context("invalid session projection")?;
                Ok(if messages.is_empty() {
                    Sample::default()
                } else {
                    Sample::projected(messages)
                })
            })
            .await?
        } else {
            Sample::default()
        };
        let used = sample.total;
        let mut frame = json!({"type":"chat:context","schema":"variant1.session-context.v1",
            "session_id":chat,"request_id":request,"model_configured":model.is_some() || local.is_some(),
            "captured_at":sample.captured_at,"manifest_id":sample.manifest_id,
            "status":if sample.measurement.is_empty(){"empty"}else{"ready"},
            "route":field(route,"mode"),"provider":field(route,"provider"),"model":field(route,"model"),
            "reasoning_effort":route["reasoning_effort"].as_str().or_else(||options["default_reasoning_effort"].as_str()).unwrap_or_default(),
            "reasoning_efforts":options["reasoning_efforts"].as_array().map(Vec::as_slice).unwrap_or_default(),
            "used_tokens":used,"context_limit_tokens":limit,"available_tokens":limit.map(|n|n.saturating_sub(used)),
            "cached_input_tokens":sample.cached.unwrap_or_default(),"cached_input_tokens_reported":sample.cached.is_some(),
            "output_reserve_tokens":sample.reserve,"measurement":sample.measurement,
            "percent_used":percent(used,limit),"category_measurement":"estimated","categories":sample.categories(limit)});
        if let Some(enabled) = route["reasoning_enabled"]
            .as_bool()
            .or_else(|| options["reasoning_default_enabled"].as_bool())
        {
            frame["reasoning_enabled"] = enabled.into();
        }
        Ok(frame)
    }
}
