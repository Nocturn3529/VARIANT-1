use crate::{deck::Deck, goals::Status};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(15);
const UNCERTAIN: &str = "The change wasn’t confirmed. Check the current tools before trying again.";
const STALE: &str = "The chat or its tools changed. Review the latest details before trying again.";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    Release,
    Reset,
    Rebase,
}

impl Change {
    fn event(self) -> &'static str {
        match self {
            Self::Release => "kernel:release",
            Self::Reset => "chat:runtime:catalog:reset",
            Self::Rebase => "chat:runtime:catalog:rebase",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Repair {
    Mutation,
    Legacy,
}

impl Repair {
    fn reason(self) -> &'static str {
        match self {
            Self::Mutation => "stale_mutation_overlay",
            Self::Legacy => "legacy_catalog_changed",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Catalog {
    pub generation: u64,
    pub revision: u64,
    pub release: String,
    pub current: String,
    pub category: Option<String>,
    pub source: String,
    pub rebase: bool,
    pub repair: Option<Repair>,
    idle_reset: bool,
    pub reset_slots: bool,
    pub enabled: usize,
    pub groups: BTreeMap<String, Vec<(String, bool)>>,
    pub total: usize,
}

fn label(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| s.len() <= 512 && !s.chars().any(char::is_control) && s.trim() == *s)
}

impl Catalog {
    fn parse(value: &Value) -> Option<Self> {
        let source = label(&value["source"])?;
        let current = label(&value["current_catalog_release_id"])?;
        let release = label(&value["catalog_release_id"])?;
        let rebase = value["rebase_required"].as_bool()?;
        let repair = match (rebase, value["rebase_hint"]["reason"].as_str()) {
            (false, None) if value["rebase_hint"].is_null() => None,
            (true, Some("stale_catalog_release")) => None,
            (true, Some("stale_mutation_overlay")) if source == "native" => Some(Repair::Mutation),
            (true, Some("legacy_catalog_changed")) if source == "native" => Some(Repair::Legacy),
            _ => return None,
        };
        if value["schema"] != "variant1.astb.catalog-status.v1"
            || !matches!(source, "native" | "legacy" | "absent")
            || value["exists"] != (source != "absent")
            || current.is_empty()
            || (source == "absent" && rebase)
            || (release.is_empty() && !rebase)
        {
            return None;
        }
        let items = value["catalog_index"].as_array()?;
        let mut groups = BTreeMap::<String, Vec<(String, bool)>>::new();
        for row in items {
            let category = label(&row["category_id"]).filter(|s| !s.is_empty())?;
            let alias = label(&row["alias"]).filter(|s| !s.is_empty())?;
            groups
                .entry(category.to_owned())
                .or_default()
                .push((alias.to_owned(), row["enabled"].as_bool()?));
        }
        let category = if value["selected_category_id"].is_null() {
            None
        } else {
            Some(label(&value["selected_category_id"])?.to_owned()).filter(|s| !s.is_empty())
        };
        Some(Self {
            generation: value["control_generation"].as_u64().filter(|g| *g > 0)?,
            revision: value["mount_revision"].as_u64()?,
            release: release.into(),
            current: current.into(),
            category,
            source: source.into(),
            rebase,
            repair,
            idle_reset: value["idle_reset_supported"] == true,
            reset_slots: value["mutation_effective_enabled"].as_bool()?,
            groups,
            enabled: items.iter().filter(|v| v["enabled"] == true).count(),
            total: items.len(),
        })
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum Python {
    Absent,
    Ready(u64),
    Busy,
}

#[derive(PartialEq, Eq, Clone, Debug)]
struct Runtime {
    python: Python,
    mutation_revision: u64,
}

impl Runtime {
    fn parse(owner: &str, v: &Value) -> Option<Self> {
        if v["chat_id"] != owner
            || !matches!(v.get("active_run_id")?, Value::Null | Value::String(_))
        {
            return None;
        }
        let python =
            if v["busy"].as_bool()? || v["active_run_id"].as_str().is_some_and(|s| !s.is_empty()) {
                Python::Busy
            } else {
                let kernel = &v["kernel"];
                match kernel["state"].as_str()? {
                    "absent" if kernel["generation"] == 0 => Python::Absent,
                    "ready" => Python::Ready(kernel["generation"].as_u64().filter(|n| *n > 0)?),
                    "starting" | "busy" => Python::Busy,
                    _ => return None,
                }
            };
        Some(Self {
            python,
            mutation_revision: v["mutation_authority_revision"].as_u64()?,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct Queue {
    revision: Option<u64>,
    tickets: Vec<String>,
}

impl Queue {
    fn capture(deck: &Deck) -> Self {
        let state = &deck.current().expect("ready tool owner").controls;
        Self {
            revision: state.queue_revision(),
            tickets: state.items.iter().map(|item| item.ticket.clone()).collect(),
        }
    }

    fn matches(&self, deck: &Deck) -> bool {
        deck.current().is_some_and(|c| {
            c.controls.queue_revision() == self.revision
                && c.controls
                    .items
                    .iter()
                    .map(|item| &item.ticket)
                    .eq(&self.tickets)
        })
    }

    fn wire(&self) -> Value {
        json!({"revision":self.revision, "tickets":self.tickets})
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Snapshot {
    pub catalog: Catalog,
    runtime: Runtime,
    queue: Queue,
}

impl Snapshot {
    pub fn parked_count(&self) -> usize {
        self.queue.tickets.len()
    }

    pub fn action(&self) -> Option<Change> {
        let c = &self.catalog;
        if self.parked_count() > 0 {
            return (c.rebase && self.runtime.python == Python::Absent).then_some(Change::Rebase);
        }
        let reset = c.source == "native" && !c.rebase && c.current == c.release;
        match self.runtime.python {
            Python::Ready(g) if g == c.generation && reset && c.idle_reset => Some(Change::Reset),
            Python::Ready(g) if g == c.generation && (reset || c.rebase) => Some(Change::Release),
            Python::Absent if c.rebase => Some(Change::Rebase),
            Python::Absent if reset => Some(Change::Reset),
            _ => None,
        }
    }
    pub fn live_reset(&self) -> bool {
        self.action() == Some(Change::Reset) && matches!(self.runtime.python, Python::Ready(_))
    }
    pub fn kernel_label(&self) -> &'static str {
        match self.runtime.python {
            Python::Absent => "Python is closed",
            Python::Ready(_) => "Python is running",
            Python::Busy => "Python is busy",
        }
    }
}

struct Read {
    catalog_id: String,
    runtime_id: String,
    catalog: Option<Catalog>,
    runtime: Option<Runtime>,
    review: bool,
    queue: Queue,
    proof: Option<Value>,
    deadline: Instant,
}

struct Write {
    id: String,
    change: Change,
    proof: Option<Value>,
    deadline: Instant,
}

#[derive(Default)]
pub struct Tools {
    owner: String,
    epoch: u64,
    pub snapshot: Option<Snapshot>,
    read: Option<Read>,
    review_until: Option<Instant>,
    parked_review: Option<Value>,
    write: Option<Write>,
    reload: bool,
    refresh_deck: bool,
    pub note: &'static str,
}

pub fn idle(deck: &Deck) -> bool {
    // Continuity, restore and cell controls still require an empty queue.
    available(deck) && deck.current().is_some_and(|c| c.controls.items.is_empty())
}

pub fn available(deck: &Deck) -> bool {
    !deck.active.is_empty()
        && deck.ready()
        && !deck.questions.pending(&deck.active)
        && deck.current().is_some_and(|c| {
            c.pending.is_none()
                && c.controls_idle()
                && c.controls.ready()
                && c.goals.synced
                && (c.controls.items.is_empty()
                    || (!c.controls_waiting()
                        && c.controls.queue_revision().is_some()
                        && c.controls.items.iter().all(|i| i.state == "parked")))
                && c.goals
                    .current
                    .as_ref()
                    .is_none_or(|g| g.status != Status::Active)
        })
}

impl Tools {
    pub fn active(&self, deck: &Deck) -> bool {
        self.epoch > 0 && self.epoch == deck.epoch && self.owner == deck.active
    }
    pub fn waiting(&self) -> bool {
        self.read.is_some() || self.write.is_some()
    }
    pub fn confirming(&self) -> bool {
        self.review_until.is_some()
    }
    pub fn writing(&self) -> bool {
        self.write.is_some()
    }
    pub fn cancel(&mut self) {
        self.review_until = None;
        self.parked_review = None;
    }
    fn invalidate(&mut self, note: &'static str) {
        self.read = None;
        self.write = None;
        self.snapshot = None;
        self.cancel();
        self.note = note;
        self.reload = false;
    }
    fn clear(&mut self, deck: &mut Deck) {
        if self.writing()
            && let Some(chat) = deck.chats.get_mut(&self.owner)
        {
            chat.notice = UNCERTAIN.into();
        }
        *self = Self::default();
    }
    pub fn update(&mut self, deck: &mut Deck, visible: bool, now: Instant) -> Vec<Value> {
        if !self.active(deck) || (!visible && !self.writing()) {
            if self.epoch != 0 {
                self.clear(deck);
            }
            if !visible || !deck.ready() {
                return Vec::new();
            }
            self.epoch = deck.epoch;
            self.owner = deck.active.clone();
            self.reload = true;
        }
        if self.write.as_ref().is_some_and(|p| p.deadline <= now) {
            self.invalidate(UNCERTAIN);
        } else if self.read.as_ref().is_some_and(|p| p.deadline <= now) {
            self.invalidate("Tool details timed out. Refresh to check again.");
        } else if self.review_until.is_some_and(|deadline| deadline <= now) {
            self.cancel();
            self.note = "Confirmation expired. Review the current details again.";
        }
        if !available(deck) && !self.writing() {
            self.invalidate("");
            self.reload = true;
        } else if !self.writing()
            && (self
                .read
                .as_ref()
                .is_some_and(|read| !read.queue.matches(deck))
                || self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| !s.queue.matches(deck)))
        {
            self.invalidate(STALE);
            self.reload = true;
        }
        if self.reload && available(deck) {
            let mut commands = self.read_pair(deck, false, now);
            if std::mem::take(&mut self.refresh_deck) {
                if let Some(inventory) = deck.inventory() {
                    commands.push(inventory);
                }
                commands.extend(deck.refresh_runtime());
            }
            return commands;
        }
        Vec::new()
    }
    pub fn load(&mut self, deck: &Deck, review: bool, now: Instant) -> Vec<Value> {
        if self.waiting()
            || !self.active(deck)
            || !available(deck)
            || (review
                && !self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.queue.matches(deck) && s.action().is_some()))
        {
            return Vec::new();
        }
        self.note = "";
        self.read_pair(deck, review, now)
    }
    fn read_pair(&mut self, deck: &Deck, review: bool, now: Instant) -> Vec<Value> {
        self.reload = false;
        self.cancel();
        if !review {
            self.snapshot = None;
        }
        let catalog_id = Uuid::new_v4().to_string();
        let runtime_id = Uuid::new_v4().to_string();
        let queue = Queue::capture(deck);
        let mut request = json!({"type":"tools:get","request_id":catalog_id});
        if review && !queue.tickets.is_empty() {
            request["chat_id"] = self.owner.clone().into();
            request["parked_queue"] = queue.wire();
        }
        let commands = vec![
            request,
            json!({"type":"chat:runtime:get","request_id":runtime_id,"id":self.owner}),
        ];
        self.read = Some(Read {
            catalog_id,
            runtime_id,
            catalog: None,
            runtime: None,
            review,
            queue,
            proof: None,
            deadline: now + TIMEOUT,
        });
        commands
    }
    pub fn confirm(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        let until = self.review_until.take()?;
        let proof = self.parked_review.take();
        if !self.active(deck) || !available(deck) || self.waiting() || until <= now {
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        if !snapshot.queue.matches(deck) || (snapshot.parked_count() > 0) != proof.is_some() {
            return None;
        }
        let change = snapshot.action()?;
        let c = &snapshot.catalog;
        let id = Uuid::new_v4().to_string();
        let mut cmd = match change {
            Change::Release => {
                json!({"type":change.event(),"request_id":id,"chat_id":self.owner,"generation":c.generation})
            }
            Change::Reset | Change::Rebase => {
                json!({"type":change.event(),"request_id":id,"confirmed":true,"id":self.owner,
                "expected_generation":c.generation, "expected_mount_revision":c.revision,
                "expected_release_id":c.release, "target_release_id":c.current})
            }
        };
        if change == Change::Rebase && (c.repair.is_some() || proof.is_some()) {
            cmd["expected_rebase_reason"] = c
                .repair
                .map_or("stale_catalog_release", Repair::reason)
                .into();
        }
        if let Some(proof) = &proof {
            cmd["parked_review"] = proof.clone();
        }
        self.write = Some(Write {
            id,
            change,
            proof,
            deadline: now + TIMEOUT,
        });
        Some(cmd)
    }
    fn matches(&self, id: &str) -> bool {
        self.read
            .as_ref()
            .is_some_and(|r| r.runtime_id == id || r.catalog_id == id)
            || self.write.as_ref().is_some_and(|w| w.id == id)
    }
    pub fn failed(&mut self, msg: &Value) -> bool {
        if !msg["request_id"]
            .as_str()
            .is_some_and(|id| self.matches(id))
        {
            return false;
        }
        self.invalidate("The request could not be sent. Refresh before trying again.");
        true
    }

    pub fn receive(&mut self, deck: &Deck, msg: &Value, now: Instant) -> bool {
        if !self.active(deck) {
            return false;
        }
        let id = msg["request_id"].as_str().unwrap_or_default();
        let kind = msg["type"].as_str().unwrap_or_default();
        if !self.matches(id) {
            if (self.confirming() || self.read.as_ref().is_some_and(|r| r.review))
                && self.snapshot.as_ref().is_some_and(|s| match kind {
                    "chat:runtime" if msg["id"] == self.owner => {
                        Runtime::parse(&self.owner, &msg["runtime"]).as_ref() != Some(&s.runtime)
                    }
                    "tools" if msg["chat_id"] == self.owner => {
                        Catalog::parse(&msg["catalog"]).as_ref() != Some(&s.catalog)
                    }
                    "start" | "run:settled" if msg["session_id"] == self.owner => true,
                    "goal:updated" | "chat:window:state"
                        if msg["session_id"] == self.owner && s.parked_count() > 0 =>
                    {
                        true
                    }
                    _ => false,
                })
            {
                self.invalidate(STALE);
            }
            return false;
        }
        if let Some(write) = &self.write {
            let success = receipt(
                &self.owner,
                write,
                &self.snapshot.as_ref().unwrap().catalog,
                msg,
                now,
            );
            self.invalidate(success);
            self.refresh_deck = true;
            self.reload = true;
            return true;
        }
        let Some(read) = &mut self.read else {
            return false;
        };
        if now >= read.deadline || !available(deck) || !read.queue.matches(deck) {
            self.invalidate(STALE);
            return true;
        }
        let valid = if id == read.catalog_id {
            if kind == "tools"
                && msg["chat_id"] == self.owner
                && msg["catalog"]["chat_id"] == self.owner
                && read.catalog.is_none()
            {
                read.catalog = Catalog::parse(&msg["catalog"]);
                read.proof = msg.get("parked_review").cloned();
                read.catalog.is_some()
            } else {
                false
            }
        } else if kind == "chat:runtime"
            && msg["id"] == self.owner
            && msg["session_id"] == self.owner
            && read.runtime.is_none()
        {
            read.runtime = Runtime::parse(&self.owner, &msg["runtime"]);
            read.runtime.is_some()
        } else {
            false
        };
        if !valid {
            self.invalidate("Couldn’t verify this chat’s tools. Refresh before making changes.");
            return true;
        }
        if read.runtime.is_some() && read.catalog.is_some() {
            let read = self.read.take().unwrap();
            let next = Snapshot {
                catalog: read.catalog.unwrap(),
                runtime: read.runtime.unwrap(),
                queue: read.queue,
            };
            if read.review {
                let verified = match &read.proof {
                    None => next.parked_count() == 0,
                    Some(proof) => {
                        next.parked_count() > 0
                            && proof.as_object().is_some_and(|row| row.len() == 3)
                            && label(&proof["review_id"]).is_some_and(|id| !id.is_empty())
                            && proof["queue"] == next.queue.wire()
                            && proof["mutation_revision"] == next.runtime.mutation_revision
                    }
                };
                if verified && self.snapshot.as_ref() == Some(&next) && next.action().is_some() {
                    self.parked_review = read.proof;
                    self.review_until = Some(now + Duration::from_secs(30));
                } else {
                    self.note = STALE;
                }
            }
            self.snapshot = Some(next);
        }
        true
    }
}

fn receipt(owner: &str, write: &Write, c: &Catalog, msg: &Value, now: Instant) -> &'static str {
    if write.deadline <= now {
        return UNCERTAIN;
    }
    let kind = msg["type"].as_str().unwrap_or_default();
    let r = &msg["result"];
    if write.change == Change::Release {
        if kind != "kernel:release:result" || msg["chat_id"] != owner {
            return UNCERTAIN;
        }
        return if msg["ok"] == true && matches!(r["status"].as_str(), Some("absent" | "closed")) {
            "Python closed. Review the updated catalog before making a change."
        } else {
            "Python could not be closed. Check its current state."
        };
    }
    if msg["id"] != owner {
        return UNCERTAIN;
    }
    if kind == format!("{}:rejected", write.change.event()) && msg["may_have_applied"] == false {
        return match msg["error"].as_str() {
            Some("release_kernel_first") => "Close this chat’s Python session first.",
            Some("session_busy") => "Check the active turn, goal and queue before trying again.",
            Some("stale_catalog" | "stale_queue_revision" | "catalog_owner_required") => STALE,
            _ => "The host declined this change. Check the latest details.",
        };
    }
    if kind != format!("{}:done", write.change.event())
        || r["chat_id"] != owner
        || r.get("parked_review") != write.proof.as_ref()
        || r["catalog_release_id"] != c.current
        || r["mount_revision"]
            .as_u64()
            .is_none_or(|rev| rev <= c.revision)
    {
        return UNCERTAIN;
    }
    match write.change {
        Change::Rebase if r["rebased_from"] == c.release && r["changed"] == true => {
            if let Some(repair) = c.repair {
                if r[repair.reason()] == true
                    && r["mutation_evidence_preserved"] == true
                    && r["mutation_state_discarded"] == false
                {
                    "Catalog repaired. Tool records were archived and Mutation writes are off."
                } else {
                    UNCERTAIN
                }
            } else if r["mutation_evidence_preserved"] == true {
                UNCERTAIN
            } else {
                "The chat now uses the current tool catalog."
            }
        }
        Change::Reset
            if r["mutation_reset"]["ok"] == true && r["mutation_reset"]["preserved"] == true =>
        {
            "Category reset. Activated tools were preserved."
        }
        Change::Reset if r["mutation_reset"]["ok"] == true => {
            "Category and active tool slots reset."
        }
        _ => UNCERTAIN,
    }
}

#[cfg(test)]
#[path = "tool_catalog_tests.rs"]
mod tests;
