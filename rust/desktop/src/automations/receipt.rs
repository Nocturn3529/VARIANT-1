use super::*;

#[cfg(test)]
mod tests;

pub struct Receipt {
    definition: Option<Definition>,
    pub id: String,
    epoch: u64,
    request: String,
    pub message: &'static str,
}

impl Receipt {
    pub fn unresolved(&self) -> bool {
        !self.request.is_empty()
    }
}

fn status(msg: &Value, id: &str) -> Option<&'static str> {
    if msg["action"] != "run"
        || msg["id"] != id
        || !crate::local_models::hex(msg["job_id"].as_str()?.strip_prefix("job_")?, 32)
    {
        return None;
    }
    Some(match msg["status"].as_str()? {
        "queued" => "Run accepted and queued. Check Run history for the result.",
        "leased" => "Run accepted by a worker. Check Run history for the result.",
        "running" => "Run in progress. Check Run history for the result.",
        "waiting" => "Run accepted and waiting. Check Run history for the result.",
        "paused" => "Run paused. Check Run history for the result.",
        "succeeded" => "Run succeeded.",
        "failed" => "Run failed. Review Run history before starting another.",
        "cancelled" => "Run cancelled.",
        "unknown_effect" => {
            "Outcome unknown. Some work may have happened. Check Run history before starting another run."
        }
        _ => return None,
    })
}

impl Automations {
    pub fn has_receipt(&self, id: &str) -> bool {
        self.receipts.iter().any(|entry| entry.id == id)
    }

    pub fn check_run(&mut self, id: &str, deck: &Deck) -> Option<Value> {
        if !self.visible()
            || self.busy()
            || self.editor.is_some()
            || self.confirm.is_some()
            || self.review.is_some()
            || self.refresh
            || !deck.recovery.native
            || deck.epoch == 0
        {
            return None;
        }
        let row = self
            .receipts
            .iter()
            .find(|r| r.id == id && r.epoch == deck.epoch && r.unresolved())?;
        self.pending = Some(Pending {
            definition: None,
            action: "run:get".into(),
            key: row.request.clone(),
            sent: Instant::now(),
            native_run: None,
        });
        self.notice = "";
        self.error = "";
        Some(json!({"type":"automation:run:get","id":row.id,"request_id":row.request}))
    }

    pub(super) fn run_interrupted(&mut self, pending: &Pending) -> bool {
        if let Some((id, epoch)) = &pending.native_run {
            self.confirm = None;
            self.receipts.push(Receipt {
                definition: pending.definition.clone(),
                id: id.clone(),
                epoch: *epoch,
                request: pending.key.clone(),
                message: "Run unconfirmed. Check the original request before running again.",
            });
        } else if pending.action == "run:get" {
            if let Some(row) = self.receipts.iter_mut().find(|r| r.request == pending.key) {
                row.message = "Still unconfirmed. Review Run history before starting another run.";
            }
        } else {
            return false;
        }
        true
    }

    pub(super) fn run_response(&mut self, msg: &Value, key: &str) -> bool {
        if key.is_empty()
            || !matches!(
                msg["type"].as_str(),
                Some("automation:accepted" | "automation:error")
            )
        {
            return false;
        }
        if let Some(row) = self.receipts.iter_mut().find(|r| r.request == key) {
            let checking = self
                .pending
                .as_ref()
                .is_some_and(|p| p.key == key && p.action == "run:get");
            if msg["type"] == "automation:accepted" {
                let lookup = checking && msg.get("checked_definition").is_none();
                if (lookup
                    || row
                        .definition
                        .as_ref()
                        .is_some_and(|target| target.applies(msg)))
                    && let Some(label) = status(msg, &row.id)
                {
                    row.message = label;
                    row.request.clear();
                    if checking {
                        self.pending = None;
                    }
                }
            } else if checking && matches!(msg["action"].as_str(), Some("run" | "run:get")) {
                self.interrupted();
            }
            return true;
        }

        let Some((id, _)) = self
            .pending
            .as_ref()
            .filter(|p| p.key == key)
            .and_then(|p| p.native_run.as_ref())
        else {
            return false;
        };
        if msg["action"] != "run" {
            return true;
        }
        if msg["type"] == "automation:error" {
            if matches!(
                msg["error"].as_str(),
                Some("automation_run_unknown" | "invalid_request_id")
            ) {
                self.interrupted();
                return true;
            }
            return false;
        }
        if msg["id"] != *id {
            return true;
        }
        let Some(label) = status(msg, id) else {
            self.interrupted();
            return true;
        };
        self.pending = None;
        self.cancel();
        self.notice = label;
        self.refresh = msg["status"] != "unknown_effect";
        true
    }
}
