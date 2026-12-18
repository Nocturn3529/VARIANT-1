use super::field;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use variant1_host::models::Usage;

#[derive(Default)]
pub(super) struct Totals {
    pub(super) provider_summaries: Vec<Value>,
    pub(super) attempts: u64,
    pub(super) concluded: bool,
    pub(super) inference_time: f64,
    input: u64,
    output: u64,
    cached: u64,
    total: u64,
    cost: f64,
    incomplete_cost: bool,
    incomplete_tokens: bool,
}

impl Totals {
    pub(super) fn add(&mut self, usage: &Usage, frame: &Value, cost: Option<f64>) {
        let counts = &frame["usage"];
        self.incomplete_cost |= cost.is_none();
        self.cost += cost.unwrap_or_default();
        self.incomplete_tokens |= usage.total_tokens.is_none()
            && (usage.input_tokens.is_none() || usage.output_tokens.is_none());
        let (input, output) = (
            counts["prompt_token_volume"].as_u64().unwrap_or_default(),
            super::usage::billable_output(frame),
        );
        self.input = self.input.saturating_add(input);
        self.output = self.output.saturating_add(output);
        self.cached = self
            .cached
            .saturating_add(usage.cached_tokens.unwrap_or_default());
        self.total = self.total.saturating_add(
            counts["token_volume"]
                .as_u64()
                .unwrap_or_default()
                .max(input.saturating_add(output))
                .min(1_000_000_000_000),
        );
    }

    pub(super) fn receipt(
        &self,
        run: &str,
        status: &str,
        route: &Value,
        started: Instant,
        steps: &[Value],
    ) -> Value {
        let mut statuses = BTreeMap::<&str, usize>::new();
        for step in steps {
            *statuses.entry(field(step, "status")).or_default() += 1;
        }
        let reason = match status {
            "cancelled" => "cancelled",
            "ok" if self.concluded => "concluded_effect",
            "ok" => "completed",
            _ if statuses.contains_key("unknown_effect") => "unknown_effect",
            _ => "failed",
        };
        let cost = format!("{:.8}", self.cost)
            .parse::<f64>()
            .unwrap_or(self.cost);
        let duration = started.elapsed().as_secs_f64();
        let wall_time = format!("{duration:.3}").parse::<f64>().unwrap_or(duration);
        let direct = json!({"prompt_tokens":self.input,"completion_tokens":self.output,
            "cost_usd":cost,"cost_known":!self.incomplete_cost,"tokens_known":!self.incomplete_tokens,
            "total_tokens":self.total,"cached_input_tokens":self.cached,"llm_calls":self.attempts});
        let mut receipt = direct.clone();
        let data = json!({
            "run_id":run, "status":status, "terminal_reason":reason,
            "llm_calls_by_category":{"agent":self.attempts},"provider_attempts":self.attempts,
            "routes":[route["provider"]],"models":[route["model"]],"direct_usage":direct,
            "tool_calls":steps.len(),"tool_sequence":vec!["ipython";steps.len().min(64)],
            "tool_sequence_truncated":steps.len()>64,"tool_calls_by_name":{"ipython":steps.len()},
            "tool_results_by_status":statuses,"tool_result_count":steps.len(),
            "wall_time_s":wall_time,"inference_time_s":self.inference_time,
            "settled":true,"settled_at":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64(),
        });
        receipt
            .as_object_mut()
            .unwrap()
            .extend(data.as_object().unwrap().clone());
        receipt
    }
}
