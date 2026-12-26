use super::{Automations, Task, Value, json};
use crate::local_models::hex;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

pub(super) fn snapshot(row: &Value) -> Option<[u8; 32]> {
    let id = row["id"].as_str()?;
    let runtime = &row["runtime"];
    if !hex(id, 12)
        || row["enabled"] != false
        || runtime["worker_review_available"] != true
        || runtime["runtime_id"] != format!("worker:automation:{id}")
        || runtime["busy"] != false
        || runtime["kernel"]["state"] != "absent"
        || row["trigger_claims"] != 0
        || !(row["scheduled_claim"].is_null()
            || row["scheduled_claim"]
                .as_object()
                .is_some_and(|o| o.is_empty()))
    {
        return None;
    }
    Some(Sha256::digest(serde_json::to_vec(row).ok()?).into())
}

pub struct Review {
    pub task: Task,
    pub preview: Option<Preview>,
    epoch: u64,
}

pub struct Preview {
    pub rows: [(&'static str, &'static str, u64); 3],
    pub native: bool,
    token: String,
    expires: Instant,
}

fn category(value: &Value) -> Option<&'static str> {
    Some(match value.as_str()? {
        "" => "None",
        "build" => "Build",
        "explore" => "Explore",
        "operate" => "Operate",
        _ => return None,
    })
}

impl Preview {
    fn parse(message: &Value, id: &str, sent: Instant) -> Option<Self> {
        let data = &message["review"];
        let token = message["review_id"].as_str()?;
        if message["type"] != "automation:worker:reviewed"
            || message["expires_in_ms"] != 30_000
            || !hex(token, 48)
            || data["schema"] != "variant1.worker-review.v1"
            || data["runtime_id"] != format!("worker:automation:{id}")
            || data.as_object()?.len() != 9
        {
            return None;
        }
        let native = match data["source"].as_str()? {
            "native" => true,
            "legacy"
                if data["selected_category_id"] == data["legacy_category_id"]
                    && data["mount_revision"] == data["legacy_mount_revision"] =>
            {
                false
            }
            _ => return None,
        };
        let rows = [
            (
                "Last accepted",
                category(&data["previous_category_id"])?,
                data["previous_mount_revision"].as_u64()?,
            ),
            (
                "Python now",
                category(&data["legacy_category_id"])?,
                data["legacy_mount_revision"].as_u64()?,
            ),
            (
                "After approval",
                category(&data["selected_category_id"])?,
                data["mount_revision"].as_u64()?,
            ),
        ];
        Some(Self {
            rows,
            native,
            token: token.into(),
            expires: sent + Duration::from_secs(30),
        })
    }

    pub fn remaining(&self) -> Duration {
        self.expires.saturating_duration_since(Instant::now())
    }
}

impl Automations {
    fn current_worker(&self, id: &str) -> Option<&Task> {
        let mut matches = self.tasks.iter().filter(|t| t.id == id);
        let task = matches.next()?;
        (matches.next().is_none() && task.worker_snapshot.is_some()).then_some(task)
    }

    pub fn review_worker(&mut self, id: &str, epoch: u64) -> Option<Value> {
        if epoch == 0
            || self.history
            || !self.visible()
            || self.busy()
            || self.refresh
            || !self.loaded
            || self.editor.is_some()
            || self.confirm.is_some()
            || self.review.is_some()
        {
            return None;
        }
        let task = self.current_worker(id)?.clone();
        self.cancel();
        self.review = Some(Review {
            task,
            epoch,
            preview: None,
        });
        Some(self.request(json!({"type":"automation:worker:review","id":id})))
    }

    pub(super) fn check_review(&mut self) {
        let Some(r) = &self.review else { return };
        if self.current_worker(&r.task.id) != Some(&r.task) {
            self.dismiss_review("This automation changed. Review the latest version.");
        } else if !self.busy() && r.preview.as_ref().is_some_and(|p| p.remaining().is_zero()) {
            self.dismiss_review("Review expired. Review the category again.");
        }
    }

    pub(super) fn dismiss_review(&mut self, error: &'static str) {
        let sent = self
            .pending
            .take()
            .is_some_and(|p| p.action == "worker:confirm");
        self.review = None;
        if sent {
            self.error = "Category change unconfirmed. Check the schedule before trying again.";
            self.loaded = false;
            self.refresh = true;
        } else {
            self.error = error;
        }
    }

    pub(super) fn confirm_worker(&mut self, epoch: u64) -> Option<Value> {
        self.check_review();
        let r = self.review.as_ref()?;
        if r.epoch != epoch {
            self.dismiss_review("Connection changed. Review the category again.");
            return None;
        }
        Some(
            self.request(json!({"type":"automation:worker:confirm","id":r.task.id,
            "review_id":r.preview.as_ref()?.token,"confirmed":true})),
        )
    }

    pub(super) fn worker_reply(&mut self, msg: &Value) {
        let (Some(p), Some(r)) = (&self.pending, &mut self.review) else {
            return;
        };
        if msg["request_id"] != p.key || msg["id"] != r.task.id {
            return;
        }
        if msg["type"] == "automation:error" {
            self.pending = None;
            self.dismiss_review("Review unavailable. Refresh after the task is paused and all pending work has stopped.");
            self.refresh = true;
        } else if p.action == "worker:review" {
            let Some(preview) = Preview::parse(msg, &r.task.id, p.sent) else {
                self.dismiss_review(
                    "The host returned an incomplete review. Refresh and try again.",
                );
                return;
            };
            r.preview = Some(preview);
            self.pending = None;
            self.check_review();
        } else if p.action == "worker:confirm"
            && msg["type"] == "automation:worker:confirmed"
            && r.preview
                .as_ref()
                .is_some_and(|v| msg["review_id"] == v.token)
        {
            self.pending = None;
            self.cancel();
            self.notice = "Category confirmed. The automation is still paused.";
            self.refresh = true;
        }
    }
}
