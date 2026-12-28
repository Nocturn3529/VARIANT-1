use super::{field, secret, send, Admission, Outcome};
use serde_json::{json, Value};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// Use the existing transcript limits. Split long output only after applying
// display redaction, so a credential straddling two pages is still scrubbed.
const PAGE: usize = 16_000;
const MAX_PAGES: usize = 200;
// Leave room for tool receipts and other metadata in the 8 MiB JSON record,
// including when each character requires a six-byte JSON escape.
const MAX_CHARS: usize = PAGE * 64;
const SUFFIX: &str = "\n[Reasoning display limit reached]";

pub(super) fn available(route: &Value, payload: &Value) -> bool {
    let reasoning = &payload["reasoning"];
    let config = &payload["generationConfig"];
    let disabled = |s: &str| s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("off");
    matches!(route["mode"].as_str(), Some("cloud" | "local"))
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Reasoning,
    Summary,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Reasoning => "provider_reasoning",
            Self::Summary => "provider_summary",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Reasoning => "Reasoning",
            Self::Summary => "Reasoning summary",
        }
    }
}

struct Page {
    id: String,
    number: usize,
    text: String,
    revision: u64,
}

impl Page {
    fn new(source: Source, number: usize) -> Option<Self> {
        let prefix = match source {
            Source::Reasoning => "thought_",
            Source::Summary => "summary_",
        };
        Some(Self {
            id: format!("{prefix}{}", &secret().ok()?[..32]),
            number,
            text: String::new(),
            revision: 0,
        })
    }

    fn update(&mut self, mut frame: Value, status: &str) -> Value {
        self.revision += 1;
        frame["summary_id"] = json!(self.id);
        frame["summary_revision"] = self.revision.into();
        frame["summary_page"] = self.number.into();
        frame["status"] = status.into();
        frame["text"] = json!(self.text);
        frame
    }
}

struct Channel {
    source: Source,
    segment: u64,
    started: u64,
    raw: String,
    chars: usize,
    pages: Vec<Page>,
    next: Instant,
}

impl Channel {
    fn new(source: Source, segment: u64) -> Self {
        Self {
            source,
            segment,
            started: 0,
            raw: String::new(),
            chars: 0,
            pages: Vec::new(),
            next: Instant::now(),
        }
    }

    fn frame(&self, chat: &Admission) -> Value {
        let mut frame = chat.event("thinking");
        frame["summary_source"] = self.source.name().into();
        frame["segment"] = self.segment.into();
        frame["ts"] = self.started.into();
        frame
    }

    fn append(&mut self, part: &str) {
        if self.chars == 0 {
            self.started = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
        }
        let left = MAX_CHARS + 1 - self.chars;
        for c in part.chars().take(left) {
            self.raw.push(c);
            self.chars += 1;
        }
    }

    fn projected(&self, limit: usize) -> String {
        let limit = PAGE * limit;
        if limit == 0 {
            return String::new();
        }
        let cleaned =
            variant1_runtime::display::text(&Value::String(self.raw.clone()), limit + 1, false);
        if self.chars > MAX_CHARS || cleaned.chars().count() > limit {
            let mut shortened: String = cleaned.chars().take(limit - SUFFIX.len()).collect();
            shortened.push_str(SUFFIX);
            shortened
        } else {
            cleaned
        }
    }

    // Each frame replaces a page. Dropped intermediate frames are repaired
    // by the next revision or the reliable final snapshot.
    fn refresh(&mut self, text: &str, mut changed: impl FnMut(&mut Page)) {
        let mut rest = text;
        let mut index = 0;
        while !rest.is_empty() || index < self.pages.len() {
            let end = rest.char_indices().nth(PAGE).map_or(rest.len(), |(i, _)| i);
            let (prefix, tail) = rest.split_at(end);
            if index == self.pages.len() {
                let Some(page) = Page::new(self.source, index + 1) else {
                    return;
                };
                self.pages.push(page);
            }
            let page = &mut self.pages[index];
            if page.text != prefix {
                prefix.clone_into(&mut page.text);
                if !prefix.trim().is_empty() {
                    changed(page);
                }
            }
            rest = tail;
            index += 1;
        }
    }

    async fn finish(&mut self, chat: &Admission, status: &str, rows: &mut Vec<Value>) {
        let base = self.frame(chat);
        for page in &mut self.pages {
            let state = if *chat.run.cancel.borrow() {
                "cancelled"
            } else if status == "done" && page.text.trim().is_empty() {
                "discarded"
            } else {
                status
            };
            if state != "done" {
                page.text.clear();
            }
            let frame = page.update(base.clone(), state);
            if state == "done" {
                rows.push(json!({
                    "id":page.id,"kind":"thinking","label":self.source.label(),"source":self.source.name(),
                    "segment":self.segment,"ts":self.started,"summary_revision":page.revision,"summary_page":page.number,
                    "detail":page.text,"status":state
                }));
            }
            let _ = send(&chat.out, frame).await;
        }
    }
}

pub(super) struct Streams<'a> {
    owner: Option<&'a Admission>,
    reasoning: Channel,
    summary: Channel,
    limit: usize,
    gemini: bool,
}

impl<'a> Streams<'a> {
    pub(super) fn new(
        chat: Option<&'a Admission>,
        route: &Value,
        request: &super::PreparedChatRequest,
        segment: u64,
        previous: &[Value],
    ) -> Self {
        let remaining = previous.iter().fold(MAX_CHARS, |left, row| {
            left.saturating_sub(field(row, "detail").chars().count())
        });
        Self {
            owner: chat.filter(|_| available(route, &request.payload)),
            reasoning: Channel::new(Source::Reasoning, segment),
            summary: Channel::new(Source::Summary, segment),
            limit: MAX_PAGES
                .saturating_sub(previous.len())
                .min(remaining / PAGE),
            gemini: request.endpoint == variant1_host::models::Endpoint::Gemini,
        }
    }

    pub(super) fn append(&mut self, event: &super::ModelEvent) {
        let Some(chat) = self.owner else { return };
        let (channel, other, part) = match event {
            // Gemini labels its thought summaries with a boolean "thought".
            super::ModelEvent::Reasoning(part) if self.gemini => {
                (&mut self.summary, &self.reasoning, part)
            }
            super::ModelEvent::Reasoning(part) => (&mut self.reasoning, &self.summary, part),
            super::ModelEvent::Summary(part) => (&mut self.summary, &self.reasoning, part),
            _ => return,
        };
        let available = self.limit.saturating_sub(other.pages.len());
        if available == 0 || *chat.run.cancel.borrow() || part.is_empty() {
            return;
        }
        channel.append(part);
        let now = Instant::now();
        if now < channel.next {
            return;
        }
        channel.next = now + Duration::from_millis(100);
        let text = channel.projected(available);
        let base = channel.frame(chat);
        channel.refresh(&text, |page| {
            let _ = chat.out.try_send(page.update(base.clone(), "running"));
        });
    }

    pub(super) async fn finish(mut self, outcome: Outcome) -> Vec<Value> {
        let Some(chat) = self.owner else {
            return Vec::new();
        };
        let status = if *chat.run.cancel.borrow() || outcome.status() == "cancelled" {
            "cancelled"
        } else if outcome.succeeded() {
            "done"
        } else {
            "discarded"
        };
        let mut rows = Vec::new();
        if status == "done" {
            let reasoning = self
                .reasoning
                .projected(self.limit.saturating_sub(self.summary.pages.len()));
            self.reasoning.refresh(&reasoning, |_| {});
            let summary = self
                .summary
                .projected(self.limit.saturating_sub(self.reasoning.pages.len()));
            // Some providers mirror the same text in both channels.
            self.summary
                .refresh(if summary == reasoning { "" } else { &summary }, |_| {});
        }
        self.reasoning.finish(chat, status, &mut rows).await;
        self.summary.finish(chat, status, &mut rows).await;
        rows.sort_by_key(|row| row["ts"].as_u64());
        rows
    }
}

#[test]
fn summary_respects_route_and_payload_opt_outs() {
    let route = json!({"mode":"cloud","reasoning_enabled":true});
    assert!(available(&route, &json!({})));
    assert!(available(&json!({"mode":"local"}), &json!({})));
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
        json!({"mode":"other"}),
        json!({"mode":"local","reasoning_enabled":false}),
        json!({"mode":"cloud","reasoning_enabled":false}),
        json!({"mode":"cloud","reasoning_effort":"OFF"}),
    ] {
        assert!(!available(
            &disabled,
            &json!({"reasoning":{"enabled":true}})
        ));
    }
}

#[test]
fn long_streams_redact_before_paging_and_only_refresh_changed_pages() {
    let mut stream = Channel::new(Source::Reasoning, 2);
    stream.append(&"範".repeat(PAGE - 11));
    stream.append(" api_key=never-show-this 尾");
    let clean = stream.projected(2);
    assert!(clean.ends_with(" [credential redacted] 尾"));
    assert!(!clean.contains("never-show"));
    stream.refresh(&clean, |page| {
        let event = page.update(json!({}), "running");
        assert_eq!(event["summary_revision"], 1);
        assert!(page.id.starts_with("thought_"));
    });
    assert_eq!(stream.pages.len(), 2);
    assert_eq!(stream.pages[0].number, 1);
    assert_eq!(stream.pages[1].number, 2);
    assert_eq!(stream.pages[0].text.chars().count(), PAGE);
    assert_eq!(
        format!("{}{}", stream.pages[0].text, stream.pages[1].text),
        clean
    );
    let last_id = stream.pages[1].id.clone();
    stream.append(" 🎨");
    let clean = stream.projected(2);
    stream.refresh(&clean, |page| {
        assert_eq!(page.id, last_id);
        page.update(json!({}), "running");
    });
    assert_eq!(stream.pages[0].revision, 1);
    assert_eq!(stream.pages[1].revision, 2);
    assert!(stream.pages[1].text.ends_with("尾 🎨"));
    let limited = stream.projected(1);
    assert_eq!(limited.chars().count(), PAGE);
    assert!(limited.ends_with(SUFFIX));
    assert!(Page::new(Source::Summary, 1)
        .unwrap()
        .id
        .starts_with("summary_"));
}
