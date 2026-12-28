use super::cloud::CloudLease;
use super::connect::{self, milliseconds};
use super::core::{identifier, status, Config, Work};
use super::profiles::Profile;
use super::protocol::{PageFailure, Signal, Wire};
use super::tabs::Tabs;
use super::transport::Driver;
use super::{field, settings};
use crate::bridge::Cancellation;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

#[cfg(test)]
mod recovery;

pub(super) fn validate(command: &Value) -> Result<()> {
    let action = field(command, "action");
    let extra: &[&str] = match action {
        "tabs" | "cleanup_run" | "inspect_tabs" => &[],
        "inspect_tab" | "preview_tab" => {
            ensure!(
                command["document_epoch"].as_u64().is_some_and(|n| n > 0)
                    && !field(command, "origin").is_empty(),
                "Missing reviewed page."
            );
            &["document_epoch", "origin"]
        }
        "new_page" | "navigate" => {
            settings::navigation(field(command, "url"))?;
            &["url"]
        }
        "activate_page" => {
            ensure!(
                command["visible"] == true,
                "Only page activation is supported."
            );
            &["visible"]
        }
        "close_page" => &[],
        "screenshot" => {
            ensure!(
                command
                    .get("document_epoch")
                    .is_none_or(|n| n.as_u64().is_some_and(|v| v > 0)),
                "Invalid capture document."
            );
            &["document_epoch"]
        }
        "mark_page" => {
            ensure!(
                matches!(field(command, "mark"), "handoff" | "deliverable"),
                "Invalid page mark."
            );
            &["mark"]
        }
        "read" => {
            ensure!(
                command
                    .get("max_chars")
                    .is_none_or(|v| v.as_u64().is_some_and(|n| (1..=200000).contains(&n))),
                "Invalid read limit."
            );
            ensure!(
                command
                    .get("max_elements")
                    .is_none_or(|v| v.as_u64().is_some_and(|n| n <= 1000)),
                "Invalid element limit."
            );
            ensure!(
                command.get("include_html").is_none_or(Value::is_boolean),
                "Invalid HTML option."
            );
            &["max_chars", "max_elements", "include_html"]
        }
        "back" | "forward" | "reload" => &["document_epoch"],
        "set_viewport" => {
            super::controls::viewport(command)?;
            &["document_epoch", "mode", "width", "height"]
        }
        "wait" => {
            super::controls::validate_wait(command)?;
            &[
                "selector",
                "backend_ref",
                "condition",
                "state",
                "timeout_ms",
                "document_epoch",
                "expected_url",
            ]
        }
        "select" => {
            ensure!(
                command["values"].is_array() && !field(command, "target").is_empty(),
                "Invalid browser selection."
            );
            super::controls::selection_values(&command["values"])?;
            &["values", "target", "document_epoch"]
        }
        "click" | "hover" => &["target", "document_epoch"],
        "fill" => &["target", "document_epoch", "text"],
        "keys" => &["target", "document_epoch", "keys"],
        _ => bail!("Unsupported browser action."),
    };
    if action == "set_viewport" || super::controls::PAGE_ACTIONS.contains(&action) {
        ensure!(
            command["document_epoch"].as_u64().is_some_and(|n| n > 0),
            "Missing browser document."
        );
    }
    let tab = !matches!(action, "tabs" | "cleanup_run" | "inspect_tabs");
    ensure!(
        action != "new_page" || !field(command, "tab_id").starts_with("popup:"),
        "Reserved browser target."
    );
    ensure!(
        !tab || identifier(field(command, "tab_id")),
        "Missing browser target."
    );
    ensure!(
        command
            .as_object()
            .context("Invalid browser command.")?
            .keys()
            .all(
                |name| matches!(name.as_str(), "owner_chat_id" | "run_id" | "action")
                    || tab && name == "tab_id"
                    || extra.contains(&name.as_str())
            ),
        "Invalid browser command fields."
    );
    Ok(())
}

fn refused(code: &str) -> super::ToolReply {
    json!({"ok":false,"phase":"admission","code":code,"error":"Browser command was not admitted."})
        .into()
}

pub(super) struct Owner {
    pub config: Arc<Config>,
    pub chat: String,
    pub session: String,
    pub selection: Value,
    pub stop: Cancellation,
    pub publish: watch::Sender<Value>,
    pub recv: mpsc::Receiver<Work>,
}

struct Session {
    profile: Profile,
    wire: Wire,
    cloud: Option<CloudLease>,
    owned: bool,
    tabs: Tabs,
}

const OWNER_KEYS: [&str; 6] = [
    "chat_id",
    "conversation_id",
    "branch_id",
    "workspace_id",
    "workspace_revision",
    "worktree_id",
];

fn authorized(pins: &Value, scope: &Value) -> bool {
    OWNER_KEYS.iter().all(|&key| pins[key] == scope[key]) && super::legacy::permits(pins, scope)
}

async fn page_command(tabs: &mut Tabs, wire: &mut Wire, command: &Value) -> Result<Value> {
    let error = match tabs.execute(wire, command).await {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    let failure = error.downcast::<PageFailure>()?;
    tabs.recover_page(wire, command).await?;
    if matches!(failure, PageFailure::Stale)
        || matches!(field(command, "action"), "read" | "screenshot" | "wait")
    {
        return Ok(super::elements::stale());
    }
    Ok(json!({"ok":false,"phase":"action","code":"UNCONFIRMED",
        "error":"Browser action unconfirmed. Observe the tab before continuing."}))
}

impl Session {
    async fn prepare(owner: &Owner, scope: &Value) -> Result<Self> {
        let cfg = &owner.config;
        let (headed, headless, ffmpeg) =
            Driver::availability(&cfg.app, cfg.installed).context("Missing Playwright driver.")?;
        let options = &owner.selection;
        if matches!(field(options, "mode"), "managed" | "personal") {
            ensure!(
                options.get("executable_path").is_some()
                    || (if options["headed"] == false {
                        headless
                    } else {
                        headed
                    }),
                "Missing selected browser executable."
            );
            ensure!(
                options["record_sessions"] != true || ffmpeg,
                "Missing video recorder."
            );
        }
        let mut profile = Profile::acquire(cfg, &owner.chat, &owner.session, options)?;
        ensure!(
            super::legacy::permits(&profile.pins, scope),
            "Profile scope has changed."
        );
        for key in OWNER_KEYS {
            profile.pins[key] = scope[key].clone();
        }
        let driver = Driver::start(cfg, &profile.home, options).await?;
        Ok(Self {
            profile,
            wire: Wire::new(driver, options, cfg.local_only),
            cloud: None,
            owned: false,
            tabs: Tabs::new(owner.chat.clone(), options.clone()),
        })
    }

    async fn open(&mut self, owner: &Owner, cancel: &Cancellation) -> Result<()> {
        let chromium = self.wire.initialize().await?;
        let options = &owner.selection;
        let endpoint = match field(options, "mode") {
            "cdp" => connect::cdp_endpoint(options).await?,
            "cloud" => {
                let lookup = owner
                    .config
                    .lookup
                    .clone()
                    .context("Browser credential unavailable.")?;
                self.cloud
                    .insert(CloudLease::open(&self.profile.data, options, lookup)?)
                    .connect(cancel)
                    .await?
            }
            _ => {
                self.owned = true;
                return connect::launch(
                    &mut self.wire,
                    &chromium,
                    &self.profile,
                    options,
                    owner.config.local_only,
                )
                .await;
            }
        };
        self.owned = connect::attach(&mut self.wire, &chromium, &endpoint, options).await?;
        Ok(())
    }

    async fn close(mut self) -> Result<()> {
        let context = self.wire.context();
        let closing = async {
            if self.owned && !context.is_empty() && self.wire.live() {
                self.wire.call(&context, "close", json!({})).await?;
            } else if !self.owned && self.cloud.is_none() {
                self.tabs.disconnect(&mut self.wire).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let closed = matches!(timeout(Duration::from_secs(12), closing).await, Ok(Ok(())));
        let retired = self.wire.driver.shutdown().await;
        if let Some(cloud) = self.cloud.as_mut() {
            cloud.close().await?;
        }
        retired?;
        ensure!(closed, "Browser close was not confirmed.");
        if self.owned && !context.is_empty() {
            self.profile.complete_recording()?;
        }
        Ok(())
    }
}

impl Owner {
    fn publish(&self, value: &str) {
        self.publish
            .send_replace(status(&self.chat, &self.session, value));
    }

    pub async fn run(mut self) -> bool {
        let Some(first) = self.recv.recv().await else {
            return true;
        };
        if self.stop.is_cancelled() || first.cancel.is_cancelled() || first.result.is_closed() {
            self.publish("connection_failed");
            let _ = first.result.send(Ok(refused("CANCELLED")));
            return true;
        }
        let Ok(mut session) = Session::prepare(&self, &first.scope).await else {
            self.publish("connection_failed");
            let _ = first.result.send(Ok(refused("PROFILE_UNAVAILABLE")));
            return true;
        };
        session.wire.collect_downloads(first.collect);
        let mut next = Some(first);
        let mut opening = true;
        loop {
            let mut work = if let Some(first) = next.take() {
                first
            } else {
                tokio::select! {
                    biased;
                    _=self.stop.cancelled()=>break,
                    _=Signal::expired(session.wire.trace_signal())=>{
                        if !matches!(timeout(Duration::from_secs(5),session.wire.discard_trace()).await,Ok(Ok(()))) {
                            break;
                        }
                        continue;
                    }
                    item=self.recv.recv()=>if let Some(work)=item {work} else {break},
                    event=session.wire.driver.recv()=>{
                        let Ok(msg)=event else{break};
                        if session.wire.event(msg).await.is_err() || !session.wire.live(){break}
                        continue
                    }
                }
            };
            if !authorized(&session.profile.pins, &work.scope) {
                drop(work.permit);
                let _ = work.result.send(Ok(refused("PROFILE_SCOPE_CHANGED")));
                continue;
            }
            let duration =
                Duration::from_millis(milliseconds(&self.selection, "command_timeout_s") + 2000);
            if opening {
                let ready = tokio::select! {
                    biased;
                    _=self.stop.cancelled()=>false,
                    _=work.cancel.cancelled()=>false,
                    _=work.result.closed()=>false,
                    result=timeout(duration, session.open(&self,&work.cancel))=>matches!(result,Ok(Ok(())))
                };
                if !ready {
                    self.publish("connection_failed");
                    let _ = work
                        .result
                        .send(Ok(json!({"ok":false,"code":"CONNECTION_FAILED",
                        "phase":"connection","error":"Browser connection could not be confirmed."})
                        .into()));
                    break;
                }
                self.publish("ready");
                opening = false;
            }
            let key = match field(&work.command, "action") {
                "new_page" | "navigate" | "back" | "forward" | "reload" => "navigation_timeout_s",
                "click" | "fill" | "keys" | "select" | "hover" => "click_timeout_s",
                _ => "command_timeout_s",
            };
            let deadline = Duration::from_millis(
                milliseconds(&self.selection, key)
                    .max(work.command["timeout_ms"].as_u64().unwrap_or_default())
                    + 2000,
            );
            if !session
                .wire
                .permits_trace(&work.command, work.trace.as_ref(), work.collect)
            {
                drop(work.permit);
                let _ = work.result.send(Ok(refused("TRACE_SCOPE_CHANGED")));
                continue;
            }
            session.wire.prepare_downloads(work.collect);
            let active_trace = session.wire.trace_signal();
            let operation = async {
                if let Some(control) = work.trace.take() {
                    let archive = session.wire.trace_action(&work.command, control).await?;
                    return Ok::<_, anyhow::Error>((json!({"ok":true}), archive));
                }
                if work.command["action"] == "cleanup_run" {
                    session.wire.discard_trace().await?;
                }
                let value =
                    page_command(&mut session.tabs, &mut session.wire, &work.command).await?;
                Ok((value, None))
            };
            let reply = tokio::select! {
                biased;
                _=Signal::expired(active_trace)=>None,
                _=self.stop.cancelled()=>None,
                _=work.cancel.cancelled()=>None,
                _=work.result.closed()=>None,
                result=timeout(deadline,operation)=>result.ok().and_then(Result::ok)
            };
            let Some((value, trace)) = reply else {
                self.publish("connection_failed");
                let _ =
                    work.result
                        .send(Ok(json!({"ok":false,"phase":"action","code":"UNCONFIRMED",
                    "error":"Browser command outcome unknown. Inspect the page before continuing."})
                        .into()));
                break;
            };
            self.publish(if session.tabs.login_required() {
                "login_required"
            } else {
                "ready"
            });
            drop(work.permit);
            let downloads = session
                .wire
                .take_downloads(&self.chat, field(&work.command, "tab_id"));
            let _ = work.result.send(Ok(super::ToolReply {
                result: value,
                trace,
                downloads,
            }));
        }
        self.publish("connection_failed");
        session.close().await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::controls::wait_command;

    #[test]
    fn viewport_needs_one_owned_document_and_exact_css_dimensions() -> Result<()> {
        let size = |mut fields: Value| {
            fields["action"] = "set_viewport".into();
            fields["tab_id"] = "owned".into();
            fields["document_epoch"] = 7.into();
            fields
        };
        for (width, height) in [(320, 240), (3840, 2160)] {
            validate(&size(json!({"width":width,"height":height})))?;
        }
        let mut automatic = size(json!({"mode":"auto"}));
        validate(&automatic)?;
        assert_eq!(
            crate::browser::controls::viewport(&automatic)?,
            json!({"mode":"auto","width":1280,"height":800})
        );
        for bad in [json!(0), json!(-1), Value::Null, json!(1.5), json!(true)] {
            automatic["document_epoch"] = bad;
            assert!(validate(&automatic).is_err());
        }
        for bad in [
            json!({}),
            json!({"mode":"auto","height":240}),
            json!({"mode":"auto","width":320}),
            json!({"width":true,"height":240}),
            json!({"width":320,"height":240.0}),
            json!({"width":319,"height":240}),
            json!({"width":3841,"height":240}),
            json!({"width":320,"height":239}),
            json!({"width":320,"height":2161}),
            json!({"width":"800","height":600}),
            json!({"width":800,"height":600,"mode":" auto "}),
            json!({"width":320,"height":240,"url":"about:blank"}),
        ] {
            assert!(validate(&size(bad)).is_err());
        }
        Ok(())
    }

    #[test]
    fn waits_have_unambiguous_conditions_and_do_not_request_navigation() -> Result<()> {
        let site = "http://127.0.0.1:1/start?step=1#top";
        for (args, condition) in [
            (json!({"selector":"#ready"}), "element"),
            (json!({"backend_ref":"b42-12","timeout_ms":0}), "element"),
            (
                json!({"condition":"element","backend_ref":"b42-12","state":"hidden"}),
                "element",
            ),
            (
                json!({"condition":"element","selector":"input","timeout_ms":0}),
                "element",
            ),
            (json!({"timeout_ms":80}), "timeout"),
            (json!({"condition":"timeout","timeout_ms":0}), "timeout"),
            (json!({"condition":"load_state"}), "load_state"),
            (
                json!({"condition":"load_state","state":"networkidle"}),
                "load_state",
            ),
            (
                json!({"condition":"url","url":site,"timeout_ms":20000}),
                "url",
            ),
        ] {
            let mut command = wait_command(&args, 42)?;
            assert_eq!(command["condition"], condition);
            assert_eq!(command["document_epoch"], 42);
            assert!(command.get("url").is_none());
            if condition == "url" {
                assert_eq!(command["expected_url"], site);
            }
            command["tab_id"] = "owned".into();
            validate(&command)?;
            command["url"] = site.into();
            assert!(validate(&command).is_err());
            command.as_object_mut().unwrap().remove("url");
            command["document_epoch"] = 0.into();
            assert!(validate(&command).is_err());
        }
        Ok(())
    }

    #[test]
    fn waits_reject_mixed_fields_and_invalid_urls() {
        for invalid in [
            json!({"condition":"element"}),
            json!({"selector":""}),
            json!({"state":"hidden"}),
            json!({"condition":"load_state","state":"visible"}),
            json!({"condition":"load_state","selector":"button"}),
            json!({"condition":"timeout","selector":"button"}),
            json!({"condition":"timeout","timeout_ms":true}),
            json!({"condition":"timeout","timeout_ms":20001}),
            json!({"condition":null}),
            json!({"condition":"url"}),
            json!({"backend_ref":null}),
            json!({"backend_ref":"b7-0"}),
            json!({"backend_ref":"b7-01"}),
            json!({"backend_ref":"b7-18446744073709551616"}),
            json!({"backend_ref":"b8-1"}),
            json!({"backend_ref":"b7-1","selector":"input"}),
            json!({"backend_ref":"b7-1","condition":"timeout"}),
            json!({"backend_ref":"b7-1","condition":"load_state"}),
            json!({"backend_ref":"b7-1","condition":"url","url":"https://fixture.invalid/"}),
            json!({"url":"https://fixture.invalid/"}),
            json!({"condition":"url","url":"https://fixture.invalid/","state":"load"}),
            json!({"condition":"url","url":"file:///test"}),
            json!({"condition":"url","url":"https://user@fixture.invalid/"}),
            json!({"condition":"url","url":"https://fixture.invalid/a%0bb"}),
            json!({"condition":"url","url":"**/ready"}),
        ] {
            assert!(wait_command(&invalid, 7).is_err());
        }
        let mut command = json!({"action":"wait","condition":"timeout","tab_id":"owned",
            "timeout_ms":20,"document_epoch":7,"expected_url":"https://fixture.invalid/"});
        assert!(validate(&command).is_err());
        command["condition"] = "url".into();
        command["state"] = "load".into();
        assert!(validate(&command).is_err());
    }

    #[test]
    fn html_is_a_boolean_read_option_only() {
        for valid in [true, false] {
            assert!(
                validate(&json!({"action":"read","tab_id":"tab","include_html":valid})).is_ok()
            );
        }
        for invalid in [json!(null), json!("true"), json!(1), json!([])] {
            assert!(
                validate(&json!({"action":"read","tab_id":"tab","include_html":invalid})).is_err()
            );
        }
        for action in ["new_page", "navigate"] {
            assert!(validate(
                &json!({"action":action,"tab_id":"tab","url":"about:blank","include_html":true})
            )
            .is_err());
        }
    }
}
