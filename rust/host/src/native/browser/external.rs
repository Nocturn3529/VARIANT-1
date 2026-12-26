use super::{field, preferences, secret, Browser, Cancellation, Request};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use variant1_runtime::broker::unknown_effect;
use variant1_runtime::browser::BrowserRuntime;

#[derive(Clone)]
pub(in crate::native) struct External {
    pub(in crate::native) runtime: BrowserRuntime,
    changed: Arc<tokio::sync::Mutex<()>>,
    approved: Arc<Mutex<HashMap<String, Binding>>>,
    activity: Arc<Mutex<HashMap<String, Activity>>>,
}

struct Activity {
    binding: Binding,
    scope: Value,
}

#[derive(Clone)]
pub(super) struct Binding {
    pub(super) selection: Value,
    pub(super) nonce: String,
    pub(super) managed_epoch: Option<u64>,
    revision: i64,
    scope: Value,
}

pub(super) fn owner_scope(
    store: &variant1_host::sessions::SessionStore,
    chat: &str,
) -> Result<Value> {
    let (head, project, _) = store.project_workspace_at_head(chat)?;
    Ok(
        json!({"chat_id":head.session_id,"conversation_id":head.conversation_id,
        "branch_id":head.branch_id,"workspace_revision":project["project_revision"]}),
    )
}

impl Binding {
    pub(super) fn permits(&self, scope: &Value) -> bool {
        [
            "chat_id",
            "conversation_id",
            "branch_id",
            "workspace_revision",
        ]
        .iter()
        .all(|key| self.scope[*key] == scope[*key])
    }
}

impl External {
    pub(in crate::native) fn idle_keys(&self) -> Vec<&'static str> {
        self.with_idle_keys(|names| Ok(names.to_vec()))
            .unwrap_or_default()
    }

    pub(in crate::native) fn with_idle_keys<T>(
        &self,
        read: impl FnOnce(&[&'static str]) -> Result<T>,
    ) -> Result<T> {
        let _guard = self.changed.try_lock().context(preferences::STALE)?;
        let busy: Vec<_> = self
            .approved
            .lock()
            .ok()
            .context(preferences::STALE)?
            .values()
            .filter(|b| b.selection["mode"] == "cloud")
            .map(|b| field(&b.selection, "cloud_provider").to_owned())
            .collect();
        self.runtime.with_idle_cloud_providers(|idle| {
            let choices: Vec<_> = idle
                .iter()
                .copied()
                .filter(|p| !busy.iter().any(|b| b == p))
                .collect();
            read(&choices)
        })
    }

    pub(super) fn new(runtime: BrowserRuntime) -> Self {
        Self {
            runtime,
            changed: Arc::default(),
            approved: Arc::default(),
            activity: Arc::default(),
        }
    }

    pub(super) fn approved(&self, chat: &str, stored: &Value) -> Option<Binding> {
        self.approved
            .lock()
            .unwrap()
            .get(chat)
            .filter(|binding| {
                stored["selection_source"] == "chat"
                    && stored["revision"] == binding.revision
                    && stored["selection"] == binding.selection
            })
            .cloned()
    }

    async fn retire(&self, chat: &str) -> Result<()> {
        self.approved.lock().unwrap().remove(chat);
        self.runtime.release(chat).await
    }

    pub(in crate::native) async fn release(&self, chat: &str) -> Result<()> {
        let _guard = self.changed.lock().await;
        self.retire(chat).await
    }

    pub(in crate::native) async fn release_epoch(&self, epoch: u64) {
        let _guard = self.changed.lock().await;
        let chats: Vec<_> = self
            .approved
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, binding)| binding.managed_epoch == Some(epoch))
            .map(|(chat, _)| chat.clone())
            .collect();
        for chat in chats {
            if self.retire(&chat).await.is_err() {
                eprintln!("[op] level=warn source=browser event=release_unconfirmed");
            }
        }
    }

    pub(in crate::native) async fn finish(&self, chat: &str, run: &str) {
        let active = self.activity.lock().unwrap().remove(run);
        if let Some(Activity { binding, scope }) = active {
            if scope["chat_id"] != chat
                || !self
                    .approved
                    .lock()
                    .unwrap()
                    .get(chat)
                    .is_some_and(|current| current.nonce == binding.nonce)
            {
                return;
            }
            let command = json!({"owner_chat_id":chat,"run_id":run,"action":"cleanup_run"});
            if !self
                .runtime
                .execute_scoped(command, binding.selection, scope, Cancellation::default())
                .await
                .is_ok_and(|v| v["ok"] == true)
            {
                eprintln!("[op] level=warn source=browser event=cleanup_unconfirmed");
            }
        }
    }
}

impl Browser {
    pub(super) async fn binding(&self, chat: &str) -> Result<(Value, Option<Binding>)> {
        let _guard = self.external.changed.lock().await;
        self.binding_locked(chat).await
    }

    async fn binding_locked(&self, chat: &str) -> Result<(Value, Option<Binding>)> {
        let prefs = self.preferences.clone();
        let id = chat.to_owned();
        let sessions = self.sessions.clone();
        let approved = self.external.approved.lock().unwrap().contains_key(chat);
        let (mut info, scope) = tokio::task::spawn_blocking(move || -> Result<_> {
            let info = prefs.stored(&id)?;
            let scope = if approved {
                Some(owner_scope(&sessions, &id)?)
            } else {
                None
            };
            Ok((info, scope))
        })
        .await??;
        let binding = self.external.approved(chat, &info).filter(|entry| {
            entry.managed_epoch == self.managed_epoch()
                && scope.as_ref().is_some_and(|s| entry.permits(s))
        });
        if approved && binding.is_none() {
            {
                let mut host = self.inside.lock().unwrap();
                host.revoke_trace(chat, None);
                host.observations.forget_chat(chat);
                if host.viewed == chat {
                    host.capture = None;
                }
            }
            self.external.retire(chat).await?;
        }
        info["selection"] = preferences::public(&info["selection"]);
        if binding.is_some() {
            info["approved_for_process"] = true.into();
        }
        Ok((info, binding))
    }

    pub(super) async fn revoke_managed(
        &self,
        chat: &str,
        epoch: u64,
        revision: i64,
        selection: &Value,
    ) -> Result<Value> {
        let _guard = self.external.changed.lock().await;
        let (_, binding) = self.binding_locked(chat).await?;
        ensure!(
            binding.is_some_and(|grant| grant.managed_epoch == Some(epoch)
                && grant.revision == revision
                && grant.selection == *selection),
            preferences::STALE
        );
        {
            let mut host = self.inside.lock().unwrap();
            ensure!(
                host.epoch == epoch && host.managed_only && host.viewed == chat,
                preferences::STALE
            );
            host.revoke_trace(chat, None);
            host.observations.forget_chat(chat);
        }
        self.external.retire(chat).await?;
        Ok(
            json!({"ok":true,"selection":selection,"revision":revision,"approved_for_process":false}),
        )
    }

    pub(super) async fn change(
        &self,
        chat: &str,
        selection: Value,
        revision: i64,
        confirmed: bool,
        managed_epoch: Option<u64>,
        review_scope: Option<String>,
    ) -> Result<Value> {
        let _guard = self.external.changed.lock().await;
        ensure!(managed_epoch == self.managed_epoch(), preferences::STALE);
        let prefs = self.preferences.clone();
        let id = chat.to_owned();
        let runtime = self.external.runtime.clone();
        let sessions = self.sessions.clone();
        let (prefs, chosen, scope) = tokio::task::spawn_blocking(move || -> Result<_> {
            ensure!(
                prefs.stored(&id)?["revision"] == revision,
                preferences::STALE
            );
            let selection = preferences::normalize(&selection)?;
            if managed_epoch.is_some() {
                ensure!(runtime.headless_available(), preferences::UNSUPPORTED);
            }
            if selection["mode"] != "embedded" {
                ensure!(confirmed && !id.is_empty(), preferences::UNSUPPORTED);
                let catalog = runtime.available_catalog_for(&id, &selection);
                ensure!(
                    catalog["modes"]
                        .as_array()
                        .is_some_and(|m| m.contains(&selection["mode"])),
                    preferences::UNSUPPORTED
                );
                if matches!(field(&selection, "mode"), "managed" | "personal")
                    && selection.get("executable_path").is_none()
                {
                    let engine = if selection["headed"] == false {
                        "headless_available"
                    } else {
                        "headed_available"
                    };
                    ensure!(catalog[engine] == true, preferences::UNSUPPORTED);
                }
                if selection["record_sessions"] == true {
                    ensure!(
                        catalog["fields"].as_array().is_some_and(|fields| fields
                            .iter()
                            .any(|f| f["key"] == "record_sessions")),
                        preferences::UNSUPPORTED
                    );
                }
            }
            let scope = if selection["mode"] == "embedded" {
                Value::Null
            } else {
                owner_scope(&sessions, &id)?
            };
            if let Some(expected) = review_scope {
                ensure!(
                    super::settings::digest(&scope)? == expected,
                    preferences::STALE
                );
                if selection["mode"] == "personal" {
                    ensure!(
                        runtime.personal_copies(&id, &scope)?.contains(&selection),
                        preferences::UNSUPPORTED
                    );
                }
            }
            Ok((prefs, selection, scope))
        })
        .await??;
        let next = if chosen["mode"] == "embedded" {
            None
        } else {
            Some(Binding {
                selection: chosen.clone(),
                scope,
                nonce: secret()?,
                managed_epoch,
                revision: revision.checked_add(1).context(preferences::STALE)?,
            })
        };
        if !chat.is_empty() {
            {
                let mut host = self.inside.lock().unwrap();
                ensure!(
                    managed_epoch == host.managed_only.then_some(host.epoch),
                    preferences::STALE
                );
                host.revoke_trace(chat, None);
                host.observations.forget_chat(chat);
            }
            self.external.retire(chat).await?;
        }
        ensure!(managed_epoch == self.managed_epoch(), preferences::STALE);
        let id = chat.to_owned();
        let mut reply =
            tokio::task::spawn_blocking(move || prefs.select(&id, &chosen, revision)).await??;
        if let Some(binding) = next {
            self.external
                .approved
                .lock()
                .unwrap()
                .insert(chat.to_owned(), binding);
            reply["approved_for_process"] = true.into();
        }
        Ok(reply)
    }
}

impl Request<'_> {
    pub(super) async fn dispatch_external(
        &self,
        mut command: Value,
        grant: &Binding,
        modifying: bool,
    ) -> Result<Value> {
        let chat = &self.call.chat_id;
        let run = &self.call.run_id;
        let external = &self.browser.external;
        let input = super::elements::is_input(&command);
        let current = self.browser.binding(chat).await?.1;
        ensure!(
            current.is_some_and(|entry| entry.nonce == grant.nonce),
            preferences::STALE
        );
        {
            let active = self.browser.runs.lock().unwrap();
            let turn = active
                .get(chat)
                .filter(|r| r.id == *run && !r.finalizing && !r.ticket.is_empty())
                .context("Browser requires an active turn")?;
            let mut host = self.browser.inside.lock().unwrap();
            ensure!(
                host.epoch == self.epoch
                    && turn.owner == host.owner
                    && !*turn.cancel.borrow()
                    && !self.cancel.is_cancelled(),
                "Browser owner changed"
            );
            if command["action"] == "set_viewport" {
                ensure!(
                    self.approved_managed(),
                    "Resizing requires an approved managed browser."
                );
                if let Some(review) = host.capture.as_mut() {
                    review.forget_tab(chat, field(&command, "tab_id"));
                }
            }
            if input {
                host.observations.authorize(
                    chat,
                    &command,
                    self.element_handle()["revision"].as_u64(),
                )?;
            }
        }
        command["owner_chat_id"] = json!(chat);
        command["run_id"] = json!(run);
        if field(&command, "action") != "tabs" {
            external.activity.lock().unwrap().insert(
                run.clone(),
                Activity {
                    binding: grant.clone(),
                    scope: self.call.owner["scope"].clone(),
                },
            );
        }
        let action = field(&command, "action").to_owned();
        let reply = external
            .runtime
            .execute_tool(
                command,
                grant.selection.clone(),
                self.call.owner["scope"].clone(),
                self.cancel.clone(),
            )
            .await;
        let current =
            self.browser.inside.lock().unwrap().epoch == self.epoch && !self.cancel.is_cancelled();
        if current {
            if let Ok(reply) = reply {
                let value = reply.result;
                if input {
                    if let Some(reason) = super::elements::refusal(&action, &value) {
                        anyhow::bail!(reason);
                    }
                }
                if value["ok"] == true {
                    if !reply.downloads.is_empty() {
                        let mut files = self.downloads.lock().unwrap();
                        if !files.is_empty()
                            || !self.approved_managed()
                            || !matches!(
                                action.as_str(),
                                "new_page" | "navigate" | "click" | "keys"
                            )
                        {
                            return Err(unknown_effect(
                                "Browser download scope changed. Do not retry the action.",
                            ));
                        }
                        *files = reply.downloads;
                    }
                    return Ok(value);
                }
            }
        }
        if modifying {
            Err(unknown_effect(
                "External browser action unconfirmed. Check the tab before continuing.",
            ))
        } else {
            anyhow::bail!("Could not confirm the external browser result. Check the session.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stale_branch_revokes_only_its_own_browser_approval() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = variant1_host::sessions::SessionStore::open(root.path())?;
        let first = store.active()?.session_id;
        let second = store.create("other", "request")?.session_id;
        let artifacts =
            variant1_runtime::artifacts::ArtifactStore::open(root.path().join("artifacts"))?;
        let browser = Browser::new(
            Default::default(),
            store.clone(),
            Arc::new(artifacts),
            root.path(),
            root.path(),
            false,
            None,
        )?;
        let selection = preferences::normalize(
            &json!({"mode":"managed","headed":false,"record_sessions":false}),
        )?;
        for chat in [&first, &second] {
            browser.preferences.select(chat, &selection, 0)?;
            let grant = Binding {
                selection: selection.clone(),
                nonce: secret()?,
                managed_epoch: None,
                revision: 1,
                scope: owner_scope(&store, chat)?,
            };
            browser
                .external
                .approved
                .lock()
                .unwrap()
                .insert(chat.clone(), grant);
        }
        let (_, grant) = browser.binding(&first).await?;
        let grant = grant.unwrap();
        assert!(!grant.permits(&owner_scope(&store, &second)?));
        let before = store.head(&first)?;
        store.append(&before, &[json!({"role":"user","text":"normal progress"})])?;
        assert!(browser.binding(&first).await?.1.is_some());
        browser
            .external
            .approved
            .lock()
            .unwrap()
            .get_mut(&first)
            .unwrap()
            .scope["branch_id"] = "old".into();
        let (info, current) = browser.binding(&first).await?;
        assert!(current.is_none());
        assert_ne!(info["approved_for_process"], true);
        assert!(!browser
            .external
            .approved
            .lock()
            .unwrap()
            .contains_key(&first));
        assert!(browser.binding(&second).await?.1.is_some());
        store.set_project_snapshot(&second, root.path().to_str())?;
        assert!(browser.binding(&second).await?.1.is_none());
        Ok(())
    }
}
