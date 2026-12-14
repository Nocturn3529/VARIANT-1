use super::{Accounts, CHECK, Stage, nonce};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scopes {
    pub models: bool,
    pub services: bool,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Key {
    Absent,
    Usable,
    Blocked,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    Environment,
    Profile,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Access {
    pub current: Scopes,
    pub saved: Scopes,
    pub source: Source,
    pub key_state: Key,
    pub review_required: bool,
    pub restart_required: bool,
    can_edit: bool,
    may_create: bool,
    may_use_existing: bool,
    revision: String,
}

impl Access {
    pub(super) fn parse(value: Value) -> Option<Self> {
        let row: Self = serde_json::from_value(value).ok()?;
        if row.revision.len() != 64
            || !row
                .revision
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            || (row.source == Source::Environment && row.can_edit)
            || (row.may_create && (!row.can_edit || row.key_state != Key::Absent))
            || (row.may_use_existing && (!row.can_edit || row.key_state != Key::Usable))
            || (row.saved != Scopes::default()
                && (row.key_state != Key::Usable || row.review_required))
            || (row.restart_required && row.source == Source::Environment)
            || (row.can_edit && row.restart_required != (row.saved != row.current))
        {
            return None;
        }
        Some(row)
    }

    pub fn can_grant(&self) -> bool {
        self.can_edit
            && self.source == Source::Profile
            && !self.review_required
            && (self.may_create || self.may_use_existing)
    }

    pub fn can_disable(&self) -> bool {
        self.can_edit
            && self.source == Source::Profile
            && (self.saved != Scopes::default()
                || (self.key_state == Key::Blocked && self.review_required))
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    Create,
    UseExisting,
    Disable,
}

pub(crate) struct Selection {
    pub status: Access,
    pub next: Scopes,
}

impl Selection {
    pub fn mode(&self) -> Option<Mode> {
        if self.next == Scopes::default() {
            return self.status.can_disable().then_some(Mode::Disable);
        }
        (self.status.can_grant() && self.next != self.status.saved).then_some(
            if self.status.may_create {
                Mode::Create
            } else {
                Mode::UseExisting
            },
        )
    }
}

impl Accounts {
    pub fn open_access(&mut self, now: Instant) -> Option<Value> {
        matches!(
            self.stage,
            Stage::Ready | Stage::EditAccess(_) | Stage::AccessUnavailable
        )
        .then(|| self.read_access(now, None, None))
    }

    pub(super) fn read_access(
        &mut self,
        now: Instant,
        expected: Option<Scopes>,
        note: Option<&'static str>,
    ) -> Value {
        let id = nonce();
        self.notice = note;
        self.stage = Stage::ReadingAccess {
            id: id.clone(),
            expected,
            deadline: now + CHECK,
        };
        json!({"type":"credentials:access:get", "request_id":id})
    }

    pub fn review_access(&mut self, now: Instant) {
        self.stage = match std::mem::replace(&mut self.stage, Stage::Ready) {
            Stage::EditAccess(edit) if edit.mode().is_some() => {
                self.notice = None;
                Stage::ReviewAccess {
                    edit,
                    expires: now + Duration::from_secs(120),
                }
            }
            other => other,
        };
    }

    pub fn confirm_access(&mut self, now: Instant) -> Option<Value> {
        let Stage::ReviewAccess { edit, expires } = &self.stage else {
            return None;
        };
        if now >= *expires {
            return self.tick(now);
        }
        let mode = edit.mode()?;
        let id = nonce();
        let next = edit.next;
        let cmd = json!({"type":"credentials:access:set", "request_id":id,
            "expected_revision":edit.status.revision, "mode":mode, "models":next.models,
            "services":next.services, "approved":true});
        self.stage = Stage::SavingAccess {
            id,
            next,
            deadline: now + CHECK,
        };
        Some(cmd)
    }

    pub fn back_from_access(&mut self) {
        self.stage = match std::mem::replace(&mut self.stage, Stage::Ready) {
            Stage::EditAccess(_) | Stage::AccessUnavailable => Stage::Ready,
            Stage::ReviewAccess { edit, .. } => Stage::EditAccess(edit),
            other => {
                self.stage = other;
                return;
            }
        };
        self.notice = None;
    }
}
