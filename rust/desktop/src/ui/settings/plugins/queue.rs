use super::*;
use crate::local_models::hex;
use std::collections::HashSet;

#[cfg(test)]
mod tests;

const QUEUE: &str = "variant1.plugin-queue.v1";
pub(super) const EXPIRED: &str = "Review expired. Review queued requests again before cancelling.";
pub(super) const UNAVAILABLE: &str = "Couldn’t verify the queue. Review queued requests again.";
const UNKNOWN: &str = "Cancellation unconfirmed. Review queued requests again to check the job.";

impl Pending {
    pub(super) fn failure(&self) -> &'static str {
        match self.operation {
            "review-queued" => UNAVAILABLE,
            "cancel-queued" => UNKNOWN,
            _ if self.receipt.is_some() => super::UNCONFIRMED,
            _ => super::UNAVAILABLE,
        }
    }
}

fn field(s: &str, plus: bool) -> bool {
    s.len() <= 128
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_') || plus && b == b'+'
        })
}

fn valid(item: &Value) -> Option<&str> {
    let job = item["job_id"].as_str()?;
    let package = item["package_id"].as_str()?;
    (item.as_object()?.len() == 7
        && !job.is_empty()
        && field(job, false)
        && matches!(
            item["action"].as_str()?,
            "install" | "update" | "rollback" | "promote_dev_mount"
        )
        && field(package, false)
        && !package.bytes().any(|c| c.is_ascii_uppercase())
        && field(item["version"].as_str()?, true)
        && item["activate"].is_boolean()
        && hex(item["digest"].as_str()?, 64)
        && item["status"] == "queued")
        .then_some(job)
}

pub(super) struct Review {
    id: String,
    pub(super) deadline: Instant,
    items: Vec<Value>,
    more: bool,
    pub(super) chosen: Option<usize>,
}

impl Review {
    pub(super) fn parse(result: &Value, started: Instant, now: Instant) -> Option<Self> {
        let id = result["review_id"].as_str()?;
        let ttl = result["remaining_ms"]
            .as_u64()
            .filter(|n| (1..=120000).contains(n))?;
        let deadline = started + Duration::from_millis(ttl);
        let items = result["items"].as_array()?;
        if result.as_object()?.len() != 5
            || result["schema"] != QUEUE
            || !hex(id, 32)
            || deadline <= now
            || items.len() > 32
        {
            return None;
        }
        let mut seen = HashSet::new();
        for item in items {
            if !seen.insert(valid(item)?) {
                return None;
            }
        }
        Some(Self {
            id: id.into(),
            deadline,
            items: items.clone(),
            more: result["more"].as_bool()?,
            chosen: None,
        })
    }

    pub(super) fn list(&self, ui: &mut Ui) -> Option<usize> {
        ui.weak("Only eligible requests from the previous app for this chat appear here. Other jobs may still be queued.");
        if self.more {
            ui.label("More requests exist beyond this list.");
        }
        if self.items.is_empty() {
            ui.label("No eligible requests shown.");
        }
        let mut chosen = None;
        for (i, item) in self.items.iter().enumerate() {
            ui.separator();
            describe(ui, item);
            if ui.button("Review cancellation…").clicked() {
                chosen = Some(i);
            }
        }
        chosen
    }

    pub(super) fn decision(&self, ui: &mut Ui, index: usize, now: Instant) -> Option<bool> {
        let item = self.items.get(index)?;
        ui.strong("Cancel this queued request?");
        ui.label("This cancels one job in this chat. Installed versions, activation settings and developer mounts stay unchanged.");
        ui.add_space(6.);
        describe(ui, item);
        ui.weak("Queued work record digest");
        ui.add(Label::new(RichText::new(string(&item["digest"])).monospace()).wrap());
        ui.weak(format!(
            "Review expires in {} s",
            self.deadline
                .saturating_duration_since(now)
                .as_millis()
                .div_ceil(1000)
        ));
        ui.horizontal_wrapped(|ui| {
            if ui.button("Back").clicked() {
                return Some(false);
            }
            ui.button("Cancel queued request").clicked().then_some(true)
        })
        .inner
    }
}

fn describe(ui: &mut Ui, item: &Value) {
    let action = match item["action"].as_str() {
        Some("install") => "Install",
        Some("update") => "Update",
        Some("rollback") => "Roll back",
        Some("promote_dev_mount") => "Promote developer mount",
        _ => return,
    };
    ui.strong(action);
    for (label, key) in [
        ("Package", "package_id"),
        ("Version", "version"),
        ("Job", "job_id"),
    ] {
        let value = item[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown");
        ui.add(Label::new(format!("{label} · {value}")).wrap());
    }
    ui.weak(if item["activate"] == true {
        "Activation requested"
    } else {
        "No activation requested"
    });
}

impl Panel {
    pub(super) fn read_queue(&mut self, now: Instant) -> Option<Value> {
        self.expire(now);
        if !self.queue_available
            || self.pending.is_some()
            || self.selection.is_some()
            || self.queue.as_ref().is_some_and(|q| q.chosen.is_some())
        {
            return None;
        }
        self.reset("");
        let id = Uuid::new_v4().to_string();
        let cmd =
            json!({"type":"extension-v2:review-queued","request_id":id,"chat_id":self.viewer});
        self.pending = Some(Pending {
            operation: "review-queued",
            id,
            started: now,
            receipt: None,
        });
        Some(cmd)
    }

    pub(super) fn choose_queued(&mut self, index: usize, now: Instant) {
        self.expire(now);
        if let Some(queue) = self.queue.as_mut()
            && queue.chosen.is_none()
            && index < queue.items.len()
        {
            queue.chosen = Some(index);
            self.serial = self.serial.wrapping_add(1);
        }
    }

    pub(super) fn cancel_queued(&mut self, approved: bool, now: Instant) -> Option<Value> {
        self.expire(now);
        let queue = self.queue.as_ref()?;
        let item = queue.items.get(queue.chosen?)?;
        if !approved {
            self.reset("No changes made. Review queued requests again for a fresh list.");
            return None;
        }
        if !self.queue_available || self.pending.is_some() || valid(item).is_none() {
            self.reset(UNAVAILABLE);
            return None;
        }
        let id = Uuid::new_v4().to_string();
        let receipt = json!({"schema":QUEUE,"review_id":queue.id,"item":item,"cancelled":true});
        let cmd = cancellation(&self.viewer, &id, &receipt);
        self.reset("");
        self.pending = Some(Pending {
            operation: "cancel-queued",
            id,
            started: now,
            receipt: Some(receipt),
        });
        Some(cmd)
    }

    pub(in crate::ui::settings) fn permits_queue(&self, value: &Value, now: Instant) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };
        if !self.queue_available || now.saturating_duration_since(pending.started) >= LIMIT {
            return false;
        }
        let expected = match (pending.operation, &pending.receipt) {
            ("review-queued", None) => {
                json!({"type":"extension-v2:review-queued","request_id":pending.id,"chat_id":self.viewer})
            }
            ("cancel-queued", Some(receipt)) => cancellation(&self.viewer, &pending.id, receipt),
            _ => return false,
        };
        value == &expected
    }
}

fn cancellation(viewer: &str, id: &str, receipt: &Value) -> Value {
    json!({"type":"extension-v2:cancel-queued","chat_id":viewer,"request_id":id,
        "review_id":receipt["review_id"],"item":receipt["item"],"approved":true})
}
