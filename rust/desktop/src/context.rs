use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Default)]
pub struct Usage {
    pub latest: Option<Input>,
    pub projection: Option<u64>,
    // A route can advertise its context size before the first request.
    pub window: Option<u64>,
    pub previous: bool,
    request: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Input {
    pub tokens: u64,
    pub limit: Option<u64>,
    pub estimated: bool,
    pub cached: Option<u64>,
    pub(crate) captured: Option<f64>,
    pub(crate) reserve: Option<u64>,
    pub(crate) breakdown: Option<[u64; 3]>,
}

impl Input {
    // The native meter apportions input across these three categories.
    // Older placeholder categories are zero, not additional measurements.
    fn breakdown(msg: &Value, tokens: u64) -> Option<[u64; 3]> {
        if msg["category_measurement"] != "estimated" {
            return None;
        }
        let mut parts = [None; 3];
        for row in msg["categories"].as_array()? {
            let n = row["tokens"].as_u64()?;
            let slot = match row["id"].as_str()? {
                "messages" => 0,
                "tools" => 1,
                "other" => 2,
                _ if n == 0 => continue,
                _ => return None,
            };
            if parts[slot].replace(n).is_some() {
                return None;
            }
        }
        let counts = [parts[0]?, parts[1]?, parts[2]?];
        (counts[0].checked_add(counts[1])?.checked_add(counts[2])? == tokens).then_some(counts)
    }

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
        self.window = None;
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
        self.window = msg["context_limit_tokens"].as_u64().filter(|n| *n > 0);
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
            limit: self.window,
            estimated: measurement.starts_with("estimated"),
            captured,
            cached,
            reserve: msg["output_reserve_tokens"].as_u64(),
            breakdown: Input::breakdown(msg, tokens),
        });
        self.projection = None;
        self.previous = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_session_shows_only_the_current_routes_advertised_limit() {
        let mut usage = Usage::default();
        let request = usage.refresh("one");
        let route = json!({"model":"local"});
        let mut reply = json!({"type":"chat:context", "model":"other",
            "request_id":request["request_id"], "used_tokens":0,
            "status":"empty", "context_limit_tokens":8192});
        usage.receive(&reply, &route);
        assert_eq!(usage.window, None);
        reply["model"] = json!("local");
        usage.receive(&reply, &route);
        assert_eq!(usage.window, Some(8192));
        assert!(usage.latest.is_none());
        usage.disconnect();
        usage.receive(&reply, &route);
        assert_eq!(usage.window, None);
    }

    #[test]
    fn labels_follow_the_real_sample_not_an_estimated_projection() {
        let sample = json!({"captured_at":123.5,"measurement":"provider_reported",
             "model":"local","used_tokens":75,"context_limit_tokens":120,
             "output_reserve_tokens":30,"category_measurement":"estimated",
             "categories":[{"id":"other","tokens":0},{"id":"skills","tokens":0},
              {"id":"messages","tokens":60},{"id":"tools","tokens":15}]});
        let mut usage = Usage::default();
        usage.receive(&sample, &Value::Null);
        let input = usage.latest.as_ref().unwrap();
        assert_eq!(input.breakdown, Some([60, 15, 0]));
        assert_eq!(input.reserve, Some(30));
        assert_eq!(input.remaining(), Some(45));
        usage.receive(
            &json!({"captured_at":124,"model":"local",
            "measurement":"estimated_projection","used_tokens":12}),
            &Value::Null,
        );
        assert!(usage.previous);
        assert_eq!(usage.latest.unwrap().captured, Some(123.5));
        for bad in [
            json!({"id":"messages","tokens":0}),
            json!({"id":"other","tokens":u64::MAX}),
            json!({"id":"unknown","tokens":1}),
        ] {
            let mut malformed = sample.clone();
            malformed["categories"][0] = bad;
            assert_eq!(Input::breakdown(&malformed, 75), None);
        }
        assert_eq!(Input::breakdown(&sample, 74), None);
    }
}
