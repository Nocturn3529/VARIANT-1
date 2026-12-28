use super::{field, windows, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Weak};
use std::time::Duration;

const STALE: &str = "changes_unavailable";

fn valid(msg: &Value, chat: &str) -> bool {
    let request = field(msg, "request_id");
    let run = field(msg, "run_id");
    msg.as_object().is_some_and(|map| map.len() == 4)
        && msg["type"] == "chat:changes:get"
        && msg["session_id"] == chat
        && !chat.is_empty()
        && msg["run_id"] == run
        && msg["request_id"] == request
        && (1..=128).contains(&request.len())
        && request
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
        && (1..=512).contains(&run.len())
        && !run.chars().any(char::is_control)
}

impl Native {
    async fn changes_report(&self, peer: &Peer, msg: &Value) -> Result<(Weak<()>, Value)> {
        let chat = peer.viewed.clone();
        ensure!(
            !self.trial
                && !peer.out.is_closed()
                && valid(msg, &chat)
                && peer.pinned.as_ref().is_none_or(|id| id == &chat)
                && !self.deletions.blocked(&chat),
            STALE
        );
        let owner = {
            let sockets = self.listeners.lock().ok().context(STALE)?;
            ensure!(windows::inline(&sockets, &chat, &peer.id), STALE);
            Arc::downgrade(&sockets.get(&peer.id).context(STALE)?.review_scope)
        };
        let ledger = self.ledger.clone();
        let tools = self.tools.clone();
        let run = field(msg, "run_id").to_owned();
        let report = self
            .db(move |store| store.turn_changes(&ledger, &tools, &chat, &run))
            .await?;
        Ok((owner, report))
    }

    pub(super) async fn turn_changes(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let slot = tokio::time::timeout(Duration::from_secs(5), peer.out.reserve()).await??;
        let mut reply = json!({"type":"chat:changes","session_id":peer.viewed,
            "request_id":field(msg,"request_id").chars().take(128).collect::<String>(),
            "run_id":field(msg,"run_id").chars().take(512).collect::<String>(),"ok":false});
        let report = self.changes_report(peer, msg).await;
        let open = !self.deletions.blocked(&peer.viewed);
        let sockets = self.listeners.lock().unwrap();
        if let Some((_, mut data)) = report.ok().filter(|(owner, _)| {
            open && owner.strong_count() > 0 && windows::inline(&sockets, &peer.viewed, &peer.id)
        }) {
            reply["ok"] = true.into();
            reply["branch_id"] = data["branch_id"].clone();
            reply["project_revision"] = data["project_revision"].clone();
            reply["truncated"] = data["truncated"].clone();
            reply["items"] = data["items"].take();
        } else {
            reply["error"] = STALE.into();
        }
        slot.send(reply);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_changes_requests_are_scoped_and_never_select_paths_or_actions() {
        let msg =
            json!({"type":"chat:changes:get","session_id":"a","run_id":"r","request_id":"req-1"});
        assert!(valid(&msg, "a"));
        assert!(!valid(&msg, "b"));
        for (key, value) in [
            ("run_id", json!("")),
            ("run_id", json!("r".repeat(513))),
            ("request_id", json!("a/b")),
            ("request_id", json!("x".repeat(129))),
            ("path", json!("/other")),
            ("replay", json!(true)),
        ] {
            let mut bad = msg.clone();
            bad[key] = value;
            assert!(!valid(&bad, "a"));
        }
    }
}
