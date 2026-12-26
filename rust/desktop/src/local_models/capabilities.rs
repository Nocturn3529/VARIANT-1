use super::{Duration, Instant, Library, Uuid, Value, json, text};
use crate::deck::Deck;

pub(crate) struct Snapshot {
    epoch: u64,
    chat: String,
    route: Value,
    local: String,
    pub state: State,
}

pub(crate) enum State {
    Loading {
        id: String,
        until: Instant,
    },
    Unavailable,
    Ready {
        tools: bool,
        reasoning: bool,
        vision: bool,
        context: u64,
    },
}

fn route(deck: &Deck) -> Option<&Value> {
    let route = &deck.current()?.route;
    (deck.ready()
        && !deck.active.is_empty()
        && matches!(route["mode"].as_str(), Some("cloud" | "local"))
        && text(route["model"].as_str()?, 4096)
        && route["provider"].as_str().is_some_and(|s| text(s, 512)))
    .then_some(route)
}

impl Snapshot {
    pub(super) fn failed(&mut self, frame: &Value) -> bool {
        if matches!(&self.state, State::Loading { id, .. } if frame["request_id"] == *id) {
            self.state = State::Unavailable;
            return true;
        }
        false
    }

    fn parse(&self, frame: &Value) -> Option<State> {
        if frame["type"] != "capabilities"
            || frame["session_id"] != self.chat
            || frame["source"] != self.route["mode"]
            || frame["model"] != self.route["model"]
            || frame["provider"] != self.route["provider"]
            || !frame["error"].is_null()
        {
            return None;
        }
        let tools = frame["tools"].as_bool()?;
        let reasoning = frame["thinking"].as_bool()?;
        let vision = frame["vision"].as_bool()?;
        let context = frame["ctx_size"].as_u64()?;
        // Unresolved routes produce an all-false snapshot with no known context.
        (tools || reasoning || vision || context > 0).then_some(State::Ready {
            tools,
            reasoning,
            vision,
            context,
        })
    }
}

impl Library {
    pub fn sync_capabilities(&mut self, deck: &Deck, now: Instant) -> bool {
        let Some(selected) = route(deck).filter(|_| deck.active == self.viewer) else {
            self.capabilities = None;
            return false;
        };
        if let Some(snapshot) = &mut self.capabilities {
            if snapshot.epoch != deck.epoch
                || snapshot.chat != deck.active
                || snapshot.route != *selected
                || snapshot.local != deck.local_model
            {
                self.capabilities = None;
            } else if matches!(snapshot.state, State::Loading { until, .. } if now >= until) {
                snapshot.state = State::Unavailable;
            }
        }
        true
    }

    pub fn check_capabilities(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !self.sync_capabilities(deck, now)
            || self.busy()
            || self.review().is_some()
            || self
                .capabilities
                .as_ref()
                .is_some_and(|s| matches!(s.state, State::Loading { .. }))
        {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        let request = json!({"type":"capabilities:get","scope":"session","session_id":deck.active,"request_id":id});
        self.capabilities = Some(Snapshot {
            epoch: deck.epoch,
            chat: deck.active.clone(),
            route: route(deck)?.clone(),
            local: deck.local_model.clone(),
            state: State::Loading {
                id,
                until: now + Duration::from_secs(15),
            },
        });
        Some(request)
    }

    pub fn receive_capabilities(&mut self, frame: &Value, now: Instant) -> bool {
        let Some(snapshot) = &mut self.capabilities else {
            return false;
        };
        let State::Loading { id, until } = &snapshot.state else {
            return false;
        };
        if frame["request_id"] != *id
            || !matches!(frame["type"].as_str(), Some("capabilities" | "error"))
        {
            return false;
        }
        snapshot.state = if now < *until {
            snapshot.parse(frame).unwrap_or(State::Unavailable)
        } else {
            State::Unavailable
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(now: Instant) -> (Deck, Library, Value) {
        let mut deck = Deck::default();
        deck.online(8);
        deck.active = "alpha".into();
        deck.ingest(
            json!({"type":"chat:session","session":{"id":"alpha","messages":[],"model_route":{
                "mode":"cloud","provider":"demo","model":"demo-1"
            }}}),
        );
        let mut library = Library {
            viewer: deck.active.clone(),
            ..Default::default()
        };
        let request = library.check_capabilities(&deck, now).unwrap();
        assert_eq!(
            request,
            json!({"type":"capabilities:get","scope":"session","session_id":"alpha","request_id":request["request_id"]})
        );
        assert!(library.check_capabilities(&deck, now).is_none());
        let frame = json!({"type":"capabilities","request_id":request["request_id"],"session_id":"alpha","provider":"demo","model":"demo-1","source":"cloud","tools":true,"thinking":false,"vision":true,"ctx_size":8192});
        (deck, library, frame)
    }

    #[test]
    fn snapshot_only_reads_this_chat_and_clears_on_route_or_connection_change() {
        let now = Instant::now();
        let (mut deck, mut library, mut frame) = read(now);
        assert!(library.receive_capabilities(&frame, now));
        assert!(matches!(
            library.capabilities.as_ref().unwrap().state,
            State::Ready {
                tools: true,
                reasoning: false,
                vision: true,
                context: 8192
            }
        ));
        deck.chats.get_mut("alpha").unwrap().route["model"] = "other".into();
        assert!(library.sync_capabilities(&deck, now));
        assert!(library.capabilities.is_none());
        frame["request_id"] = library.check_capabilities(&deck, now).unwrap()["request_id"].clone();
        deck.epoch += 1;
        library.sync_capabilities(&deck, now);
        assert!(!library.receive_capabilities(&frame, now));
    }

    #[test]
    fn snapshot_rejects_wrong_scope_malformed_and_late_reads() {
        let now = Instant::now();
        for key in [
            "model",
            "provider",
            "source",
            "session_id",
            "tools",
            "vision",
            "thinking",
            "ctx_size",
        ] {
            let (_, mut library, mut frame) = read(now);
            frame[key] = "different".into();
            assert!(library.receive_capabilities(&frame, now));
            assert!(matches!(
                library.capabilities.unwrap().state,
                State::Unavailable
            ));
        }
        let (deck, mut library, frame) = read(now);
        assert!(library.receive_capabilities(&frame, now + Duration::from_secs(15)));
        assert!(matches!(
            library.capabilities.as_ref().unwrap().state,
            State::Unavailable
        ));
        let next = library.check_capabilities(&deck, now).unwrap();
        assert!(!library.receive_capabilities(&frame, now));
        assert!(library.failed(&next));
        assert!(!library.busy());
    }
}
