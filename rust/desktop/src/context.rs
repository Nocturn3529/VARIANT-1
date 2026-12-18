use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Default)]
pub struct Usage {
    pub latest: Option<Input>,
    pub projection: Option<u64>,
    pub previous: bool,
    request: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Input {
    pub tokens: u64,
    pub limit: Option<u64>,
    pub estimated: bool,
    pub cached: Option<u64>,
    captured: Option<f64>,
}

impl Input {
    pub fn fraction(&self) -> Option<f32> {
        self.limit.map(|n| (self.tokens as f32 / n as f32).min(1.))
    }

    pub fn remaining(&self) -> Option<u64> {
        self.limit.map(|n| n.saturating_sub(self.tokens))
    }
}

impl Usage {
    pub fn refresh(&mut self, owner: &str) -> Value {
        let id = Uuid::new_v4().to_string();
        self.request = Some(id.clone());
        json!({"type":"chat:context","id":owner,"request_id":id})
    }

    pub fn disconnect(&mut self) {
        self.request = None;
        self.projection = None;
        self.previous = self.latest.is_some();
    }

    pub fn receive(&mut self, msg: &Value, route: &Value) {
        let request = msg["request_id"].as_str().filter(|s| !s.is_empty());
        if request.is_some() && request != self.request.as_deref() {
            return;
        }
        for (key, selected) in [
            ("route", "mode"),
            ("provider", "provider"),
            ("model", "model"),
        ] {
            if let Some(incoming) = msg[key].as_str().filter(|s| !s.is_empty())
                && route[selected]
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s != incoming)
            {
                return;
            }
        }
        let captured = msg["captured_at"].as_f64();
        if request.is_none()
            && (captured.is_none() || msg["model"].as_str().is_none_or(str::is_empty))
        {
            return;
        }
        if request.is_some() {
            self.request = None;
        }
        if self
            .latest
            .as_ref()
            .and_then(|v| v.captured)
            .zip(captured)
            .is_some_and(|(prev, next)| next < prev)
        {
            return;
        }
        let measurement = msg["measurement"].as_str().unwrap_or_default();
        let Some(tokens) = msg["used_tokens"]
            .as_u64()
            .filter(|_| msg["status"] != "empty" && measurement != "pending")
        else {
            self.projection = None;
            self.previous = self.latest.is_some();
            return;
        };
        if measurement == "estimated_projection" {
            self.projection = Some(tokens);
            self.previous = self.latest.is_some();
            return;
        }
        let cached = msg["cached_input_tokens"].as_u64().filter(|n| {
            *n <= tokens
                && (msg["cached_input_tokens_reported"] == true
                    || (msg.get("cached_input_tokens_reported").is_none() && *n > 0))
        });
        self.latest = Some(Input {
            tokens,
            limit: msg["context_limit_tokens"].as_u64().filter(|n| *n > 0),
            estimated: measurement.starts_with("estimated"),
            captured,
            cached,
        });
        self.projection = None;
        self.previous = false;
    }
}
