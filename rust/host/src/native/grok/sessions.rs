mod launch;

use super::{
    ensure, field, files, json, secret, Context, Instant, Native, Peer, Result, Value, Weak,
    LIFETIME,
};
use std::{collections::HashSet, path::PathBuf};

#[derive(Default)]
pub(in crate::native) struct Inventory {
    pending: Option<Pending>,
    next: Option<Page>,
    shown: Option<Shown>,
    launch: Option<launch::Permit>,
}

struct Shown {
    source: Selection,
    rows: Vec<Value>,
    cursor: Option<String>,
}
struct Pending {
    request: String,
    grant: String,
    approved: Selection,
    cursor: Option<String>,
    until: Instant,
}

struct Page {
    key: String,
    raw: String,
    source: Selection,
}

#[derive(Clone)]
struct Selection {
    profile: String,
    chat: String,
    scope: Weak<()>,
    state: files::Snapshot,
    workspace: (PathBuf, Value),
}

impl Selection {
    fn matches(&self, other: &Self) -> bool {
        self.scope.ptr_eq(&other.scope)
            && self.chat == other.chat
            && self.profile == other.profile
            && self.state == other.state
            && self.workspace == other.workspace
    }
}

fn safe(value: &str, limit: usize) -> bool {
    value.chars().count()<=limit && !value.chars().any(|c|c.is_control()||matches!(c,
        '\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{feff}'))
}

pub(super) fn id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

fn text(value: &Value, max: usize) -> Result<&str> {
    if value.is_null() {
        return Ok("");
    }
    let s = value.as_str().context("invalid label")?;
    ensure!(safe(s, max), "invalid label");
    Ok(s.trim())
}

fn page(raw: Value, current: Option<&str>) -> Result<(Vec<Value>, Option<String>)> {
    let items = raw["sessions"]
        .as_array()
        .filter(|a| a.len() <= 100)
        .context("invalid session list")?;
    let mut seen = HashSet::new();
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let session = item["sessionId"].as_str().context("missing session")?;
        ensure!(id(session) && seen.insert(session), "invalid session");
        let title = text(&item["title"], 512)?;
        let cwd = text(&item["cwd"], 4096)?;
        ensure!(cwd.len() <= 4096, "directory too long");
        let updated = text(&item["updatedAt"], 128)?;
        rows.push(
            json!({"session_id":session,"title":if title.is_empty(){session}else{title},
            "cwd":cwd,"updated_at":updated}),
        );
    }
    let next = match &raw["nextCursor"] {
        Value::Null => None,
        Value::String(s)
            if !s.is_empty() && s.trim() == s && safe(s, 1024) && Some(s.as_str()) != current =>
        {
            Some(s.clone())
        }
        _ => anyhow::bail!("invalid next page"),
    };
    Ok((rows, next))
}

impl Native {
    pub(in crate::native) async fn grok_sessions(&self, peer: &mut Peer, msg: &Value) -> Value {
        let request = field(msg, "request_id");
        let mut reply = json!({"type":"peers:result","operation":"grok:sessions","chat_id":peer.viewed,"request_id":request,"ok":false});
        let mut started = false;
        match self.sessions_query(peer, msg, &mut started).await {
            Ok(value) => {
                reply["ok"] = true.into();
                reply["result"] = value;
            }
            Err(_) if started => {
                reply["error"] = json!({"code":"grok_sessions_unconfirmed","commit_state":"unknown",
                "message":"Could not verify the Grok session list. Review the request again."})
            }
            Err(_) => {
                reply["error"] = json!({"code":"grok_sessions_unavailable","commit_state":"not_committed",
                "message":"Refresh the Grok session review from this chat."})
            }
        };
        reply
    }

    async fn sessions_query(
        &self,
        peer: &mut Peer,
        msg: &Value,
        started: &mut bool,
    ) -> Result<Value> {
        let pending = peer.grok_sessions.pending.take();
        peer.grok_sessions.launch = None;
        peer.grok_sessions.shown = None;
        let request = field(msg, "request_id");
        let fields = msg.as_object().context("invalid request")?;
        let chat = &peer.viewed;
        ensure!(
            id(request) && msg["request_id"] == request && msg["chat_id"] == *chat,
            "invalid request"
        );
        let config = self.grok.clone().context("not configured")?;
        let scope = self.review_scope(chat, &peer.id).context("wrong window")?;
        let reader = config.clone();
        let state = tokio::task::spawn_blocking(move || reader.snapshot()).await??;
        let profile = self
            .grok_profile(chat, request)
            .await
            .context("not available")?;
        let workspace = self.workspace(chat).await?;
        let selected = Selection {
            profile,
            chat: chat.clone(),
            scope,
            state,
            workspace,
        };
        ensure!(
            selected.scope.upgrade().is_some() && !*self.stopping.borrow(),
            "inactive"
        );
        if msg["review"] == true {
            let cursor = if let Some(key) = fields.get("cursor") {
                let next = peer.grok_sessions.next.as_ref().context("no next page")?;
                ensure!(
                    fields.len() == 5 && *key == next.key && next.source.matches(&selected),
                    "wrong cursor"
                );
                Some(next.raw.clone())
            } else {
                ensure!(fields.len() == 4, "unexpected field");
                peer.grok_sessions.next = None;
                None
            };
            let grant = secret()?;
            let result = json!({"review":{"schema":"variant1.grok-sessions.v1","review_id":grant,
                "profile_id":selected.profile,"expires_in_ms":LIFETIME.as_millis(),"executable":config.executable,
                "executable_sha256":selected.state.digest,"home":config.home,"cwd":files::text(&selected.workspace.0)?}});
            peer.grok_sessions.pending = Some(Pending {
                request: request.into(),
                grant,
                approved: selected,
                cursor,
                until: Instant::now() + LIFETIME,
            });
            return Ok(result);
        }
        let prior = pending.context("no review")?;
        ensure!(
            fields.len() == 6
                && msg["confirmed"] == true
                && request != prior.request
                && msg["review_id"] == prior.grant
                && msg["expected_profile_id"] == selected.profile
                && prior.approved.matches(&selected)
                && Instant::now() < prior.until,
            "stale review"
        );
        peer.grok_sessions.next = None;
        let out = peer.out.clone();
        let stop = self.stopping.clone();
        let query = prior.cursor.clone();
        *started = true;
        let (items, cursor) = tokio::task::spawn_blocking(move || {
            let s = prior.approved;
            let result = config.saved_sessions(
                &s.workspace.0,
                &s.state.digest,
                prior.cursor.as_deref(),
                || out.is_closed() || *stop.borrow() || s.scope.upgrade().is_none(),
            )?;
            ensure!(config.snapshot()? == s.state, "Grok changed");
            page(result, prior.cursor.as_deref())
        })
        .await??;
        ensure!(
            self.workspace(chat).await? == selected.workspace
                && self.grok_profile(chat, request).await.as_ref() == Some(&selected.profile)
                && selected.scope.upgrade().is_some(),
            "wrong viewer"
        );
        let key = cursor.as_ref().map(|_| secret()).transpose()?;
        let result =
            json!({"viewer_chat_id":chat,"profile_id":selected.profile,"items":items,"cursor":key});
        peer.grok_sessions.shown = Some(Shown {
            source: selected.clone(),
            rows: items,
            cursor: query,
        });
        if let (Some(raw), Some(key)) = (cursor, key) {
            peer.grok_sessions.next = Some(Page {
                key,
                raw,
                source: selected,
            });
        }
        Ok(result)
    }
}
