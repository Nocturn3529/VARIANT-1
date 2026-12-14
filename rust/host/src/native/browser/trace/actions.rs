use super::{Browser, Cancellation, Grant, Host, Request, Stage, DENIED};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use variant1_runtime::broker::unknown_effect;
use variant1_runtime::browser::{TraceArchive, TraceControl};

const UNKNOWN: &str =
    "The browser trace outcome is unconfirmed. Inspect the session before proceeding.";

struct Revoke<'a> {
    browser: &'a Browser,
    id: String,
    cancel: &'a Cancellation,
    waiting: bool,
    retain: bool,
}

impl Drop for Revoke<'_> {
    fn drop(&mut self) {
        if self.waiting {
            self.cancel.set_waiting_for_user(false);
        }
        if !self.retain {
            let mut host = self.browser.inside.lock().unwrap();
            if host.trace.as_ref().is_some_and(|t| t.id == self.id) {
                host.trace = None;
            }
        }
    }
}

fn title(raw: Option<&Value>) -> Result<String> {
    Ok(raw
        .map_or(Some("Browser trace"), Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 200 && !s.chars().any(char::is_control))
        .context("Invalid trace name.")?
        .to_owned())
}

fn options(args: &Value) -> Result<(bool, bool)> {
    if args["options"].is_null() {
        return Ok((true, true));
    }
    let values = args["options"]
        .as_object()
        .context("Invalid tracing options.")?;
    ensure!(
        values.iter().all(
            |(k, v)| matches!(k.as_str(), "snapshots" | "screenshots" | "sources")
                && v.is_boolean()
        ) && values.get("sources").is_none_or(|v| v == false),
        "Only snapshots and screenshots are available. Source capture is disabled."
    );
    Ok((
        args["options"]["screenshots"] != false,
        args["options"]["snapshots"] != false,
    ))
}

impl Request<'_> {
    pub(in crate::native::browser) fn can_trace(&self) -> bool {
        self.browser
            .inside
            .lock()
            .unwrap()
            .trace
            .as_ref()
            .is_some_and(|g| matches!(g.stage, Stage::Armed) && g.permits(self))
    }

    fn authorized<'a>(&self, host: &'a mut Host) -> Result<&'a mut Grant> {
        ensure!(
            self.approved_managed()
                && host.epoch == self.epoch
                && host.viewed == self.call.chat_id
                && !self.cancel.is_cancelled(),
            DENIED
        );
        host.trace
            .as_mut()
            .filter(|g| g.owner == host.owner && g.permits(self))
            .context(DENIED)
    }

    pub(in crate::native::browser) async fn trace_operation(
        &self,
        name: &str,
        target: &str,
        args: &Value,
    ) -> Result<Value> {
        let start = name == "start_trace";
        let _cursor = self.cursor().await?;
        self.check_journal_selection().await?;
        let (id, label, control) = {
            let mut host = self.browser.inside.lock().unwrap();
            let grant = self.authorized(&mut host)?;
            let id = grant.id.clone();
            if start {
                ensure!(matches!(grant.stage, Stage::Armed), DENIED);
                let label = title(args.get("name"))?;
                let (screenshots, snapshots) = options(args)?;
                let control = TraceControl::Start {
                    id: id.clone(),
                    screenshots,
                    snapshots,
                    discard: grant.discard.clone(),
                };
                (id, label, control)
            } else {
                let Stage::Recording { generation, name } = &grant.stage else {
                    bail!(DENIED)
                };
                ensure!(target == id && *generation == self.call.generation, DENIED);
                (id.clone(), name.clone(), TraceControl::Stop { id })
            }
        };
        let mut op = self.reserve(name, args, &id, &[], true).await?;
        if let Some(previous) = op.replay()? {
            return Ok(previous);
        }
        let mut guard = Revoke {
            browser: self.browser,
            id: id.clone(),
            cancel: self.cancel,
            waiting: false,
            retain: false,
        };
        let outcome = async {
            self.check_journal_selection().await?;
            {
                let mut host = self.browser.inside.lock().unwrap();
                let grant = self.authorized(&mut host)?;
                ensure!(grant.id == id, DENIED);
                ensure!(start == matches!(grant.stage, Stage::Armed), DENIED);
            }
            let selection = self.binding.as_ref().context(DENIED)?.selection.clone();
            let result = self
                .browser
                .external
                .runtime
                .trace(
                    &self.call.run_id,
                    control,
                    selection,
                    self.call.owner["scope"].clone(),
                    self.cancel.clone(),
                )
                .await
                .map_err(|_| unknown_effect(UNKNOWN))?;
            self.check_journal_selection()
                .await
                .map_err(|_| unknown_effect(UNKNOWN))?;
            match result {
                None if start => {
                    let mut host = self.browser.inside.lock().unwrap();
                    let grant = self.authorized(&mut host)?;
                    ensure!(
                        grant.id == id && matches!(grant.stage, Stage::Armed),
                        DENIED
                    );
                    grant.advance(
                        Stage::Recording {
                            generation: self.call.generation,
                            name: label.clone(),
                        },
                        self.browser,
                    )?;
                    Ok(self.trace_handle(&id, &label, "recording", op.id(), None))
                }
                Some(archive) if !start => {
                    let share = self.confirm_trace(&id, &archive, &mut guard).await?;
                    if share {
                        self.publish_trace(&mut op, &id, &label, archive)
                            .await
                            .map_err(|_| unknown_effect(UNKNOWN))
                    } else {
                        Ok(self.trace_handle(&id, &label, "discarded", op.id(), None))
                    }
                }
                _ => Err(unknown_effect(UNKNOWN)),
            }
        }
        .await;
        let view = op.settle(outcome).await?;
        guard.retain = start;
        Ok(view)
    }

    async fn confirm_trace(
        &self,
        id: &str,
        archive: &TraceArchive,
        guard: &mut Revoke<'_>,
    ) -> Result<bool> {
        let (tx, rx) = oneshot::channel();
        let mut stop = {
            let runs = self.browser.runs.lock().unwrap();
            let mut host = self.browser.inside.lock().unwrap();
            let grant = self.authorized(&mut host)?;
            ensure!(
                grant.id == id && matches!(grant.stage, Stage::Recording { .. }),
                DENIED
            );
            let active = runs
                .get(&self.call.chat_id)
                .filter(|r| grant.same_run(r))
                .context(DENIED)?;
            grant.advance(
                Stage::Review {
                    size: archive.size(),
                    digest: archive.digest().to_owned(),
                    answer: Some(tx),
                },
                self.browser,
            )?;
            active.cancel.subscribe()
        };
        guard.waiting = true;
        self.cancel.set_waiting_for_user(true);
        let share = tokio::select! {
            biased;
            _=self.cancel.cancelled()=>false,
            _=stop.wait_for(|value|*value)=>false,
            result=rx=>result.unwrap_or(false),
        };
        self.cancel.set_waiting_for_user(false);
        guard.waiting = false;
        self.check_journal_selection().await?;
        Ok(share)
    }

    pub(super) fn trace_handle(
        &self,
        id: &str,
        name: &str,
        state: &str,
        operation: &str,
        blob: Option<Value>,
    ) -> Value {
        let mut meta = json!({
            "session_id":self.session_id(),"name":name,"state":state,
            "operation_id":operation,"owner_chat_id":self.call.chat_id
        });
        if let Some(blob) = blob {
            let inner = &blob["$variant1_handle"];
            meta["artifact_ref"] = inner["id"].clone();
            meta["bytes"] = inner["metadata"]["bytes"].clone();
            meta["artifact"] = blob;
        }
        let methods = if state == "recording" {
            json!([{"name":"stop","description":"Stop once and wait for the owner to decide whether to share the ZIP. Check the returned state before using artifact.","params":[],"returns":"object"}])
        } else {
            json!([])
        };
        self.handle("trace", id, meta, &methods)
    }
}
