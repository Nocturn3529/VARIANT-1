use super::field;
use serde_json::{json, Value};

impl super::Admission {
    pub(super) fn notify_appended(&self, mut view: Value) {
        let mut frame = self.event("chat:appended");
        let Some(messages) = view["messages"].as_array() else {
            return;
        };
        let (Some(first), Some(last)) = (messages.first(), messages.last()) else {
            return;
        };
        if last["run_id"] != self.run.id || first["ticket_id"] != self.run.ticket {
            return;
        }
        frame["user"] = first.clone();
        frame["assistant"] = last.clone();
        frame["messages"] = view["messages"].take();
        frame["meta"] = view["meta"].take();
        self.native.notify_view(&self.sid, frame, None);
    }
}

impl super::Native {
    pub(super) fn notify_view(&self, chat: &str, frame: Value, except: Option<&str>) {
        let listeners = self.listeners.lock().unwrap();
        for (id, listener) in listeners.iter() {
            if except != Some(id.as_str())
                && listener.viewed == chat
                && listener.pinned.as_deref().is_none_or(|sid| sid == chat)
                && listener.out.try_send(frame.clone()).is_err()
            {
                eprintln!("[op] level=warn source=run event=turn_observer_unavailable");
            }
        }
    }
}

pub(super) fn terminal(mut frame: Value, receipt: &Value, durable: bool) -> Value {
    frame["durable"] = durable.into();
    if durable {
        frame["type"] = "run:settled".into();
        frame["schema"] = "variant1.run-settled.v1".into();
        frame["settled"] = true.into();
        frame["receipt"] = receipt.clone();
        frame["status"] = receipt["status"].clone();
        frame["terminal_reason"] = receipt["terminal_reason"].clone();
        frame["stop_reason"] = field(receipt, "stop_reason").into();
        frame["cause_class"] = field(receipt, "cause_class").into();
        frame["length_recoveries"] = json!(receipt["length_recoveries"].as_u64().unwrap_or(0));
    } else {
        frame["type"] = "activity".into();
        frame["event"] = "run:settlement_unknown".into();
        frame["status"] = "unknown".into();
        frame["text"] = "The turn ended. Its terminal receipt could not be confirmed.".into();
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_terminal_receipt_without_persistence() {
        let frame = json!({"session_id":"a","run_id":"b","admission_id":"c","ticket_id":"d"});
        let receipt = json!({"status":"ok","settled":true,"terminal_reason":"completed"});
        let ack = terminal(frame.clone(), &receipt, true);
        assert_eq!(ack["type"], "run:settled");
        assert_eq!(ack["receipt"], receipt);
        let unknown = terminal(frame, &receipt, false);
        assert_eq!(unknown["type"], "activity");
        assert_eq!(unknown["event"], "run:settlement_unknown");
        assert_eq!(unknown["status"], "unknown");
        assert_eq!(unknown["admission_id"], "c");
        assert!(unknown.get("receipt").is_none());
    }
}
