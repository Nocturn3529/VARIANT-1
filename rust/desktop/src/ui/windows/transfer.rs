use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Connecting,
    Viewing,
    Claiming,
    Loading,
    Live,
    Returning,
    Checking,
    Unconfirmed,
    Closed,
}

pub(super) struct Transfer {
    pub owner: String,
    pub epoch: u64,
    pub id: String,
    pub phase: Phase,
    pub notice: &'static str,
    request: String,
    until: Instant,
}

impl Transfer {
    pub fn new(owner: String, epoch: u64) -> Self {
        Self {
            owner,
            epoch,
            id: String::new(),
            phase: Phase::Connecting,
            notice: "",
            request: String::new(),
            until: Instant::now() + Duration::from_secs(15),
        }
    }

    pub fn bind(&mut self, id: String) -> bool {
        if self.phase != Phase::Connecting || id.is_empty() {
            return false;
        }
        self.id = id;
        self.phase = Phase::Viewing;
        true
    }

    pub fn session(&self) -> Value {
        json!({"type":"chat:session:get","id":self.owner})
    }

    pub fn request(&mut self, next: Phase) -> Option<Value> {
        let kind = match (self.phase, next) {
            (Phase::Viewing, Phase::Claiming) => "chat:window:detach",
            (Phase::Live, Phase::Returning) => "chat:window:return",
            (
                Phase::Claiming
                | Phase::Loading
                | Phase::Returning
                | Phase::Unconfirmed
                | Phase::Live,
                Phase::Checking,
            ) => "chat:window:get",
            _ => return None,
        };
        self.request = Uuid::new_v4().to_string();
        self.until = Instant::now() + Duration::from_secs(10);
        self.phase = next;
        let mut cmd = json!({"type":kind,"session_id":self.owner,"request_id":self.request});
        if next != Phase::Checking {
            cmd["window_id"] = self.id.clone().into()
        }
        Some(cmd)
    }

    pub fn disconnected(&self, msg: &Value) -> bool {
        !self.id.is_empty()
            && msg["type"] == "chat:window:state"
            && msg["ok"] == true
            && msg["session_id"] == self.owner
            && msg["request_id"] == ""
            && msg["window_id"] == self.id
            && msg["reason"] == "disconnected"
            && msg["state"] == "docked"
    }

    pub fn close(&mut self, reason: &'static str) {
        self.phase = Phase::Closed;
        self.notice = reason;
        self.request.clear();
    }

    pub fn receive(&mut self, msg: &Value) {
        if self.disconnected(msg) {
            self.close(
                "The window lost its connection. Check the conversation before sending again.",
            );
            return;
        }
        if msg["type"] != "chat:window:state"
            || self.request.is_empty()
            || msg["request_id"] != self.request
            || msg["session_id"] != self.owner
        {
            return;
        }
        if self.phase == Phase::Checking
            && msg["ok"] == true
            && msg["state"] == "docked"
            && msg["window_id"] == ""
        {
            self.close("");
            return;
        }
        if self.id.is_empty() || msg["window_id"] != self.id {
            return;
        }
        match self.phase {
            Phase::Claiming | Phase::Checking
                if msg["ok"] == true && msg["state"] == "detached" =>
            {
                self.phase = Phase::Loading;
                self.request.clear();
                self.until = Instant::now() + Duration::from_secs(12);
            }
            Phase::Returning if msg["ok"] == true && msg["state"] == "docked" => self.close(""),
            Phase::Claiming if msg["ok"] == false => {
                self.close("Couldn’t detach this chat. Finish any active turn and try again.")
            }
            Phase::Returning if msg["ok"] == false && msg["error"] == "window_busy" => {
                self.phase = Phase::Live;
                self.request.clear();
                self.notice = "Finish the active turn before docking this chat.";
            }
            Phase::Returning | Phase::Checking if msg["ok"] == false => self.uncertain(),
            _ => (),
        }
    }

    pub fn uncertain(&mut self) {
        self.phase = Phase::Unconfirmed;
        self.notice = "Window ownership is unconfirmed. Check its status before continuing.";
        self.request.clear();
    }

    pub fn expire(&mut self, now: Instant) -> Option<Value> {
        if now < self.until {
            return None;
        }
        match self.phase {
            Phase::Connecting | Phase::Viewing => self.close("The chat window didn’t connect."),
            Phase::Claiming | Phase::Returning => return self.request(Phase::Checking),
            Phase::Checking | Phase::Loading => self.uncertain(),
            _ => (),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim() -> (Transfer, Value) {
        let mut t = Transfer::new("A".into(), 5);
        assert!(t.bind("pin".into()));
        let cmd = t.request(Phase::Claiming).unwrap();
        assert!(t.request(Phase::Claiming).is_none());
        let ack = json!({"type":"chat:window:state","session_id":"A","window_id":"pin","ok":true,"state":"detached","request_id":cmd["request_id"]});
        (t, ack)
    }

    #[test]
    fn a_window_transfer_and_return_require_exact_receipts() {
        let (mut t, mut ack) = claim();
        for key in [
            "session_id",
            "window_id",
            "state",
            "request_id",
            "type",
            "ok",
        ] {
            let mut wrong = ack.clone();
            wrong[key] = "other".into();
            t.receive(&wrong);
            assert_eq!(t.phase, Phase::Claiming);
        }
        t.receive(&ack);
        assert_eq!(t.phase, Phase::Loading);
        assert!(t.request(Phase::Returning).is_none());
        t.phase = Phase::Live;
        let back = t.request(Phase::Returning).unwrap();
        assert!(t.request(Phase::Returning).is_none());
        ack["state"] = "docked".into();
        t.receive(&ack);
        assert_eq!(t.phase, Phase::Returning);
        ack["request_id"] = back["request_id"].clone();
        t.receive(&ack);
        assert_eq!(t.phase, Phase::Closed);
    }

    #[test]
    fn unknown_handoff_only_reads_state_and_cannot_replay_or_admit() {
        let (mut t, mut late) = claim();
        let read = t.expire(t.until).unwrap();
        assert_eq!(
            read,
            json!({"type":"chat:window:get","session_id":"A","request_id":read["request_id"]})
        );
        t.receive(&late);
        assert_eq!(t.phase, Phase::Checking);
        assert!(t.expire(t.until).is_none());
        assert_eq!(t.phase, Phase::Unconfirmed);
        assert!(t.request(Phase::Claiming).is_none() && t.request(Phase::Returning).is_none());
        let fresh = t.request(Phase::Checking).unwrap();
        late["request_id"] = fresh["request_id"].clone();
        late["state"] = "docked".into();
        late["window_id"] = "".into();
        t.receive(&late);
        assert_eq!(t.phase, Phase::Closed);
    }

    #[test]
    fn only_the_exact_original_window_disconnect_releases_the_chat() {
        let (mut t, mut ack) = claim();
        t.receive(&ack);
        ack["request_id"] = "".into();
        ack["reason"] = "disconnected".into();
        ack["state"] = "docked".into();
        for key in [
            "session_id",
            "request_id",
            "window_id",
            "reason",
            "state",
            "ok",
        ] {
            let mut wrong = ack.clone();
            wrong[key] = "other".into();
            t.receive(&wrong);
            assert_eq!(t.phase, Phase::Loading);
        }
        t.receive(&ack);
        assert_eq!(t.phase, Phase::Closed);
    }
}
