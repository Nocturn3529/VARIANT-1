pub(crate) mod live;
mod policy;
pub(crate) mod schema;
pub(crate) mod setup;
mod snapshot;
use crate::local_models::hex;
pub use policy::{Change, Field};
use serde_json::{Value, json};
pub use snapshot::{Pair, Policy, Snapshot};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

const READ_FAILED: &str =
    "Couldn’t verify the messaging settings. Refresh before reviewing requests.";
const CONFIG: &str =
    "Messaging settings are unreadable. Check the profile configuration and refresh.";
const UNKNOWN: &str =
    "The messaging change wasn’t confirmed. Refresh to check access before trying again.";
const CHANGED: &str = "Messaging settings changed. Refresh to review current access.";
const EXPIRED: &str = "The review expired. Refresh to check current access.";
const VALID: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Pending,
    Paired,
    Policy,
    Setup,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Deny,
    Revoke,
}

impl Decision {
    fn command(self) -> &'static str {
        match self {
            Self::Approve => "messaging:pairing:approve",
            Self::Deny => "messaging:pairing:deny",
            Self::Revoke => "messaging:pairing:revoke",
        }
    }
    fn success(self) -> &'static str {
        match self {
            Self::Approve => "User paired. Refresh before another change.",
            Self::Deny => "Request denied. Refresh before another change.",
            Self::Revoke => {
                "Pairing revoked. Other allow rules still apply. Refresh before another change."
            }
        }
    }
}

pub enum Action {
    Live(live::Choice),
    Tab(Tab),
    Page(usize),
    Refresh,
    Review(Decision, usize),
    ReviewPolicy(usize),
    Setup(usize),
    ReviewSetup,
    Cancel,
    Confirm,
}

enum Receipt {
    Pair(Decision, Pair),
    Policy(Change),
    Setup(setup::Receipt),
}

struct Request {
    id: String,
    deadline: Instant,
    decision: Option<Receipt>,
}

impl Request {
    fn new(now: Instant, decision: Option<Receipt>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            deadline: now + Duration::from_secs(15),
            decision,
        }
    }
}

pub const PAGE: usize = 12;
pub struct Panel {
    epoch: u64,
    pub(crate) live_owner: Option<String>,
    pub(crate) live: live::State,
    pending: Option<Request>,
    proof: Option<Zeroizing<String>>,
    expires: Instant,
    pub data: Option<Snapshot>,
    pub tab: Tab,
    pub page: usize,
    pub review: Option<(Decision, Pair)>,
    offers: Vec<policy::Offer>,
    selected_policy: Option<usize>,
    pub setup: Option<setup::Controls>,
    pub notice: &'static str,
    pub serial: u64,
}

impl Panel {
    pub fn open(epoch: u64, now: Instant) -> Option<(Box<Self>, Value)> {
        if epoch == 0 {
            return None;
        }
        let mut panel = Box::new(Self {
            epoch,
            live_owner: None,
            live: live::State::Idle,
            pending: None,
            proof: None,
            expires: now,
            data: None,
            tab: Tab::Pending,
            page: 0,
            review: None,
            offers: Vec::new(),
            selected_policy: None,
            setup: None,
            notice: "",
            serial: 0,
        });
        let cmd = panel.read(now);
        Some((panel, cmd))
    }
    pub fn waiting(&self) -> bool {
        self.pending.is_some() || self.live.waiting()
    }
    pub fn editable(&self) -> bool {
        self.proof.is_some()
    }
    pub fn saving(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.decision.is_some())
    }
    fn changed(&mut self) {
        self.serial = self.serial.wrapping_add(1);
    }
    fn clear(&mut self, notice: &'static str) {
        self.live = live::State::Idle;
        self.pending = None;
        self.data = None;
        self.proof = None;
        self.review = None;
        self.offers.clear();
        self.selected_policy = None;
        self.setup = None;
        self.page = 0;
        self.notice = notice;
        self.changed();
    }
    fn read(&mut self, now: Instant) -> Value {
        self.clear("");
        self.expires = now + VALID;
        let request = Request::new(now, None);
        let msg = json!({"type":"messaging:get","client_request_id":request.id});
        self.pending = Some(request);
        msg
    }
    pub fn seconds(&self, now: Instant) -> u128 {
        self.expires
            .saturating_duration_since(now)
            .as_millis()
            .div_ceil(1000)
    }
    pub fn tick(&mut self, epoch: u64, now: Instant) {
        if self.epoch == 0 {
            return;
        }
        if self.epoch != epoch {
            self.epoch = 0;
            self.live_owner = None;
            self.clear("Reopen Messaging after reconnecting.");
        } else if let Some(notice) = self.live.expired(now) {
            self.clear(notice);
        } else if self.pending.as_ref().is_some_and(|p| now >= p.deadline) {
            self.clear(if self.saving() { UNKNOWN } else { READ_FAILED });
        } else if self.proof.is_some() && now >= self.expires {
            self.clear(EXPIRED);
        }
    }
    pub fn act(&mut self, epoch: u64, action: Action, now: Instant) -> Option<Value> {
        self.tick(epoch, now);
        if self.epoch == 0 || self.waiting() {
            return None;
        }
        if matches!(action, Action::Refresh) {
            return Some(self.read(now));
        }
        if let Action::Live(choice) = action {
            return self.connection(choice, now);
        }
        if !self.live.idle() {
            return None;
        }
        if self.setup.as_ref().is_some_and(|s| s.form.is_some()) {
            return self.edit_setup(action, now);
        }
        if let Some(index) = self.selected_policy {
            match action {
                Action::Confirm if self.editable() => {
                    let offer = self.offers.get(index)?;
                    let request = Request::new(now, Some(Receipt::Policy(offer.change.clone())));
                    let cmd = offer.request(&request.id);
                    self.clear("");
                    self.pending = Some(request);
                    return Some(cmd);
                }
                Action::Cancel => {
                    self.selected_policy = None;
                    self.changed();
                }
                _ => (),
            }
            return None;
        }
        if let Some((decision, pair)) = &self.review {
            match action {
                Action::Confirm => {
                    let proof = self.proof.take()?;
                    let request = Request::new(now, Some(Receipt::Pair(*decision, pair.clone())));
                    let mut cmd = json!({"type":decision.command(),"platform":pair.platform,"user_id":pair.user,
                      "expected_pairing_guard":proof.as_str(),"client_request_id":request.id,"confirmed":true});
                    if let Some(id) = &pair.request {
                        cmd["request_id"] = id.as_str().into();
                    }
                    self.clear("");
                    self.pending = Some(request);
                    return Some(cmd);
                }
                Action::Cancel => {
                    self.review = None;
                    self.changed();
                }
                _ => (),
            }
            return None;
        }
        let snapshot = self.data.as_ref()?;
        match action {
            Action::Tab(tab) => {
                self.tab = tab;
                self.page = 0;
                self.changed();
            }
            Action::Page(page) => {
                let total = match self.tab {
                    Tab::Pending => snapshot.pending.len(),
                    Tab::Paired => snapshot.paired.len(),
                    Tab::Policy => snapshot.policies.len(),
                    Tab::Setup => 0,
                };
                if page < total.div_ceil(PAGE) {
                    self.page = page;
                    self.changed();
                }
            }
            Action::Setup(index) if self.tab == Tab::Setup && self.editable() => {
                self.setup.as_mut()?.begin(index, snapshot)?;
                self.changed();
            }
            Action::ReviewPolicy(index) if self.tab == Tab::Policy && self.editable() => {
                let change = &self.offers.get(index)?.change;
                if change.adapter.is_empty()
                    || snapshot
                        .policy_rows()
                        .into_iter()
                        .skip(self.page * PAGE)
                        .take(PAGE)
                        .any(|(id, _)| id == &change.adapter)
                {
                    self.selected_policy = Some(index);
                    self.changed();
                }
            }
            Action::Review(decision, index) if self.editable() && index / PAGE == self.page => {
                let pair = match (decision, self.tab) {
                    (Decision::Approve | Decision::Deny, Tab::Pending) => {
                        snapshot.pending.get(index)?
                    }
                    (Decision::Revoke, Tab::Paired) => snapshot.paired.get(index)?,
                    _ => return None,
                };
                if !snapshot.policies.contains_key(&pair.platform) {
                    return None;
                }
                self.review = Some((decision, pair.clone()));
                self.changed();
            }
            _ => (),
        }
        None
    }

    pub fn failed(&mut self, receipt: &Value) -> bool {
        if self.live.matched(receipt) {
            self.clear(self.live.failure());
            return true;
        }
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| receipt["client_request_id"] == p.id)
        {
            return false;
        }
        self.clear(if self.saving() { UNKNOWN } else { READ_FAILED });
        true
    }

    pub fn receive(&mut self, epoch: u64, msg: &Value, now: Instant) {
        self.tick(epoch, now);
        if self.epoch == 0 {
            return;
        }
        if msg["type"] == "messaging:live:result" {
            self.receive_live(msg, now);
            return;
        }
        let gateway = msg["type"] == "messaging:gateway";
        if !self.live.idle()
            && (gateway || self.live.matched(msg) || msg.get("client_request_id").is_none())
        {
            self.clear(if self.live.deciding() {
                self.live.failure()
            } else {
                CHANGED
            });
            return;
        }
        if gateway && msg["config_error"] != "" {
            self.clear(CONFIG);
            return;
        }
        if msg.get("client_request_id").is_none() {
            if self.waiting()
                && !self.saving()
                && msg.get("pairing_guard_required").is_none()
                && let Some(data) = Snapshot::read(msg)
            {
                self.clear("Pairing changes are unavailable on this host.");
                self.data = Some(data);
            } else if self.waiting() {
                self.clear(if self.saving() { UNKNOWN } else { CHANGED });
            } else if self.editable() || self.data.is_some() {
                self.clear(CHANGED);
            }
            return;
        }
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| msg["client_request_id"] == p.id)
        {
            return;
        }
        let Some(request) = self.pending.take() else {
            return;
        };
        let Some(data) = Snapshot::read(msg) else {
            self.clear(if request.decision.is_some() {
                UNKNOWN
            } else {
                READ_FAILED
            });
            return;
        };
        self.clear("");
        if let Some(receipt) = request.decision {
            self.notice = match receipt {
                Receipt::Pair(decision, original)
                    if data.confirms(decision, &original)
                        && msg.get("policy_saved").is_none()
                        && msg.get("setup_saved").is_none() =>
                {
                    decision.success()
                }
                Receipt::Policy(change) if change.confirmed(msg, &data) => {
                    "Policy saved. Refresh before another change."
                }
                Receipt::Setup(receipt) if receipt.confirmed(msg, &data) => {
                    "Setup saved. The adapter stays disabled. Refresh before another change."
                }
                _ => {
                    self.clear(UNKNOWN);
                    return;
                }
            };
        } else if msg["pairing_guard_required"] == true
            && msg["pairing_deny_supported"] == true
            && msg.get("policy_saved").is_none()
            && msg.get("setup_saved").is_none()
            && let Some(guard) = msg["pairing_guard"].as_str().filter(|s| hex(s, 64))
        {
            self.proof = Some(Zeroizing::new(guard.into()));
            let issued = self.expires - VALID;
            if let Some((offers, lifetime)) = policy::offers(msg, &data) {
                self.offers = offers;
                self.expires = issued + lifetime;
            }
            if let Some((setup, lifetime)) = setup::Controls::parse(msg, &data) {
                self.expires = self.expires.min(issued + lifetime);
                self.setup = Some(setup);
            }
            if now >= self.expires {
                self.clear(EXPIRED);
                return;
            }
        } else {
            self.notice = "Pairing changes are unavailable on this host.";
        }
        self.data = Some(data);
    }
}

#[cfg(test)]
pub(crate) mod tests;
