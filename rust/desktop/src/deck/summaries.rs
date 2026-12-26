use super::{PendingTurn, Step};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReasoningSource {
    Text,
    Summary,
}

impl ReasoningSource {
    pub(crate) fn parse(source: &Value) -> Option<Self> {
        match source.as_str()? {
            "provider_summary" => Some(Self::Summary),
            "provider_reasoning" => Some(Self::Text),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PublicSummary {
    pub source: ReasoningSource,
    pub id: String,
    pub segment: u64,
    pub page: u64,
    pub revision: u64,
    pub text: String,
    pub running: bool,
}

impl PublicSummary {
    fn parse(row: &Value, live: bool) -> Option<Self> {
        let (id, text, source) = if live {
            ("summary_id", "text", "summary_source")
        } else {
            if row["kind"] != "thinking" || row["status"] != "done" {
                return None;
            }
            ("id", "detail", "source")
        };
        let source = ReasoningSource::parse(&row[source])?;
        let id = row[id].as_str()?;
        let suffix = id.strip_prefix(match source {
            ReasoningSource::Summary => "summary_",
            ReasoningSource::Text => "thought_",
        })?;
        if suffix.len() != 32
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return None;
        }
        let segment = row["segment"].as_u64().filter(|n| *n > 0)?;
        let page = match row.get("summary_page") {
            Some(value) => value.as_u64().filter(|n| (1..=200).contains(n))?,
            None => 1,
        };
        let revision = row["summary_revision"].as_u64().filter(|n| *n > 0)?;
        let text = match row["status"].as_str()? {
            "running" | "done" => {
                let value = row[text].as_str()?;
                if value.len() > 64000 || value.chars().count() > 16000 || value.trim().is_empty() {
                    return None;
                }
                value
            }
            "discarded" | "cancelled" => "",
            _ => return None,
        };
        Some(Self {
            source,
            id: id.to_owned(),
            segment,
            page,
            revision,
            text: text.to_owned(),
            running: row["status"] == "running",
        })
    }

    fn merge(self, steps: &mut Vec<Step>, live: bool) {
        let mut count = 0;
        let mut insert = steps.len();
        for (index, step) in steps.iter_mut().enumerate() {
            if let Step::Summary(prior) = step {
                count += 1;
                if self.id == prior.id {
                    if self.source == prior.source
                        && self.segment == prior.segment
                        && self.page == prior.page
                        && self.revision > prior.revision
                        && (!live || prior.running || self.text.is_empty())
                    {
                        *prior = self;
                    }
                    return;
                }
                // An intermediate snapshot can be skipped under load. The final
                // reliable snapshot may deliver an earlier page out of order.
                if self.segment == prior.segment
                    && self.source == prior.source
                    && self.page < prior.page
                {
                    insert = insert.min(index);
                }
            }
        }
        if count < 200 {
            steps.insert(insert, Step::Summary(self));
        }
    }

    pub(super) fn restore(steps: &mut Vec<Step>, row: &Value) {
        if let Some(summary) = Self::parse(row, false) {
            summary.merge(steps, false);
        }
    }
}

impl PendingTurn {
    pub(super) fn summary(&mut self, event: &Value) {
        if self.stopping
            || self.ticket.is_empty()
            || self.run.is_empty()
            || self.admission.is_empty()
            || event["ticket_id"] != self.ticket
            || event["run_id"] != self.run
            || event["admission_id"] != self.admission
            || event
                .get("chat_id")
                .is_some_and(|chat| chat != &event["session_id"])
        {
            return;
        }
        if let Some(summary) = PublicSummary::parse(event, true) {
            summary.merge(&mut self.steps, true);
        }
    }

    pub(super) fn finalize_summaries(&mut self, success: bool) {
        self.steps.retain(|step| match step {
            Step::Tool(_) => true,
            Step::Summary(summary) => success && !summary.running && !summary.text.is_empty(),
        });
    }
}
