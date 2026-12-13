use super::{string, Output, OUTPUT_EVENT_SCHEMA};
use serde_json::{json, Value};
use std::collections::BTreeSet;

#[derive(Clone)]
struct Sample {
    position: u64,
    id: usize,
    display: String,
    update: bool,
    artifact: Option<Value>,
    text: String,
    tail: bool,
    split: bool,
}

#[derive(Default)]
pub(super) struct Samples {
    source_bytes: usize,
    source_events: usize,
    head: Vec<Sample>,
    head_bytes: usize,
    tail: Vec<Sample>,
    tail_bytes: usize,
    tail_only: usize,
}

fn suffix(text: &str, bytes: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(bytes))..]
}

impl Samples {
    pub(super) fn dropped(&mut self, bytes: usize) {
        self.source_bytes += bytes;
        self.source_events += 1;
    }
}

enum Step<'a> {
    Clear(u64, bool),
    Show(&'a Sample),
}

impl Output {
    pub(super) fn admit(
        &mut self,
        position: u64,
        text: &str,
        body: &Value,
        display_id: &str,
        update: bool,
        deferred: bool,
    ) {
        if text.is_empty() {
            return;
        }
        let samples = &mut self.samples;
        samples.source_events += 1;
        samples.source_bytes += text.len();
        let message = self.limits.max_message_bytes.max(1);
        let tail_slots = self.limits.tail_events();
        let tail_limit = self.limits.tail_bytes();
        let head_slots = self.limits.max_events - tail_slots;
        let head_room = self.limits.max_cell_bytes - tail_limit - samples.head_bytes;
        let head_max = if text.len() > message {
            message - message / 4
        } else {
            message
        };
        let head_len = if !deferred && samples.head.len() < head_slots {
            text.floor_char_boundary(head_room.min(head_max))
        } else {
            0
        };
        let mut sample = Sample {
            position,
            id: samples.source_events,
            display: display_id.to_string(),
            update,
            artifact: body.get("artifact").cloned(),
            text: String::new(),
            tail: false,
            split: false,
        };
        if head_len > 0 {
            samples.head.push(Sample {
                text: text[..head_len].to_owned(),
                ..sample.clone()
            });
            samples.head_bytes += head_len;
            if !display_id.is_empty() {
                return;
            }
        }
        let tail = suffix(&text[head_len..], tail_limit.min(message - head_len));
        if tail.is_empty() {
            return;
        }
        sample.text = tail.to_owned();
        sample.tail = true;
        sample.split = head_len > 0;
        let index = samples.tail.partition_point(|row| row.position <= position);
        samples.tail.insert(index, sample);
        samples.tail_bytes += tail.len();
        samples.tail_only += usize::from(head_len == 0);
        while samples.tail_bytes > tail_limit || samples.tail_only > tail_slots {
            let mut removed = samples.tail.remove(0);
            samples.tail_bytes -= removed.text.len();
            let slot = usize::from(!removed.split);
            samples.tail_only -= slot;
            if samples.tail_only + slot <= tail_slots {
                let keep = suffix(&removed.text, tail_limit.saturating_sub(samples.tail_bytes));
                if !keep.is_empty() {
                    removed.text = keep.to_owned();
                    samples.tail_bytes += removed.text.len();
                    samples.tail_only += slot;
                    samples.tail.insert(0, removed);
                }
            }
        }
    }

    fn visible(&self) -> Vec<&Sample> {
        let mut steps: Vec<_> = self
            .events
            .iter()
            .filter(|row| row.content["type"] == "clear_output")
            .map(|row| Step::Clear(row.position, row.content["wait"] == true))
            .collect();
        steps.extend(
            self.samples
                .head
                .iter()
                .chain(&self.samples.tail)
                .map(Step::Show),
        );
        steps.sort_by_key(|step| match step {
            Step::Clear(position, _) => (*position, false),
            Step::Show(sample) => (sample.position, sample.tail),
        });
        let mut visible: Vec<&Sample> = Vec::new();
        let mut clear_next = false;
        for step in steps {
            let row = match step {
                Step::Clear(_, wait) => {
                    if !wait {
                        visible.clear();
                    }
                    clear_next = wait;
                    continue;
                }
                Step::Show(row) => row,
            };
            if clear_next {
                visible.clear();
                clear_next = false;
            }
            if row.update && !row.display.is_empty() {
                let mut replaced = false;
                for prior in &mut visible {
                    if prior.display == row.display {
                        *prior = row;
                        replaced = true;
                    }
                }
                if replaced {
                    continue;
                }
            }
            visible.push(row);
        }
        visible
    }

    fn omission_notice(&self) -> String {
        let mut notices = Vec::new();
        if self.bounds.worker_dropped > 0 {
            notices.push(format!(
                "worker stream output capped before REPL transport: {} bytes omitted",
                self.bounds.worker_dropped
            ));
        }
        let samples = &self.samples;
        let bytes = samples.source_bytes - samples.head_bytes - samples.tail_bytes;
        let events = samples.source_events - samples.head.len() - samples.tail_only;
        if bytes > 0 || events > 0 {
            notices.push(format!(
                "output projection truncated: {bytes} bytes / {events} events omitted"
            ));
        }
        if notices.is_empty() {
            String::new()
        } else {
            format!("\n[{}]\n", notices.join("; "))
        }
    }

    pub fn text(&self) -> String {
        self.render(&self.visible())
    }

    fn render(&self, visible: &[&Sample]) -> String {
        let mut notice = self.omission_notice();
        let mut text = String::new();
        let mut refs = BTreeSet::new();
        let mut remaining = self.limits.max_cell_bytes;
        for row in visible {
            if row.tail && !notice.is_empty() {
                text.push_str(&notice);
                notice.clear();
            }
            let retained = row.text.floor_char_boundary(remaining);
            text.push_str(&row.text[..retained]);
            remaining -= retained;
            if let Some(artifact) = &row.artifact {
                refs.insert(string(&artifact["ref"]));
            }
        }
        let heading = [self.error_name.as_str(), self.error_value.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(": ");
        if !heading.is_empty() && !visible.iter().any(|row| row.text.contains(&heading)) {
            text.push_str(&heading);
        }
        text.push_str(&notice);
        if !refs.is_empty() {
            text.push_str("Artifacts: ");
            text.push_str(&refs.into_iter().collect::<Vec<_>>().join(", "));
        }
        let terminal = self.terminal.trim();
        if !terminal.is_empty()
            && terminal != heading.trim()
            && !visible.iter().any(|row| row.text.trim() == terminal)
        {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(terminal);
        }
        text.trim().to_owned()
    }

    pub fn projection(&self) -> Value {
        let visible = self.visible();
        let mut retained: Vec<_> = visible
            .iter()
            .filter_map(|row| {
                let item = row.artifact.as_ref()?;
                Some(match self.receipts.get(string(&item["ref"])) {
                    Some((index, original)) => (*index, original),
                    None => (self.receipts.len() + row.id, item),
                })
            })
            .collect();
        retained.sort_by_key(|(id, _)| *id);
        let mut refs = BTreeSet::new();
        let artifacts: Vec<_> = retained
            .into_iter()
            .map(|(_, item)| item)
            .filter(|item| refs.insert(string(&item["ref"])))
            .collect();
        let admitted_bytes = self.samples.head_bytes + self.samples.tail_bytes;
        let admitted_events = self.samples.head.len() + self.samples.tail_only;
        json!({
            "text":self.render(&visible), "artifacts":artifacts,
            "namespace_delta":self.namespace, "terminate":self.terminate,
            "output_evidence":{
                "schema": OUTPUT_EVENT_SCHEMA, "ref":null,"sha256":null,"bytes":0,
                "events":self.events.len(),"dropped_bytes":self.bounds.dropped_bytes,
                "dropped_events":self.bounds.dropped_events,"dropped_bodies":self.bounds.dropped_bodies,
                "worker_dropped_bytes":self.bounds.worker_dropped,
            },
            "truncation":{
                "admitted_bytes":admitted_bytes,"dropped_bytes":self.samples.source_bytes-admitted_bytes,
                "admitted_events":admitted_events,"dropped_events":self.samples.source_events-admitted_events,
                "worker_dropped_bytes":self.bounds.worker_dropped,"stale_events":self.bounds.stale,
            }
        })
    }
}
