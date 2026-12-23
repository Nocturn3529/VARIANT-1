use super::*;
use crate::local_models::hex;

const MISMATCH: &str = "legacy_checkpoint_catalog_mismatch";
const REVIEW_TIME: Duration = Duration::from_secs(30);
const EXPIRED: &str = "Checkpoint review expired. Refresh to check the current checkpoint.";
const INVALID: &str = "Couldn’t verify the checkpoint. Refresh before reviewing it again.";
pub(super) const UNKNOWN: &str =
    "Restore wasn’t confirmed. Check this chat’s Python session before trying again.";

pub(super) struct Candidate {
    reference: String,
    generation: u64,
}

impl Candidate {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        let reference = value["capsule_ref"].as_str()?;
        if value["reason"] != MISMATCH
            || value["generation"].as_u64()? != 0
            || !hex(reference.strip_prefix("artifact://sha256/")?, 64)
        {
            return None;
        }
        Some(Self {
            reference: reference.to_owned(),
            generation: value["checkpoint_generation"].as_u64().filter(|n| *n > 0)?,
        })
    }
}

pub struct Preview {
    token: Zeroizing<String>,
    until: Instant,
    pub checkpoint: u64,
    pub target: u64,
    pub values: u64,
    pub excluded: u64,
    pub source_catalog: String,
    pub target_catalog: String,
    pub mount: u64,
    pub workspace: u64,
}

fn catalog(value: &Value) -> Option<String> {
    let id = value.as_str()?;
    ((1..=512).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    .then(|| id.to_owned())
}

impl Preview {
    fn parse(chat: &str, candidate: &Candidate, raw: &Value, until: Instant) -> Option<Self> {
        let token = raw["review_id"].as_str().filter(|s| hex(s, 48))?;
        let source_catalog = catalog(&raw["source_catalog_release_id"])?;
        let target_catalog = catalog(&raw["target_catalog_release_id"])?;
        if raw["schema"] != "variant1.checkpoint-restore-review.v1"
            || raw["chat_id"] != chat
            || raw["reason"] != MISMATCH
            || raw["generation"].as_u64()? != 0
            || raw["checkpoint_generation"].as_u64()? != candidate.generation
            || raw["capsule_ref"] != candidate.reference
            || raw["expires_in_ms"].as_u64()? != 30_000
            || source_catalog == target_catalog
        {
            return None;
        }
        Some(Self {
            token: Zeroizing::new(token.to_owned()),
            until,
            checkpoint: candidate.generation,
            target: raw["target_generation"]
                .as_u64()
                .filter(|n| *n > candidate.generation)?,
            values: raw["values"].as_u64()?,
            excluded: raw["excluded_values"].as_u64()?,
            source_catalog,
            target_catalog,
            mount: raw["mount_revision"].as_u64()?,
            workspace: raw["workspace_revision"].as_u64()?,
        })
    }

    pub fn seconds_left(&self) -> u128 {
        self.until
            .saturating_duration_since(Instant::now())
            .as_millis()
            .div_ceil(1000)
    }
}

pub struct Outcome {
    pub generation: u64,
    pub restored: u64,
    pub skipped: u64,
    pub lineage_saved: bool,
}

impl Outcome {
    fn parse(
        raw: &Value,
        owner: &str,
        candidate: &Candidate,
        target: u64,
        values: u64,
    ) -> Option<Self> {
        let restored = raw["restored_count"].as_u64()?;
        let skipped = raw["skipped_count"].as_u64()?;
        if raw["schema"] != "variant1.checkpoint-restore.v1"
            || raw["chat_id"] != owner
            || raw["capsule_ref"] != candidate.reference
            || raw["kernel_generation"].as_u64()? != target
            || restored.checked_add(skipped)? != values
        {
            return None;
        }
        Some(Self {
            generation: target,
            restored,
            skipped,
            lineage_saved: raw["lineage_persisted"].as_bool()?,
        })
    }
}

#[derive(Default)]
pub(super) enum Restore {
    #[default]
    Idle,
    Inspecting {
        id: String,
        sent: Instant,
    },
    Review(Preview),
    Applying {
        id: String,
        target: u64,
        values: u64,
        until: Instant,
    },
}

impl Restore {
    pub(super) fn request(&self) -> Option<&str> {
        match self {
            Self::Inspecting { id, .. } | Self::Applying { id, .. } => Some(id),
            _ => None,
        }
    }
    pub(super) fn timeout(&self, now: Instant) -> Option<&'static str> {
        match self {
            Self::Inspecting { sent, .. } if now >= *sent + TIMEOUT => Some(INVALID),
            Self::Review(p) if now >= p.until => Some(EXPIRED),
            Self::Applying { until, .. } if now >= *until => Some(UNKNOWN),
            _ => None,
        }
    }
}

impl Continuity {
    fn candidate(&self) -> Option<&Candidate> {
        let policy = self.policy.as_ref()?;
        if self.generation != Some(0) || policy.blocked || policy.effective != Setting::Restore {
            return None;
        }
        policy.candidate.as_ref()
    }

    pub fn can_inspect(&self) -> bool {
        self.review.is_none() && matches!(self.restore, Restore::Idle) && self.candidate().is_some()
    }

    pub fn inspect(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !self.active(deck) || !idle(deck) || !self.can_inspect() || self.waiting() {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        let message = json!({"type":"kernel:capsule:inspect","chat_id":self.owner,"request_id":id,
            "generation":0,"capsule_ref":self.candidate()?.reference,"for_recovery":true});
        self.restore = Restore::Inspecting { id, sent: now };
        self.note = "";
        Some(message)
    }

    pub fn preview(&self) -> Option<&Preview> {
        if let Restore::Review(p) = &self.restore {
            Some(p)
        } else {
            None
        }
    }

    pub fn restoring(&self) -> bool {
        matches!(self.restore, Restore::Applying { .. })
    }

    pub fn inspecting(&self) -> bool {
        matches!(self.restore, Restore::Inspecting { .. })
    }

    pub fn confirm_restore(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        let preview = self.preview()?;
        if !self.active(deck) || !idle(deck) || now >= preview.until || self.review.is_some() {
            self.invalidate(EXPIRED);
            return None;
        }
        let id = Uuid::new_v4().to_string();
        let message = json!({"type":"kernel:capsule:restore","chat_id":self.owner,"request_id":id,
            "generation":0,"capsule_ref":self.candidate()?.reference,"require_compatible":true,
            "review_id":preview.token.as_str()});
        self.restore = Restore::Applying {
            id,
            target: preview.target,
            values: preview.values,
            until: now + Duration::from_secs(60),
        };
        Some(message)
    }

    pub(super) fn receive_restore(
        &mut self,
        deck: &Deck,
        message: &Value,
        valid: bool,
        now: Instant,
    ) {
        let state = std::mem::take(&mut self.restore);
        if let Some(note) = state.timeout(now) {
            self.invalidate(note);
            return;
        }
        match state {
            Restore::Inspecting { sent, .. } => {
                if valid
                    && idle(deck)
                    && message["operation"] == "capsule.inspect"
                    && let Some(candidate) = self.candidate()
                    && let Some(preview) = Preview::parse(
                        &self.owner,
                        candidate,
                        &message["result"]["review"],
                        sent + REVIEW_TIME,
                    )
                {
                    self.restore = Restore::Review(preview);
                } else {
                    self.invalidate(INVALID);
                }
            }
            Restore::Applying { target, values, .. } => {
                if valid
                    && message["operation"] == "capsule.restore"
                    && let Some(candidate) = self.candidate()
                    && let Some(outcome) =
                        Outcome::parse(&message["result"], &self.owner, candidate, target, values)
                {
                    self.invalidate("");
                    self.outcome = Some(outcome);
                    self.reload = true;
                } else if message["type"] == "kernel:rejected"
                    && message["schema"] == "variant1.kernel-command.v1"
                    && message["operation"] == "capsule.restore"
                    && message["chat_id"] == self.owner
                    && message.get("session_id").is_none_or(|v| v == &self.owner)
                    && message["reason_code"] == "checkpoint_review_stale"
                    && message["may_have_applied"] != true
                {
                    self.invalidate(EXPIRED);
                } else {
                    self.invalidate(UNKNOWN);
                }
            }
            _ => unreachable!(),
        }
    }
}
