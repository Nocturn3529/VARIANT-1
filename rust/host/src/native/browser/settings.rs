use super::{
    external, field, managed_only, manual, pages, preferences, secret, send, Browser, Pending,
};
use crate::native::{Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::spawn_blocking;

const OWNER: &str = "browser_owner_required";
const INVALID: &str = "invalid_request";
const BUSY: &str = "session_busy";
const NO_WAIT: &str = "no_pending_operation";

pub(super) fn digest(value: &Value) -> Result<String> {
    let fields = value
        .as_object()
        .context(INVALID)?
        .iter()
        .collect::<std::collections::BTreeMap<_, _>>();
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&fields)?)
    ))
}

fn editable(selection: &Value) -> Value {
    let mut safe = preferences::public(selection);
    for key in [
        "command_timeout_s",
        "click_timeout_s",
        "navigation_timeout_s",
    ] {
        if let Some(seconds) = selection[key].as_u64().filter(|v| (1..=300).contains(v)) {
            safe[key] = seconds.into();
        }
    }
    if matches!(
        field(selection, "dialog_policy"),
        "auto_accept" | "auto_dismiss"
    ) {
        safe["dialog_policy"] = selection["dialog_policy"].clone();
    }
    if matches!(
        field(selection, "cloud_provider"),
        "browserbase" | "browser-use" | "firecrawl"
    ) {
        safe["cloud_provider"] = selection["cloud_provider"].clone();
    }
    safe["custom_executable"] = selection.get("executable_path").is_some().into();
    safe
}

fn failure(error: &anyhow::Error) -> Value {
    let (code, message) = match error.to_string().as_str() {
        OWNER => (
            OWNER,
            "Open this chat in the main window to manage its browser.",
        ),
        BUSY => (
            BUSY,
            "Wait for this turn to finish before changing browser settings.",
        ),
        preferences::UNSUPPORTED => (
            preferences::UNSUPPORTED,
            "Choose an available browser and confirm this chat's selection.",
        ),
        preferences::STALE => (
            preferences::STALE,
            "Browser settings changed. Refresh and try again.",
        ),
        NO_WAIT => (
            preferences::STALE,
            "No matching browser operation is waiting. Refresh the chat.",
        ),
        INVALID => (
            INVALID,
            "Check the browser request and refresh the settings.",
        ),
        _ => (
            "browser_request_failed",
            "Could not confirm the browser settings. Refresh before trying again.",
        ),
    };
    json!({"code":code,"message":message})
}

impl Browser {
    pub(super) async fn effective(&self, chat: &str) -> Result<Value> {
        Ok(self.binding(chat).await?.0)
    }

    pub(super) async fn selected(&self, chat: &str) -> Result<bool> {
        let (info, binding) = self.binding(chat).await?;
        Ok(
            (info["selection"]["mode"] == "embedded" && self.managed_epoch().is_none())
                || binding.is_some(),
        )
    }

    async fn inventory(&self, chat: &str) -> Result<bool> {
        let id = secret()?;
        let (tx, rx) = oneshot::channel();
        let epoch = {
            let mut host = self.inside.lock().unwrap();
            ensure!(!host.managed_only, OWNER);
            let Some(out) = host.out.as_ref().filter(|v| !v.is_closed()) else {
                return Ok(false);
            };
            ensure!(host.pending.len() < 64, BUSY);
            out.try_send(json!({"type":"browser:host:command","id":id,"command":{
                "action":"tabs","owner_chat_id":chat,"run_id":""}}))
                .map_err(|_| anyhow::anyhow!(BUSY))?;
            host.pending.insert(id.clone(), tx);
            host.epoch
        };
        let _pending = Pending {
            browser: self.clone(),
            id,
        };
        let result = tokio::time::timeout(Duration::from_secs(4), rx).await??;
        ensure!(
            self.inside.lock().unwrap().epoch == epoch && result["ok"] == true,
            "unconfirmed browser"
        );
        Ok(!pages::inventory_rows(chat, &result)?.is_empty())
    }

    async fn state(&self, chat: &str) -> Result<Value> {
        let (mut info, binding) = self.binding(chat).await?;
        if self.waiting(chat, &mut info) {
            return Ok(info);
        }
        if let Some(grant) = binding {
            let state = self.external.runtime.state(chat, &grant.selection).await?;
            ensure!(info == self.effective(chat).await?, preferences::STALE);
            for key in ["state", "message", "actions", "browser_session_id"] {
                if let Some(value) = state.get(key) {
                    info[key] = value.clone();
                }
            }
            return Ok(info);
        }
        let (state, message) = if self.managed_epoch().is_some() {
            (
                "selection_required",
                "Choose and confirm a managed browser for this chat.",
            )
        } else if info["selection"]["mode"] != "embedded" {
            ("selection_required","This chat uses an external browser. Confirm a selection or choose the built-in browser.")
        } else {
            let result = self.inventory(chat).await;
            ensure!(info == self.effective(chat).await?, preferences::STALE);
            match result {
                Ok(true) => {
                    info["browser_session_id"] = json!(format!("builtin:{chat}"));
                    ("ready", "")
                }
                Ok(false) => ("idle", "No browser tab is open for this chat."),
                Err(_) => (
                    "connection_failed",
                    "The desktop did not confirm the browser inventory. Refresh to check again.",
                ),
            }
        };
        info["state"] = json!(state);
        info["message"] = json!(message);
        info["actions"] = if state == "selection_required" {
            json!(["select_profile"])
        } else {
            json!([])
        };
        Ok(info)
    }
}

impl Native {
    async fn browser_update(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
        chat: &str,
    ) -> Result<Value> {
        let kind = field(msg, "type");
        ensure!(
            !field(msg, "request_id").trim().is_empty() && field(msg, "request_id").len() <= 512,
            INVALID
        );
        let global = kind == "browser:settings:get"
            || (kind == "browser:selection:set" && msg["scope"] == "default");
        ensure!(!global || (peer.pinned.is_none() && chat.is_empty()), OWNER);
        if !global {
            ensure!(
                !chat.is_empty() && chat == peer.viewed && self.interactive_chat(chat).await,
                OWNER
            );
        }
        let prefs = self.browser.preferences.clone();
        let id = chat.to_owned();
        let runtime = self.browser.external.runtime.clone();
        let managed = self.browser.managed_epoch().is_some();
        match kind {
            "browser:settings:get" => {
                let scoped = field(msg, "profile_chat_id").to_owned();
                if msg.get("profile_chat_id").is_some() {
                    ensure!(
                        !managed
                            && !scoped.is_empty()
                            && scoped == peer.viewed
                            && self.interactive_chat(&scoped).await
                            && manual::owned(&self.browser.inside.lock().unwrap(), peer),
                        OWNER
                    );
                }
                let sessions = self.browser.sessions.clone();
                spawn_blocking(move || -> Result<_> {
                    if managed {
                        return Ok(json!({"default":prefs.effective("")?,"browsers":[],
                            "catalog":managed_only::catalog(&runtime)}));
                    }
                    let mut result = json!({"default":prefs.effective("")?,"browsers":[]});
                    if !scoped.is_empty() {
                        let scope = external::owner_scope(&sessions, &scoped)?;
                        let stored = prefs.stored(&scoped)?;
                        let copies = runtime.personal_copies(&scoped, &scope);
                        result["options"] = json!({"version":1,"chat_id":scoped,
                            "scope":digest(&scope)?,"revision":stored["revision"],
                            "saved":editable(&stored["selection"]),
                            "copies_verified":copies.is_ok(),"copies":copies.unwrap_or_default()});
                    }
                    let mut catalog =
                        runtime.available_catalog_for(&scoped, &result["options"]["copies"][0]);
                    catalog["external_confirmation_required"] = true.into();
                    if catalog["modes"]
                        .as_array()
                        .is_some_and(|modes| modes.iter().any(|m| m == "managed"))
                    {
                        catalog["managed_trace_review"] = 1.into();
                        catalog["trace_requires_share"] = true.into();
                    }
                    result["catalog"] = catalog;
                    Ok(result)
                })
                .await?
            }
            "browser:recordings:get" => {
                spawn_blocking(move || -> Result<_> {
                    Ok(json!({"items":runtime.recordings(&id)?}))
                })
                .await?
            }
            "browser:selection:set" | "browser:selection:revoke" => {
                ensure!(peer.pinned.is_none(), OWNER);
                let epoch = self.browser.selection_scope(peer)?;
                ensure!(
                    epoch.is_none() || managed_only::selection(msg, chat, kind),
                    INVALID
                );
                ensure!(global || msg["scope"] == "chat", INVALID);
                let revision = msg["expected_revision"]
                    .as_i64()
                    .filter(|r| *r >= 0)
                    .context(INVALID)?;
                let selection = msg["selection"].clone();
                if kind == "browser:selection:revoke" {
                    let epoch = epoch.context(OWNER)?;
                    let _guard = Admission::reserve(self, chat, peer, "")
                        .map_err(|_| anyhow::anyhow!(BUSY))?;
                    return self
                        .browser
                        .revoke_managed(chat, epoch, revision, &selection)
                        .await;
                }
                let trace = msg
                    .get("allow_next_trace")
                    .map_or(Some(false), Value::as_bool)
                    .context(INVALID)?;
                let review = msg
                    .get("review_scope")
                    .map(|value| -> Result<_> {
                        ensure!(
                            !global
                                && !trace
                                && epoch.is_none()
                                && msg["confirmed"] == true
                                && selection["mode"] != "embedded"
                                && manual::owned(&self.browser.inside.lock().unwrap(), peer),
                            OWNER
                        );
                        if let Some(operation) = msg.get("operation_id") {
                            ensure!(
                                self.browser.current(
                                    peer,
                                    chat,
                                    operation.as_str().context(INVALID)?
                                ),
                                NO_WAIT
                            );
                        } else {
                            ensure!(!self.browser.choosing(peer, chat), BUSY);
                        }
                        Ok((
                            value.as_str().context(INVALID)?.to_owned(),
                            digest(&selection)?,
                        ))
                    })
                    .transpose()?;
                ensure!(
                    !trace || (!global && self.browser.trace_owner(peer, msg)),
                    OWNER
                );
                let admission = if global || self.browser.choosing(peer, chat) {
                    None
                } else {
                    Some(
                        Admission::reserve(self, chat, peer, "")
                            .map_err(|_| anyhow::anyhow!(BUSY))?,
                    )
                };
                let _guard = admission;
                let workspace = if trace {
                    ensure!(_guard.is_some(), BUSY);
                    Some(self.workspace(chat).await?)
                } else {
                    None
                };
                let mut result = self
                    .browser
                    .change(
                        &id,
                        selection,
                        revision,
                        msg["confirmed"] == true,
                        epoch,
                        review.as_ref().map(|r| r.0.clone()),
                    )
                    .await?;
                if let Some((_, hash)) = review {
                    result["reviewed_sha256"] = hash.into();
                }
                if let Some(workspace) = workspace {
                    if let Ok(grant) = self.browser.arm_trace(peer, workspace).await {
                        result["trace"] = grant;
                    }
                }
                Ok(result)
            }
            "browser:resolve" => {
                ensure!(peer.pinned.is_none(), OWNER);
                let retry = match field(msg, "action") {
                    "cancel" => false,
                    "retry" => true,
                    _ => anyhow::bail!(INVALID),
                };
                let operation = field(msg, "operation_id");
                ensure!(self.browser.current(peer, chat, operation), NO_WAIT);
                if retry {
                    ensure!(self.browser.selected(chat).await?, preferences::UNSUPPORTED);
                }
                ensure!(self.browser.resolve(peer, chat, operation, retry), NO_WAIT);
                Ok(json!({"ok":true}))
            }
            _ => anyhow::bail!(INVALID),
        }
    }

    pub(in crate::native) async fn browser_settings(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
    ) -> Result<()> {
        let kind = field(msg, "type");
        let chat = field(msg, "chat_id");
        let mut reply = json!({"type":match kind{
            "browser:settings:get"=>"browser:settings","browser:recordings:get"=>"browser:recordings",
            "browser:selection:set"=>"browser:selection:result","browser:resolve"=>"browser:resolve:result",
            "browser:selection:revoke"=>"browser:selection:revoked",
            _=>"browser:state"
        },"request_id":field(msg,"request_id")});
        if kind != "browser:settings:get" {
            reply["chat_id"] = json!(chat)
        }
        if matches!(kind, "browser:selection:set" | "browser:selection:revoke") {
            reply["scope"] = json!(field(msg, "scope"));
            reply["ok"] = json!(false)
        }
        if kind == "browser:resolve" {
            reply["operation_id"] = json!(field(msg, "operation_id"));
            reply["ok"] = json!(false)
        }
        if kind == "browser:state:get"
            && !chat.is_empty()
            && peer.viewed == chat
            && !field(msg, "request_id").trim().is_empty()
            && self.interactive_chat(chat).await
        {
            if let Ok(permit) = self.waiters.clone().try_acquire_owned() {
                let owner = self.clone();
                let out = peer.out.clone();
                let sid = chat.to_owned();
                tokio::spawn(async move {
                    let _permit = permit;
                    let state = tokio::select! {
                        _=out.closed()=>return,
                        result=owner.browser.state(&sid)=>result,
                    };
                    if owner.deletions.blocked(&sid) {
                        return;
                    }
                    populate(&mut reply, state);
                    let _ = send(&out, reply).await;
                });
                return Ok(());
            }
            reply["error"] = failure(&anyhow::anyhow!(BUSY));
        } else {
            let update = self.browser_update(peer, msg, chat).await;
            populate(&mut reply, update);
        }
        send(&peer.out, reply).await
    }
}

fn populate(reply: &mut Value, result: Result<Value>) {
    match result {
        Ok(Value::Object(fields)) => reply.as_object_mut().unwrap().extend(fields),
        Err(error) => reply["error"] = failure(&error),
        _ => reply["error"] = failure(&anyhow::anyhow!(INVALID)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_summary_never_echoes_private_targets_and_review_matches_exact_options() {
        let input = json!({"mode":"cdp","cdp_url":"http://localhost:9222/private","command_timeout_s":19,
            "dialog_policy":"auto_accept","executable_path":"not-public","project_id":"redacted",
            "browser_id":"redacted","cloud_provider":"invalid","click_timeout_s":301});
        assert_eq!(
            editable(&input),
            json!({"mode":"cdp","command_timeout_s":19,
            "dialog_policy":"auto_accept","custom_executable":true})
        );
        let left = json!({"mode":"cdp","cdp_url":"http://localhost:9222"});
        let right = json!({"cdp_url":"http://localhost:9222","mode":"cdp"});
        let different = json!({"mode":"cdp","cdp_url":"http://localhost:9333"});
        assert_eq!(digest(&left).unwrap(), digest(&right).unwrap());
        assert_ne!(digest(&left).unwrap(), digest(&different).unwrap());
        assert_eq!(preferences::public(&left), preferences::public(&different));
    }
}
