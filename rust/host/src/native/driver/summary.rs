use super::{field, secret, send, Admission, Outcome};
use serde_json::{json, Value};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_CHARS: usize = 16_000;
const SUFFIX: &str = "\n[Summary truncated]";

fn available(route: &Value, payload: &Value) -> bool {
    let reasoning = &payload["reasoning"];
    let config = &payload["generationConfig"];
    let disabled = |s: &str| s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("off");
    route["mode"] == "cloud"
        && route["reasoning_enabled"] != false
        && !disabled(field(route, "reasoning_effort"))
        && reasoning != false
        && reasoning["enabled"] != false
        && reasoning["exclude"] != true
        && !disabled(field(reasoning, "effort"))
        && !disabled(field(payload, "reasoning_effort"))
        && payload["thinking"]["type"] != "disabled"
        && payload["reasoning_budget"] != 0
        && payload["chat_template_kwargs"]["enable_thinking"] != false
        && ["thinkingConfig", "thinking_config"].iter().all(|key| {
            let thinking = &config[*key];
            thinking["includeThoughts"] != false
                && thinking["include_thoughts"] != false
                && thinking["thinkingBudget"] != 0
                && thinking["thinking_budget"] != 0
        })
}

pub(super) struct PublicSummary<'a> {
    owner: Option<&'a Admission>,
    segment: u64,
    id: String,
    started: u64,
    text: String,
    remaining: usize,
    revision: u64,
    next: Instant,
}

impl<'a> PublicSummary<'a> {
    pub(super) fn new(
        chat: Option<&'a Admission>,
        route: &Value,
        payload: &Value,
        segment: u64,
    ) -> Self {
        Self {
            owner: chat.filter(|_| available(route, payload)),
            segment,
            id: String::new(),
            started: 0,
            text: String::new(),
            remaining: MAX_CHARS + 1,
            revision: 0,
            next: Instant::now(),
        }
    }

    pub(super) fn append(&mut self, part: &str) {
        let Some(chat) = self.owner else { return };
        if *chat.run.cancel.borrow() || self.remaining == 0 || part.is_empty() {
            return;
        }
        if self.id.is_empty() {
            let Ok(random) = secret() else { return };
            self.id = format!("summary_{}", &random[..32]);
            self.started = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
        }
        for c in part.chars() {
            self.remaining -= 1;
            if self.remaining == 0 {
                self.text = self.text.chars().take(MAX_CHARS - SUFFIX.len()).collect();
                self.text.push_str(SUFFIX);
                break;
            }
            self.text.push(c);
        }
        if self.next <= Instant::now() && !self.text.trim().is_empty() {
            self.next = Instant::now() + Duration::from_millis(100);
            let event = self.event(chat, "running");
            let _ = chat.out.try_send(event);
        }
    }

    fn event(&mut self, chat: &Admission, status: &str) -> Value {
        self.revision += 1;
        let mut frame = chat.event("thinking");
        frame["summary_id"] = json!(self.id);
        frame["summary_source"] = "provider_summary".into();
        frame["segment"] = self.segment.into();
        frame["summary_revision"] = self.revision.into();
        frame["status"] = status.into();
        frame["ts"] = self.started.into();
        frame["text"] = variant1_runtime::display::text(&json!(self.text), MAX_CHARS, false).into();
        frame
    }

    pub(super) async fn finish(mut self, outcome: Outcome) -> Option<Value> {
        let chat = self.owner?;
        if self.text.trim().is_empty() {
            return None;
        }
        let status = if *chat.run.cancel.borrow() || outcome.status() == "cancelled" {
            "cancelled"
        } else if outcome.succeeded() {
            "done"
        } else {
            "discarded"
        };
        if status != "done" {
            self.text.clear();
        }
        let frame = self.event(chat, status);
        let row = (status == "done").then(|| json!({
            "id":self.id, "kind":"thinking", "label":"Reasoning summary", "source":"provider_summary",
            "segment":self.segment, "ts":self.started, "summary_revision":self.revision,
            "detail":frame["text"], "status":status
        }));
        let _ = send(&chat.out, frame).await;
        row
    }
}

#[test]
fn summary_respects_route_and_payload_opt_outs() {
    let route = json!({"mode":"cloud","reasoning_enabled":true});
    assert!(available(&route, &json!({})));
    for payload in [
        json!({"reasoning":false}),
        json!({"reasoning":{"exclude":true}}),
        json!({"thinking":{"type":"disabled"}}),
        json!({"reasoning_effort":"none"}),
        json!({"reasoning_budget":0}),
        json!({"chat_template_kwargs":{"enable_thinking":false}}),
        json!({"generationConfig":{"thinking_config":{"include_thoughts":false}}}),
        json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":0}}}),
    ] {
        assert!(!available(&route, &payload));
    }
    for disabled in [
        json!({"mode":"local"}),
        json!({"mode":"cloud","reasoning_enabled":false}),
        json!({"mode":"cloud","reasoning_effort":"OFF"}),
    ] {
        assert!(!available(
            &disabled,
            &json!({"reasoning":{"enabled":true}})
        ));
    }
}
