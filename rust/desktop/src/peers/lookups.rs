use super::{Composer, Kind, Panel};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

// The desktop owns this across Settings panels and reconnects. No message
// content, name, group membership or permission survives with the lookup.
#[derive(Clone, Default)]
pub struct Lookups(Arc<Mutex<VecDeque<Lookup>>>);

#[derive(Clone)]
pub(super) struct Lookup {
    pub chat: String,
    pub to: String,
    pub reply_to: Option<String>,
    pub request: String,
    pub kind: Kind,
    pub digest: String,
}

impl Lookups {
    pub(super) fn remember(&self, chat: &str, draft: &Composer) {
        let (body, kind) = draft.preview();
        let item = Lookup {
            chat: chat.to_owned(),
            to: draft.to.clone(),
            reply_to: draft.reply_to.clone(),
            request: draft.request().to_owned(),
            kind,
            digest: crate::review::sha256(body.as_bytes()),
        };
        let mut rows = self.0.lock().unwrap();
        rows.push_front(item);
        rows.truncate(32);
    }

    pub(super) fn forget(&self, chat: &str, request: &str) {
        self.0
            .lock()
            .unwrap()
            .retain(|row| row.chat != chat || row.request != request);
    }

    pub(super) fn find(&self, chat: &str, request: &str) -> Option<Lookup> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|row| row.chat == chat && row.request == request)
            .cloned()
    }
}

impl Panel {
    pub fn unconfirmed(&self) -> Vec<(String, String)> {
        if !self.messaging || self.epoch == 0 {
            return Vec::new();
        }
        self.lookups
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|row| row.chat == self.chat)
            .map(|row| (row.request.clone(), row.to.clone()))
            .collect()
    }
}
