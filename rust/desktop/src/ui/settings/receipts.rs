// A settings page can go away before a write is acknowledged. Move its
// existing receiver (including its exact receipt validator) out of the UI.
// Nothing here has a transport or can post follow-up commands.
use super::*;
use crate::accounts::{Accounts, Reply, Stage, endpoints};

#[derive(Default)]
pub(in crate::ui) struct Receipts {
    pub(super) peer_lookups: crate::peers::Lookups,
    // At most one entry per page. Opening a second editor for that page is
    // blocked until verification, timeout or a change of owner.
    held: std::collections::HashMap<Page, Held>,
    // Account frames arrive on a separate typed channel. The only provider
    // state kept here is after cancel() has cleared any sign-in challenge.
    account: Option<(u64, Box<Accounts>)>,
    pub(super) latest: String,
}

struct Held {
    epoch: u64,
    owner: String,
    expires: Instant,
    panel: Box<Settings>,
}

const UNKNOWN: &str = "Change unconfirmed. Check the current settings before trying again.";
const CHECK: &str = "A reply arrived. Reopen this page to check the current settings.";

impl Receipts {
    pub(in crate::ui) fn pending(&self) -> bool {
        !self.held.is_empty() || self.account.is_some()
    }

    pub(super) fn waiting(&self, page: Page) -> bool {
        self.held.contains_key(&page) || (page == Page::Accounts && self.account.is_some())
    }

    pub(in crate::ui) fn hold_account(&mut self, panel: Accounts, epoch: u64) {
        if panel.awaiting_receipt() {
            self.account = Some((epoch, Box::new(panel)));
        }
    }

    // A Go listing can finish just after Settings closes. Report only a
    // verified list receipt so the caller can reload the local model options.
    pub(in crate::ui) fn account_reply(
        &mut self,
        deck: &mut Deck,
        reply: Option<Reply>,
        now: Instant,
    ) -> bool {
        let Some((epoch, panel)) = self.account.as_mut() else {
            return false;
        };
        let mut listed = false;
        let notice = if deck.epoch == 0 || deck.epoch != *epoch {
            UNKNOWN
        } else {
            // A read-back can be requested when this page is visible.
            // Do not issue it or retry a write from a closed page.
            let _ = panel.tick(now);
            if let Some(reply) = reply
                && panel.awaiting_receipt()
            {
                let listing = matches!(panel.stage, Stage::ListingGo { .. });
                let _ = panel.receive(reply, now);
                listed = listing && panel.take_model_refresh();
            }
            if panel.awaiting_receipt() {
                return false;
            }
            match &panel.stage {
                Stage::Endpoints(p) => p.notice.unwrap_or(CHECK),
                Stage::Uncertain | Stage::AccessUnavailable => UNKNOWN,
                _ => panel.notice.unwrap_or(CHECK),
            }
        };
        self.account = None;
        self.latest = format!("Accounts · {notice}");
        deck.notice.clone_from(&self.latest);
        listed
    }

    pub(super) fn leave(&mut self, settings: &mut Settings, deck: &mut Deck, now: Instant) {
        settings.discard_external(deck);
        if !settings.saving() {
            return;
        }
        let page = settings.page();
        let open = settings.open;
        let panel = Box::new(std::mem::take(settings));
        settings.open = open;
        self.held.insert(
            page,
            Held {
                epoch: deck.epoch,
                owner: deck.active.clone(),
                expires: now + Duration::from_secs(if page == Page::WebSearch { 240 } else { 60 }),
                panel,
            },
        );
    }

    pub(super) fn poll(
        &mut self,
        deck: &mut Deck,
        msg: Option<&Value>,
        now: Instant,
        detached: bool,
    ) {
        self.account_reply(deck, None, now);
        self.held.retain(|page, held| {
            let result = if detached
                || deck.epoch == 0
                || deck.epoch != held.epoch
                || deck.active != held.owner
                || now >= held.expires
            {
                Some(UNKNOWN)
            } else {
                held.panel.settle(deck, msg, now)
            };
            if let Some(notice) = result {
                self.latest = format!("{} · {notice}", page.name());
                deck.notice.clone_from(&self.latest);
                false
            } else {
                true
            }
        });
    }
}

impl Accounts {
    fn awaiting_receipt(&self) -> bool {
        self.saving() || matches!(self.stage, Stage::ListingGo { .. })
    }

    pub(in crate::ui) fn saving(&self) -> bool {
        match &self.stage {
            Stage::SavingAccess { .. }
            | Stage::SavingKey { .. }
            | Stage::SavingFoundry { .. }
            | Stage::Waiting { .. }
            | Stage::Canceling { .. } => true,
            Stage::Endpoints(panel) => matches!(panel.page, endpoints::Page::Saving { .. }),
            _ => false,
        }
    }
}

impl Settings {
    fn settle(&mut self, deck: &Deck, frame: Option<&Value>, now: Instant) -> Option<&'static str> {
        if let Some(panel) = self.plugins.as_mut() {
            if let Some(msg) = frame {
                panel.receive(msg, now);
            }
            return panel.background(now);
        }
        if let Some(panel) = self.search.as_mut() {
            if let Some(msg) = frame {
                panel.receive(msg, now);
            }
            return panel.background(now);
        }
        let msg = frame?;
        let kind = msg["type"].as_str()?;
        if !self.receive(msg) {
            match kind {
                "messaging:gateway" | "messaging:error" | "messaging:live:result" => {
                    self.messaging.as_mut()?.receive(deck.epoch, msg, now);
                }
                "peers:result" => {
                    self.peers.as_mut()?.receive(deck, msg, now);
                }
                "speech:settings:saved" | "speech:credential:saved" => {
                    self.voice.as_mut()?.receive(deck, msg, now);
                }
                "local-models:result" if self.local.is_some() => {
                    self.local.as_mut()?.receive(msg, now);
                }
                "local-models:result"
                | "inference:recipe:saved"
                | "inference:recipe:removed"
                | "inference:recipe:cancelled"
                | "inference:runtime:process" => {
                    self.recipes.as_mut()?.receive(msg, now);
                }
                #[cfg(any(target_os = "linux", windows))]
                _ if self.managed.as_ref().is_some_and(|p| p.expects(msg)) => {
                    self.managed.as_mut()?.receive(deck, msg, now);
                }
                _ if msg["operation"] == "mcp.server" => self.mcp.as_mut()?.receive(deck, msg, now),
                _ => return None,
            }
        }
        (!self.saving()).then_some(if kind == "error" || msg["ok"] == false {
            UNKNOWN
        } else {
            CHECK
        })
    }
}

impl Desktop {
    pub(in crate::ui) fn leave_settings(&mut self) {
        self.settings_receipts
            .leave(&mut self.settings, &mut self.deck, Instant::now());
    }

    pub(super) fn note_settings_change(&mut self, message: String) {
        self.deck.notice.clone_from(&message);
        self.settings_receipts.latest = message;
    }

    pub(in crate::ui) fn poll_settings_receipts(&mut self, msg: Option<&Value>) {
        if self.settings_receipts.pending() {
            let detached = self.windows.contains(&self.deck.active);
            self.settings_receipts
                .poll(&mut self.deck, msg, Instant::now(), detached);
        }
    }
}
