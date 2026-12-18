use super::super::Config;
use super::{
    ensure, field, files, id, json, page, secret, Context, Instant, Native, Peer, Pending, Result,
    Selection, Value, LIFETIME,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use variant1_runtime::{
    artifacts::files::Directory, execution::ExecutionService, execution_store::new_execution_id,
};

pub(super) struct Permit {
    reviewed: Pending,
    saved: Option<Value>,
}

impl Permit {
    fn saved_id(&self) -> &str {
        self.saved
            .as_ref()
            .and_then(|row| row["session_id"].as_str())
            .unwrap_or("")
    }

    fn preview(&self, c: &Config) -> Value {
        let p = &self.reviewed;
        let selection = &p.approved;
        let title = self
            .saved
            .as_ref()
            .and_then(|row| row["title"].as_str())
            .unwrap_or("");
        json!({"review":{"schema":"variant1.grok-launch.v1","review_id":p.grant,
            "profile_id":selection.profile,"expires_in_ms":LIFETIME.as_millis(),"executable":c.executable,
            "executable_sha256":selection.state.digest,"home":c.home,"cwd":selection.workspace.0,
            "session_id":self.saved_id(),"title":title,"action":if self.saved.is_some(){"resume"}else{"new"}}})
    }
}

impl Native {
    pub(in crate::native) async fn grok_launch(&self, peer: &mut Peer, msg: &Value) -> Value {
        let mut reply = json!({"type":"peers:result","operation":"grok:launch","chat_id":peer.viewed,
            "request_id":field(msg,"request_id"),"ok":false});
        let mut attempted = false;
        match self.grok_launch_request(peer, msg, &mut attempted).await {
            Ok(result) => {
                reply["ok"] = true.into();
                reply["result"] = result;
            }
            Err(_) if attempted => {
                reply["error"] = json!({"code":"grok_launch_unconfirmed","commit_state":"unknown",
                "message":"Open Terminal and refresh the list before requesting another launch."})
            }
            Err(_) => {
                reply["error"] = json!({"code":"grok_launch_unavailable","commit_state":"not_committed",
                "message":"Check the installed adapter and the chat’s working directory, then review again."})
            }
        }
        reply
    }

    async fn grok_launch_request(
        &self,
        peer: &mut Peer,
        msg: &Value,
        attempted: &mut bool,
    ) -> Result<Value> {
        let pending = peer.grok_sessions.launch.take();
        peer.grok_sessions.pending = None;
        let chat = &peer.viewed;
        let request = field(msg, "request_id");
        let fields = msg.as_object().context("invalid request")?;
        ensure!(
            id(request) && msg["request_id"] == request && msg["chat_id"] == *chat,
            "invalid request"
        );
        let config = self.grok.clone().context("unconfigured")?;
        let scope = self.review_scope(chat, &peer.id).context("wrong window")?;
        let reader = config.clone();
        let state = tokio::task::spawn_blocking(move || reader.snapshot()).await??;
        let profile = self
            .grok_profile(chat, request)
            .await
            .context("not published")?;
        ensure!(config.installed(&state, &profile), "adapter required");
        let workspace = self.workspace(chat).await?;
        let cwd = files::text(&workspace.0)?.to_owned();
        let selection = Selection {
            profile,
            chat: chat.clone(),
            scope,
            state,
            workspace,
        };
        ensure!(
            selection.scope.upgrade().is_some() && !*self.stopping.borrow(),
            "expired"
        );
        if msg["review"] == true {
            let (saved, cursor) = if let Some(session) = fields.get("session_id") {
                ensure!(
                    session
                        .as_str()
                        .is_some_and(|key| id(key) && !key.starts_with('-')),
                    "invalid session"
                );
                let shown = peer
                    .grok_sessions
                    .shown
                    .as_ref()
                    .context("list sessions first")?;
                ensure!(
                    fields.len() == 5 && shown.source.matches(&selection),
                    "wrong page"
                );
                let row = shown
                    .rows
                    .iter()
                    .find(|row| row["session_id"] == *session && row["cwd"] == cwd)
                    .context("unknown session")?;
                (Some(row.clone()), shown.cursor.clone())
            } else {
                ensure!(fields.len() == 4, "unexpected field");
                (None, None)
            };
            let grant = Permit {
                saved,
                reviewed: Pending {
                    request: request.to_owned(),
                    grant: secret()?,
                    approved: selection,
                    cursor,
                    until: Instant::now() + LIFETIME,
                },
            };
            let review = grant.preview(&config);
            peer.grok_sessions.launch = Some(grant);
            return Ok(review);
        }
        let permit = pending.context("no review")?;
        let r = &permit.reviewed;
        ensure!(
            fields.len() == 6
                && msg["confirmed"] == true
                && request != r.request
                && msg["review_id"] == r.grant
                && msg["expected_profile_id"] == selection.profile
                && r.approved.matches(&selection)
                && Instant::now() < r.until,
            "stale review"
        );
        if permit.saved.is_some() {
            config.runs.vacant(permit.saved_id())?;
            let probe = json!({"type":"peers:grok:status","chat_id":chat,"request_id":request});
            let current = self
                .peers
                .handle(&probe, None, &[])
                .await
                .context("bridge unavailable")?;
            ensure!(
                current["ok"] == true
                    && current["result"]["profile_id"] == selection.profile
                    && current["result"]["items"]
                        .as_array()
                        .is_some_and(|rows| rows
                            .iter()
                            .all(|row| row["session_id"] != permit.saved_id())),
                "session already attached"
            );
        }
        peer.grok_sessions = Default::default();
        let out = peer.out.clone();
        let stop = self.stopping.clone();
        let runtime = self.tools.execution();
        let request = request.to_string();
        let store = self.store.clone();
        let home = self.home.clone();
        *attempted = true;
        tokio::task::spawn_blocking(move || {
            let cancelled =
                || out.is_closed() || selection.scope.upgrade().is_none() || *stop.borrow();
            let valid = || {
                !cancelled()
                    && crate::native::execution::workspace(&store, &selection.chat, &home)
                        .is_ok_and(|w| w == selection.workspace)
            };
            config.launch(&permit, &request, runtime, stop.clone(), cancelled, valid)
        })
        .await?
    }
}

impl Config {
    fn launch(
        &self,
        permit: &Permit,
        request: &str,
        runtime: Arc<ExecutionService>,
        stop: tokio::sync::watch::Sender<bool>,
        cancel: impl Fn() -> bool,
        valid: impl Fn() -> bool,
    ) -> Result<Value> {
        let selection = &permit.reviewed.approved;
        let chat = &selection.chat;
        let cwd = &selection.workspace.0;
        let _lock = self.lock()?;
        ensure!(
            self.snapshot()? == selection.state
                && valid()
                && Instant::now() < permit.reviewed.until,
            "review expired"
        );
        let binding = format!(
            "grok_binding_{:.24}",
            format!(
                "{:x}",
                Sha256::digest(format!("{chat}\0{request}").as_bytes())
            )
        );
        let root = Directory::open(&self.profile, false)?
            .child("data", true)?
            .child("peers", true)?
            .child("grok", true)?
            .child(&binding, true)?;
        let mut receipt = json!({"binding_id":binding,"owner_chat_id":chat,"request_id":request,
            "requested_session_id":permit.saved_id(),"requested_cwd":"","cwd":cwd,"session_id":permit.saved_id(),"status":"launching","error":""});
        files::publish(&root, "binding.json", &serde_json::to_vec(&receipt)?, false)?;
        let mut client = self.controller(cwd, &selection.state.digest, &cancel)?;
        if let Some(ref row) = permit.saved {
            self.runs.vacant(permit.saved_id())?;
            let cursor = permit.reviewed.cursor.as_deref();
            let (list, _) = page(client.list(cursor)?, cursor)?;
            ensure!(list.contains(row), "saved session changed");
        }
        ensure!(
            self.snapshot()? == selection.state
                && valid()
                && Instant::now() < permit.reviewed.until,
            "changed before launch"
        );
        let response = if permit.saved.is_some() {
            client.request(
                "session/resume",
                json!({"sessionId":permit.saved_id(),"cwd":cwd,"mcpServers":[]}),
            )?
        } else {
            client.request("session/new", json!({"cwd":cwd,"mcpServers":[]}))?
        };
        let session = if permit.saved.is_some() {
            ensure!(
                response
                    .get("sessionId")
                    .is_none_or(|s| s == permit.saved_id()),
                "wrong resumed session"
            );
            permit.saved_id()
        } else {
            response["sessionId"].as_str().context("missing session")?
        };
        ensure!(id(session) && !session.starts_with('-'), "invalid session");
        self.runs.vacant(session)?;
        let leader = client.release();
        let socket = leader.directory.path().join("l.sock");
        let terminal = new_execution_id("term")?;
        receipt["session_id"] = json!(session);
        receipt["peer_id"] = json!(format!("grok:{session}"));
        receipt["terminal_id"] = json!(terminal);
        files::publish(&root, "binding.json", &serde_json::to_vec(&receipt)?, true)?;
        ensure!(
            leader.process.try_wait()?.is_none() && self.snapshot()? == selection.state && valid(),
            "launch changed"
        );
        let mut env = self.environment()?;
        env.insert("TERM".into(), "xterm-256color".to_owned());
        let owner = json!({"kind":"chat","id":chat,"scope":{"chat_id":chat}});
        let args = json!({"profile":"custom","cwd":cwd,"terminal_id":terminal,"argv":[self.executable,
            "--leader","--leader-socket",socket,"--resume",session,"--cwd",cwd]});
        let (record, lease) = runtime.open_isolated_terminal(&owner, &args, env, &cancel)?;
        self.runs.supervise(session.into(), leader, lease, stop)?;
        ensure!(
            record["id"] == terminal && record["state"] == "running",
            "no active terminal"
        );
        receipt["status"] = json!("launched");
        receipt["terminal_pid"] = record["pid"].clone();
        files::publish(&root, "binding.json", &serde_json::to_vec(&receipt)?, true)?;
        Ok(
            json!({"profile_id":selection.profile,"viewer_chat_id":chat,"binding_id":binding,
            "session_id":session,"peer_id":receipt["peer_id"],"terminal_id":terminal,"status":"launched"}),
        )
    }
}
