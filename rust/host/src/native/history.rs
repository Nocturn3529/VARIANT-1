use super::{field, secret, windows, Native, Peer};
use anyhow::Result;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::timeout;
use variant1_host::sessions::{HistoryCursor, HistoryPage};

pub(super) struct Cursor {
    id: String,
    position: HistoryCursor,
}

pub(super) fn project(page: HistoryPage) -> Result<(Value, Value, Option<Cursor>)> {
    let earlier = match page.earlier {
        Some(position) => Some(Cursor {
            id: secret()?,
            position,
        }),
        None => None,
    };
    let info = json!({"schema":"variant1.history-page.v1","start":page.start,"end":page.end,"total":page.total,
        "has_before":earlier.is_some(),"before":earlier.as_ref().map(|cursor| &cursor.id)});
    Ok((page.session, info, earlier))
}

impl Native {
    pub(super) async fn earlier_messages(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let sid = field(msg, "session_id");
        let request = field(msg, "request_id");
        let before = field(msg, "before");
        let slot = timeout(Duration::from_secs(5), peer.out.reserve()).await??;
        let mut reply = json!({"type":"chat:history:page","ok":false,"error":"history_stale",
           "session_id":sid.chars().take(512).collect::<String>(),
           "request_id":request.chars().take(128).collect::<String>(),
           "before":before.chars().take(48).collect::<String>()});
        if sid != peer.viewed
            || msg["session_id"] != sid
            || msg["before"] != before
            || msg["request_id"] != request
            || !(1..=128).contains(&request.len())
            || !request
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
            || before.len() != 48
            || msg.as_object().is_none_or(|obj| obj.len() != 4)
            || self.deletions.blocked(sid)
        {
            slot.send(reply);
            return Ok(());
        }
        let pos = {
            let listeners = self.listeners.lock().unwrap();
            listeners
                .get(&peer.id)
                .and_then(|l| l.history.as_ref())
                .filter(|c| c.id == before && windows::reads_history(&listeners, sid, &peer.id))
                .map(|c| c.position.clone())
        };
        let Some(position) = pos else {
            slot.send(reply);
            return Ok(());
        };
        let id = sid.to_owned();
        let loaded = self
            .db(move |store| store.session_page(&id, false, Some(&position)))
            .await;
        let mut next = None;
        match loaded {
            Ok(Some(page)) => {
                let (mut session, info, prior) = project(page)?;
                next = prior;
                reply.as_object_mut().unwrap().remove("error");
                reply["ok"] = true.into();
                reply["history_page"] = info;
                reply["messages"] = session["messages"].take();
            }
            Ok(None) => {}
            Err(_) => reply["error"] = "history_unavailable".into(),
        }
        let mut listeners = self.listeners.lock().unwrap();
        if windows::reads_history(&listeners, sid, &peer.id) {
            if let Some(listener) = listeners
                .get_mut(&peer.id)
                .filter(|l| l.history.as_ref().is_some_and(|c| c.id == before))
            {
                listener.history = next;
                slot.send(reply);
                return Ok(());
            }
        }
        slot.send(json!({"type":"chat:history:page","session_id":sid,"request_id":request,"before":before,"ok":false,"error":"history_stale"}));
        Ok(())
    }
}
