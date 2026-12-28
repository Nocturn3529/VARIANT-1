use crate::host::{Config, Host, timed_out};
use eframe::egui;
use serde_json::Value;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tungstenite::Message;

mod window;

pub enum Event {
    Online {
        epoch: u64,
        origin: String,
        application_version: Option<String>,
        chat_windows: bool,
        managed_capture: bool,
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        managed_browser_only: bool,
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        managed_browser_revoke: bool,
        web_search_choices: bool,
        searxng_review: bool,
        usage_summary: bool,
        performance_summary: bool,
        context_export: bool,
        service_key_review: bool,
        prewarm_review: bool,
        plugin_review: bool,
        plugin_queue: bool,
        kernel_release_review: bool,
        kernel_recent: bool,
        kernel_cell_review: bool,
        project_notebook: bool,
        turn_changes: bool,
        session_delete_review: bool,
        provider_recovery_edit: bool,
        automation_revision: bool,
        messaging_live: bool,
        exit_activity: bool,
        #[cfg(target_os = "macos")]
        speech_sample: bool,
        #[cfg(target_os = "macos")]
        speech_reply: bool,
        trial_profile: bool,
    },
    Frame(Value),
    Account(crate::accounts::Reply),
    Offline,
    Failed(String),
}

struct Outbound(Value);

impl Drop for Outbound {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        if matches!(
            self.0["type"].as_str(),
            Some(
                "cloud:credential:set"
                    | "cloud:credential:apply"
                    | "cloud:custom-endpoint:apply"
                    | "service-keys:set"
            )
        ) && let Some(Value::String(key)) = self.0.get_mut("key")
        {
            key.zeroize();
        }
        if matches!(
            self.0["type"].as_str(),
            Some(
                "voice:transcribe"
                    | "speech:credential:save"
                    | "speech:sample"
                    | "speech:sample:cancel"
                    | "speech:reply:review"
                    | "speech:reply"
                    | "speech:reply:cancel"
            )
        ) {
            for field in [
                "audio",
                "expected_revision",
                "key",
                "text_sha256",
                "node_id",
            ] {
                if let Some(Value::String(data)) = self.0.get_mut(field) {
                    data.zeroize();
                }
            }
        }
        if self.0["type"] == "messaging:setup:save" {
            for field in ["value", "expected_setup_guard"] {
                if let Some(Value::String(s)) = self.0.get_mut(field) {
                    s.zeroize();
                }
            }
        }
        if self.0["type"] == "external-context:request" {
            for key in ["query", "after", "path", "approved_path"] {
                if let Some(Value::String(value)) = self.0.get_mut(key) {
                    value.zeroize();
                }
            }
        }
        if self.0["type"] == "chat"
            && let Some(items) = self.0.get_mut("attachments").and_then(Value::as_array_mut)
        {
            for item in items {
                for key in ["text", "data"] {
                    if let Some(Value::String(body)) = item.get_mut(key) {
                        body.zeroize();
                    }
                }
            }
        }
        if self.0["type"] == "terminal:write"
            && let Some(Value::String(input)) = self.0.get_mut("data")
        {
            input.zeroize();
        }
        if let Some(Value::String(token)) = self.0.pointer_mut("/review/review_id") {
            token.zeroize();
        }
        for key in [
            "before",
            "cursor",
            "recovery_proof",
            "review_id",
            "expected_review_id",
            "expected_controller_id",
            "permission_id",
            "expected_pairing_guard",
            "proof",
        ] {
            if let Some(Value::String(token)) = self.0.get_mut(key) {
                token.zeroize();
            }
        }
        if let Some(values) = self
            .0
            .get_mut("credential_values")
            .and_then(Value::as_object_mut)
        {
            for item in values.values_mut() {
                if let Value::String(secret) = item {
                    secret.zeroize();
                }
            }
        }
    }
}

pub struct Link {
    pub events: Receiver<Event>,
    open: Option<SyncSender<window::Open>>,
    out: SyncSender<(u64, Outbound)>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

fn application_version(hello: &Value) -> Option<String> {
    let version = hello["version"].as_str()?;
    (version.len() <= 128
        && version.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && version
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c)))
    .then(|| version.to_owned())
}

fn trial_profile(hello: &Value) -> bool {
    hello["type"] == "hello" && hello["ready"] == true && hello["trial_profile"] == true
}

fn managed_capture_supported(hello: &Value) -> bool {
    if cfg!(any(target_os = "windows", target_os = "linux")) {
        return main_offer(hello, "managed_browser_only")
            && hello["managed_browser_preview"] == true;
    }
    cfg!(target_os = "macos")
        && hello["view_role"] == "main"
        && hello["managed_tab_capture"] == true
}

fn main_offer(hello: &Value, capability: &str) -> bool {
    hello["type"] == "hello"
        && hello["ready"] == true
        && hello["view_role"] == "main"
        && hello[capability] == true
}

fn offers_context_export(hello: &Value) -> bool {
    main_offer(hello, "context_export") && hello["context_export_owner"] == true
}

fn offers_search_settings(hello: &Value) -> bool {
    main_offer(hello, "web_search_choices")
}

#[cfg(any(test, target_os = "macos"))]
fn offers_reply(hello: &Value) -> bool {
    regular_offer(hello, "speech_reply") && hello["speech_sample"] == true
}

fn offers_prewarm(hello: &Value) -> bool {
    regular_offer(hello, "prewarm_review")
}

fn regular_offer(hello: &Value, capability: &str) -> bool {
    main_offer(hello, capability)
        && hello["host_runtime"] == "rust"
        && hello["service_runtime"] == "native"
        && hello["trial_profile"] == false
}

fn offers_project_notebook(hello: &Value) -> bool {
    hello["type"] == "hello"
        && hello["ready"] == true
        && hello["view_role"] == "main"
        && hello["host_runtime"] == "rust"
        && hello["service_runtime"] == "native"
        && hello["trial_profile"] == false
        && hello["project_search_version"].as_u64() == Some(1)
        && hello["project_notes_version"].as_u64() == Some(1)
}

fn offers_turn_changes(hello: &Value, role: &str) -> bool {
    hello["type"] == "hello"
        && hello["ready"] == true
        && hello["view_role"] == role
        && hello["host_runtime"] == "rust"
        && hello["service_runtime"] == "native"
        && hello["trial_profile"] == false
        && hello["turn_changes_version"].as_u64() == Some(1)
}

fn incoming(frame: Value) -> Option<Event> {
    if crate::accounts::intercept(&frame) {
        return crate::accounts::parse(frame, Instant::now()).map(Event::Account);
    }
    desktop_frame(frame).map(Event::Frame)
}

fn policy_fields(item: &Value, review: bool) -> bool {
    item.as_object()
        .is_some_and(|obj| obj.len() == 4 + usize::from(review))
        && item["adapter"].is_string()
        && item["field"].is_string()
        && item["previous"].is_boolean()
        && item["value"].is_boolean()
        && (!review
            || item["guard"]
                .as_str()
                .is_some_and(|v| crate::local_models::hex(v, 64)))
}

fn setup_fields(item: &Value, review: bool) -> bool {
    item.as_object()
        .is_some_and(|obj| obj.len() == 3 + usize::from(review))
        && matches!(item["adapter"].as_str(), Some("telegram" | "discord"))
        && matches!(
            item["operation"].as_str(),
            Some("access" | "set_token" | "clear_token")
        )
        && item["configured"].is_boolean()
        && (!review
            || item["guard"]
                .as_str()
                .is_some_and(|v| crate::local_models::hex(v, 64)))
}

fn desktop_frame(mut frame: Value) -> Option<Value> {
    match frame["type"].as_str()? {
        "speech:sampled" | "speech:reply:reviewed" | "speech:reply:result"
            if !cfg!(target_os = "macos") =>
        {
            return None;
        }
        "messaging:live:result" => {
            return crate::messaging::live::project(frame);
        }
        "messaging:gateway" | "messaging:error" => {
            frame.as_object_mut()?.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "type"
                        | "client_request_id"
                        | "config_error"
                        | "enabled"
                        | "adapters"
                        | "pairing"
                        | "pairing_guard"
                        | "pairing_guard_required"
                        | "pairing_deny_supported"
                        | "policy_review"
                        | "policy_saved"
                        | "setup_review"
                        | "setup_saved"
                )
            });
            if frame["config_error"] != "" {
                frame["config_error"] = true.into();
            }
            let policy = frame.get("client_request_id").is_some()
                && frame["policy_review"]["schema"] == "variant1.messaging-policy.v1";
            if let Some(review) = frame.get_mut("policy_review")
                && (!policy
                    || !review.as_object().is_some_and(|obj| obj.len() == 4)
                    || review["activation"] != "separate"
                    || !review["remaining_ms"].is_u64()
                    || !review["changes"]
                        .as_array()
                        .is_some_and(|items| items.iter().all(|item| policy_fields(item, true))))
            {
                *review = Value::Null;
            }
            if let Some(saved) = frame.get_mut("policy_saved")
                && !policy_fields(saved, false)
            {
                *saved = Value::Null;
            }
            let setup = frame.get("client_request_id").is_some()
                && (frame["setup_review"]["schema"] == "variant1.messaging-setup.v1"
                    || frame.get("setup_saved").is_some());
            if let Some(review) = frame.get_mut("setup_review")
                && (!setup
                    || !review.as_object().is_some_and(|o| o.len() == 4)
                    || review["activation"] != "separate"
                    || !review["remaining_ms"].is_u64()
                    || !review["changes"]
                        .as_array()
                        .is_some_and(|items| items.iter().all(|i| setup_fields(i, true))))
            {
                *review = Value::Null;
            }
            if let Some(saved) = frame.get_mut("setup_saved")
                && !setup_fields(saved, false)
            {
                *saved = Value::Null;
            }
            if let Some(rows) = frame["adapters"].as_array_mut() {
                for row in rows {
                    let schema = setup
                        .then(|| crate::messaging::schema::project(row))
                        .flatten();
                    let telegram = schema.is_some() && row["id"] == "telegram";
                    if let Some(fields) = row.as_object_mut() {
                        fields.retain(|key, _| {
                            matches!(
                                key.as_str(),
                                "id" | "connected"
                                    | "config"
                                    | "configured"
                                    | "credential_required"
                                    | "credential_configured"
                                    | "extension"
                                    | "running"
                            )
                        });
                    }
                    if let Some(schema) = schema {
                        row["setup_schema"] = schema;
                    }
                    if let Some(config) = row.get_mut("config").and_then(Value::as_object_mut) {
                        config.retain(|key, v| {
                            (key == "poll_timeout" && telegram && v.is_i64())
                                || (key == "prefix" && (policy || setup))
                                || matches!(
                                    key.as_str(),
                                    "enabled"
                                        | "allow_all"
                                        | "mention_only"
                                        | "allowed_users"
                                        | "allowed_conversations"
                                )
                        });
                    }
                }
            }
            if let Some(pairs) = frame.get_mut("pairing").and_then(Value::as_object_mut) {
                pairs.retain(|key, _| matches!(key.as_str(), "pending" | "approved"));
                for row in pairs
                    .values_mut()
                    .filter_map(Value::as_array_mut)
                    .flatten()
                    .filter_map(Value::as_object_mut)
                {
                    row.retain(|key, _| {
                        matches!(
                            key.as_str(),
                            "platform" | "user_id" | "user_name" | "conversation_id" | "request_id"
                        )
                    });
                }
            }
        }
        "transcript" => {
            if !cfg!(target_os = "macos") {
                return None;
            }
            frame.as_object_mut()?.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "type" | "session_id" | "request_id" | "text" | "error" | "cancelled"
                )
            });
        }
        "thinking" => {
            crate::deck::ReasoningSource::parse(&frame["summary_source"])?;
            frame.as_object_mut()?.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "type"
                        | "session_id"
                        | "chat_id"
                        | "run_id"
                        | "admission_id"
                        | "ticket_id"
                        | "segment"
                        | "summary_id"
                        | "summary_revision"
                        | "summary_page"
                        | "summary_source"
                        | "status"
                        | "text"
                )
            });
        }
        "service-keys:result"
            if frame.get("key").is_some()
                || frame.get("items").is_some_and(|items| {
                    items.as_array().is_none_or(|items| {
                        items.len() > 11
                            || items.iter().any(|v| {
                                v.as_object().is_none_or(|obj| {
                                    obj.keys().any(|k| {
                                        !matches!(
                                            k.as_str(),
                                            "service"
                                                | "provider"
                                                | "destination"
                                                | "stored"
                                                | "active"
                                        )
                                    })
                                })
                            })
                    })
                }) =>
        {
            return None;
        }
        "tools" if frame.get("request_id").is_none() && frame.get("web_search").is_some() => {
            return Some(serde_json::json!({"type":"tools","web_search":true}));
        }
        "tools" => {
            if frame["request_id"].as_str()?.is_empty() || frame["chat_id"].as_str()?.is_empty() {
                return None;
            }
            frame.as_object_mut()?.retain(|key, _| {
                matches!(key.as_str(), "type" | "request_id" | "chat_id" | "catalog")
            });
        }
        "speak" | "speech:accepted" | "speech:rejected" | "engine" | "config"
            if !cfg!(target_os = "macos") =>
        {
            return None;
        }
        "speech:accepted" | "speech:rejected" => {
            frame
                .as_object_mut()?
                .retain(|k, _| matches!(k.as_str(), "type" | "request_id"));
        }
        "engine" | "config" => {
            if !frame["voice"]["tts"].is_object() {
                return None;
            }
            let mut tts = frame["voice"]["tts"].take();
            tts.as_object_mut()?.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "available" | "provider" | "enabled" | "config_key"
                )
            });
            frame
                .as_object_mut()?
                .retain(|k, _| matches!(k.as_str(), "type" | "request_id"));
            frame["voice"] = serde_json::json!({"tts":tts});
        }
        "model:request_manifest" => {
            return crate::deck::provider_recovery::failed_request(&frame);
        }
        "tool:activity" => return None,
        "activity" if crate::deck::settlement_unknown(&frame) => {
            frame.get("ticket_id")?;
            frame.as_object_mut()?.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "type"
                        | "event"
                        | "status"
                        | "session_id"
                        | "run_id"
                        | "admission_id"
                        | "ticket_id"
                )
            });
        }
        "activity" if !matches!(frame["event"].as_str(), Some("tool:start" | "tool:result")) => {
            return None;
        }
        _ => {}
    }
    Some(frame)
}

impl Link {
    #[cfg(test)]
    pub(crate) fn disconnected() -> Self {
        Self {
            open: None,
            events: mpsc::channel().1,
            out: mpsc::sync_channel(1).0,
            stop: Arc::new(AtomicBool::new(true)),
            worker: None,
        }
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn interrupt(&self) {
        self.stop.store(true, Ordering::Release);
    }
    pub fn launch(config: Config, ctx: egui::Context) -> Self {
        Self::launch_after(None, config, ctx)
    }

    pub fn retry(
        slot: &mut Option<Self>,
        failure: &mut Option<String>,
        config: Config,
        ctx: egui::Context,
    ) {
        if failure.take().is_some() {
            *slot = Some(Self::launch_after(slot.take(), config, ctx));
        }
    }

    fn launch_after(previous: Option<Self>, config: Config, ctx: egui::Context) -> Self {
        let (tx, events) = mpsc::sync_channel(128);
        let (open, requests) = mpsc::sync_channel::<window::Open>(4);
        let (out, commands) = mpsc::sync_channel::<(u64, Outbound)>(32);
        let stop = Arc::new(AtomicBool::new(false));
        let quitting = stop.clone();
        let worker = thread::spawn(move || {
            // Retire the old channels and join its host drain here, never in the
            // Retry click handler. The profile lock outlives Host::drop.
            drop(previous);
            if quitting.load(Ordering::Acquire) {
                return;
            }
            let notify = |event| {
                if tx.send(event).is_err() {
                    return false;
                }
                ctx.request_repaint();
                true
            };
            let mut host = match Host::launch(&config, &quitting) {
                Ok(host) => host,
                Err(reason) => {
                    notify(Event::Failed(reason));
                    return;
                }
            };
            #[cfg(feature = "smoke")]
            let mut accounts = crate::smoke::accounts::Fixture::load();
            let mut misses = 0;
            while !quitting.load(Ordering::Acquire) {
                if !host.running() {
                    notify(Event::Failed(
                        "The local host exited. Reopen it to continue.".into(),
                    ));
                    break;
                }
                let Some((mut socket, greeting)) = host.connect(None) else {
                    misses += 1;
                    if misses > 8 {
                        notify(Event::Failed(
                            "Could not confirm the local connection.".into(),
                        ));
                        break;
                    }
                    thread::sleep(Duration::from_millis(300));
                    continue;
                };
                // A replacement transport must not reuse the previous generation.
                static NEXT_EPOCH: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(1);
                let epoch = NEXT_EPOCH.fetch_add(1, Ordering::Relaxed);
                let mut authenticated = false;
                let mut chat_windows = false;
                let connected_at = Instant::now();
                'connected: while !quitting.load(Ordering::Acquire) {
                    if !host.running()
                        || (!authenticated && connected_at.elapsed() > Duration::from_secs(5))
                    {
                        break;
                    }
                    if let Ok(request) = requests.try_recv()
                        && authenticated
                        && chat_windows
                        && request.epoch == epoch
                    {
                        request.connect(&host);
                    }
                    for (generation, value) in commands.try_iter().take(16) {
                        if generation != epoch || !authenticated {
                            continue;
                        }
                        #[cfg(feature = "smoke")]
                        if let Some(frame) = accounts.reply(&value.0) {
                            let event = incoming(frame).expect("Synthetic account reply");
                            if !notify(event) {
                                return;
                            }
                            continue;
                        }
                        if socket
                            .send(Message::Text(value.0.to_string().into()))
                            .is_err()
                        {
                            break 'connected;
                        }
                    }
                    match socket.read() {
                        Ok(Message::Text(text)) => {
                            let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                                break;
                            };
                            if !authenticated {
                                if !greeting.accepts(&frame) {
                                    break;
                                }
                                authenticated = true;
                                misses = 0;
                                let origin =
                                    frame["submission_origin"].as_str().unwrap_or_default();
                                chat_windows = window::supports(&frame);
                                if !notify(Event::Online {
                                    epoch,
                                    origin: origin.to_owned(),
                                    application_version: application_version(&frame),
                                    chat_windows,
                                    managed_capture: managed_capture_supported(&frame),
                                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                                    managed_browser_only: main_offer(
                                        &frame,
                                        "managed_browser_only",
                                    ),
                                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                                    managed_browser_revoke: main_offer(
                                        &frame,
                                        "managed_browser_revoke",
                                    ),
                                    trial_profile: trial_profile(&frame),
                                    prewarm_review: offers_prewarm(&frame),
                                    #[cfg(target_os = "macos")]
                                    speech_reply: offers_reply(&frame),
                                    #[cfg(target_os = "macos")]
                                    speech_sample: regular_offer(&frame, "speech_sample"),
                                    kernel_release_review: regular_offer(
                                        &frame,
                                        "kernel_release_review",
                                    ),
                                    kernel_recent: regular_offer(&frame, "kernel_recent"),
                                    kernel_cell_review: regular_offer(&frame, "kernel_cell_review"),
                                    project_notebook: offers_project_notebook(&frame),
                                    turn_changes: offers_turn_changes(&frame, "main"),
                                    session_delete_review: regular_offer(
                                        &frame,
                                        "session_delete_review",
                                    ),
                                    provider_recovery_edit: regular_offer(
                                        &frame,
                                        "provider_recovery_edit",
                                    ),
                                    automation_revision: regular_offer(
                                        &frame,
                                        "automation_revision",
                                    ),
                                    exit_activity: main_offer(&frame, "exit_activity"),
                                    messaging_live: regular_offer(&frame, "messaging_live"),
                                    plugin_review: regular_offer(&frame, "plugin_review"),
                                    plugin_queue: regular_offer(&frame, "plugin_queue"),
                                    service_key_review: main_offer(&frame, "service_key_review"),
                                    searxng_review: regular_offer(&frame, "searxng_review"),
                                    usage_summary: main_offer(&frame, "usage_summary"),
                                    performance_summary: main_offer(&frame, "performance_summary"),
                                    context_export: offers_context_export(&frame),
                                    web_search_choices: offers_search_settings(&frame),
                                }) {
                                    return;
                                }
                            } else if let Some(event) = incoming(frame)
                                && !notify(event)
                            {
                                return;
                            }
                        }
                        Ok(Message::Binary(_)) if !authenticated => break,
                        Ok(Message::Close(_)) => break,
                        Ok(_) => {}
                        Err(ref e) if timed_out(e) => {}
                        Err(_) => break,
                    }
                }
                let _ = socket.close(None);
                if quitting.load(Ordering::Acquire) || !notify(Event::Offline) {
                    break;
                }
                if !authenticated {
                    misses += 1;
                    if misses > 5 {
                        notify(Event::Failed("The host did not accept this window.".into()));
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(250));
            }
        });
        Self {
            open: Some(open),
            events,
            out,
            stop,
            worker: Some(worker),
        }
    }

    pub(crate) fn send_history(link: Option<&Self>, deck: &mut crate::deck::Deck, value: Value) {
        let receipt = serde_json::json!({"type":value["type"], "session_id":value["session_id"], "request_id":value["request_id"]});
        if !Self::send(link, deck.epoch, value) {
            deck.failed_send(&receipt);
        }
    }

    pub fn send(link: Option<&Self>, epoch: u64, value: Value) -> bool {
        let outbound = Outbound(value);
        epoch > 0 && link.is_some_and(|link| link.out.try_send((epoch, outbound)).is_ok())
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.events = mpsc::channel().1;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn retry_retires_the_previous_receiver_without_waiting_for_its_profile_lock() {
        let root = tempfile::tempdir().unwrap();
        let config = Config::fixture(root.path());
        let lock = std::fs::File::create(root.path().join("desktop.lock")).unwrap();
        lock.try_lock().unwrap();
        let (release, drain) = mpsc::channel();
        let (events, old_rx) = mpsc::channel();
        events
            .send(Event::Failed("old authentication failure".into()))
            .unwrap();
        let old = Link {
            open: None,
            stop: Arc::new(AtomicBool::new(false)),
            out: mpsc::sync_channel(1).0,
            events: old_rx,
            worker: Some(thread::spawn(move || {
                drain.recv_timeout(Duration::from_secs(10)).unwrap();
                drop(lock);
            })),
        };
        let (ready, replacement) = mpsc::channel();
        let ui = thread::spawn(move || {
            let mut failure = Some("The host did not accept this window.".into());
            let mut slot = Some(old);
            let ctx = egui::Context::default();
            Link::retry(&mut slot, &mut failure, config.clone(), ctx.clone());
            let stop = slot.as_ref().unwrap().stop.clone();
            Link::retry(&mut slot, &mut failure, config, ctx);
            assert!(Arc::ptr_eq(&stop, &slot.as_ref().unwrap().stop));
            ready.send(slot.unwrap()).unwrap();
        });
        let next = replacement.recv_timeout(Duration::from_secs(3)).unwrap();
        ui.join().unwrap();
        assert!(next.events.try_recv().is_err());
        release.send(()).unwrap();
        // Only a new launch which successfully acquired desktop.lock can
        // reach this pre-spawn metadata check. No executable is provided.
        let event = next.events.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(event, Event::Failed(s) if s == "Missing application metadata"));
        assert!(events.send(Event::Offline).is_err());
    }

    #[test]
    fn application_version_is_the_full_package_string_or_unavailable() {
        for text in ["0.1.1", "0.1.1-preview.4", "0.1.1-preview.5.cp277.1+mac"] {
            assert_eq!(
                application_version(&json!({"version":text})).as_deref(),
                Some(text)
            );
        }
        for value in [
            Value::Null,
            json!(1),
            json!(""),
            json!("1\nnext"),
            json!("1 /tmp"),
            json!("1\u{202e}x"),
            json!("https://example.invalid"),
            json!("1".repeat(129)),
        ] {
            assert!(application_version(&json!({"version":value})).is_none());
        }
    }

    #[test]
    fn provider_recovery_only_forwards_the_failed_chat_request_identity() {
        let raw = json!({"type":"model:request_manifest","schema":"variant1.model-request-manifest.v1",
        "manifest_id":format!("mreq_{}","a".repeat(32)),"outcome":"failed",
        "run":{"source":"chat","session_id":"here","run_id":"1".repeat(48),"secret":"not forwarded"},
        "messages":["private"],"route":{"provider":"private"}});
        let projected = desktop_frame(raw.clone()).unwrap();
        assert_eq!(
            projected,
            json!({"type":"model:request_manifest","manifest_id":raw["manifest_id"],
            "session_id":"here","run_id":raw["run"]["run_id"]})
        );
        for (pointer, invalid) in [
            ("/schema", ""),
            ("/manifest_id", "mreq_ABC"),
            ("/outcome", "ok"),
            ("/run/source", "compaction"),
            ("/run/session_id", ""),
            ("/run/run_id", "bad"),
        ] {
            let mut frame = raw.clone();
            *frame.pointer_mut(pointer).unwrap() = json!(invalid);
            assert!(desktop_frame(frame).is_none());
        }
    }
    #[test]
    fn prewarm_needs_a_regular_native_main_window() {
        let hello = json!({"type":"hello","ready":true,"view_role":"main","prewarm_review":true,
            "trial_profile":false,"host_runtime":"rust","service_runtime":"native"});
        assert!(offers_prewarm(&hello));
        for (k, v) in [
            ("ready", json!(false)),
            ("view_role", json!("detached_chat")),
            ("trial_profile", json!(true)),
            ("host_runtime", json!("python")),
            ("service_runtime", json!("adapter")),
            ("prewarm_review", json!(1)),
        ] {
            let mut bad = hello.clone();
            bad[k] = v;
            assert!(!offers_prewarm(&bad));
            bad.as_object_mut().unwrap().remove(k);
            assert!(!offers_prewarm(&bad));
        }
    }

    #[test]
    fn service_key_inventory_is_native_main_only() {
        let hello =
            json!({"type":"hello","ready":true,"view_role":"main","service_key_review":true});
        assert!(main_offer(&hello, "service_key_review"));
        for (field, bad) in [
            ("view_role", json!("detached_chat")),
            ("ready", json!(false)),
            ("service_key_review", json!(1)),
            ("type", json!("config")),
        ] {
            let mut stale = hello.clone();
            stale[field] = bad;
            assert!(!main_offer(&stale, "service_key_review"));
        }
        assert!(!offers_search_settings(&hello));
        let rows = json!({"type":"service-keys:result","items":[]});
        assert_eq!(desktop_frame(rows.clone()), Some(rows));
        assert!(
            desktop_frame(json!({"type":"service-keys:result","items":[{"secret":"fixture"}]}))
                .is_none()
        );
    }

    #[test]
    fn export_requires_a_marked_native_main_including_trial() {
        let mut hello = json!({"type":"hello","ready":true,"view_role":"main"});
        let offered = offers_context_export;
        for trial in [false, true] {
            hello["trial_profile"] = trial.into();
            hello["context_export"] = json!(true);
            hello["context_export_owner"] = json!(true);
            assert!(offered(&hello));
            for name in ["context_export", "context_export_owner"] {
                let mut earlier = hello.clone();
                earlier.as_object_mut().unwrap().remove(name);
                assert!(!offered(&earlier));
                for flag in [Value::Null, json!(false), json!(1), json!("true")] {
                    earlier[name] = flag;
                    assert!(!offered(&earlier));
                }
            }
            for (k, v) in [
                ("view_role", json!("detached_chat")),
                ("ready", json!(false)),
            ] {
                let mut other = hello.clone();
                other[k] = v;
                assert!(!offered(&other));
            }
        }
    }

    #[test]
    fn performance_needs_its_own_main_capability() {
        let mut hello =
            json!({"type":"hello","view_role":"main","ready":true,"usage_summary":true});
        let offered = |frame: &Value| main_offer(frame, "performance_summary");
        assert!(!offered(&hello));
        hello["performance_summary"] = true.into();
        assert!(offered(&hello));
        hello["trial_profile"] = true.into();
        assert!(offered(&hello));
        let frame = json!({"type":"performance:summary"});
        assert_eq!(desktop_frame(frame.clone()), Some(frame));
        hello["view_role"] = "detached_chat".into();
        assert!(!offered(&hello));
    }

    #[test]
    fn usage_is_scoped_to_an_advertised_native_main_including_trials() {
        let mut hello =
            json!({"type":"hello","view_role":"main","ready":true,"usage_summary":true});
        let supports = |h: &Value| main_offer(h, "usage_summary");
        assert!(supports(&hello));
        hello["trial_profile"] = json!(true);
        assert!(supports(&hello));
        for (field, value) in [
            ("usage_summary", json!(1)),
            ("view_role", json!("detached_chat")),
            ("ready", json!(false)),
        ] {
            let mut bad = hello.clone();
            bad[field] = value;
            assert!(!supports(&bad));
        }
        let msg = json!({"type":"model:usage:summary"});
        assert_eq!(desktop_frame(msg.clone()), Some(msg.clone()));
    }

    #[test]
    fn reply_reviews_require_both_regular_host_offers_and_a_native_mac_player() {
        let hello = json!({"type":"hello","ready":true,"view_role":"main","host_runtime":"rust",
            "service_runtime":"native","trial_profile":false,"speech_sample":true,"speech_reply":true});
        assert!(offers_reply(&hello));
        for frame in ["speech:reply:reviewed", "speech:reply:result"] {
            assert_eq!(
                desktop_frame(json!({"type":frame})).is_some(),
                cfg!(target_os = "macos")
            );
        }
        for (k, v) in [
            ("speech_sample", json!(false)),
            ("speech_reply", Value::Null),
            ("speech_reply", json!("true")),
            ("trial_profile", json!(true)),
            ("view_role", json!("detached_chat")),
            ("host_runtime", json!("python")),
            ("service_runtime", json!("adapter")),
        ] {
            let mut bad = hello.clone();
            bad[k] = v;
            assert!(!offers_reply(&bad));
        }
    }

    #[test]
    fn sample_events_are_native_and_only_available_with_a_mac_player() {
        let hello = json!({"type":"hello","ready":true,"view_role":"main","host_runtime":"rust",
                "service_runtime":"native","trial_profile":false,"speech_sample":true});
        let msg = json!({"type":"speech:sampled","status":"ready"});
        assert_eq!(desktop_frame(msg).is_some(), cfg!(target_os = "macos"));
        assert!(regular_offer(&hello, "speech_sample"));
        for (field, value) in [
            ("speech_sample", json!(1)),
            ("trial_profile", json!(true)),
            ("view_role", json!("detached_chat")),
        ] {
            let mut altered = hello.clone();
            altered[field] = value;
            assert!(!regular_offer(&altered, "speech_sample"));
        }
    }

    #[test]
    fn messaging_live_only_admits_native_frames_and_matching_regular_capability() {
        let hello = json!({"type":"hello","ready":true,"view_role":"main","host_runtime":"rust","service_runtime":"native",
            "trial_profile":false,"messaging_live":true});
        let id = uuid::Uuid::new_v4().to_string();
        let mut status = json!({"type":"messaging:live:result","client_request_id":id,"adapter":"discord","operation":"review",
            "status":"unavailable","action":"","connection_id":"","review_id":"","bot_id":""});
        assert!(regular_offer(&hello, "messaging_live"));
        for (key, change) in [
            ("trial_profile", json!(true)),
            ("view_role", json!("detached_chat")),
            ("messaging_live", json!(1)),
        ] {
            let mut altered = hello.clone();
            altered[key] = change;
            assert!(!regular_offer(&altered, "messaging_live"));
        }
        assert_eq!(desktop_frame(status.clone()), Some(status.clone()));
        status["extra"] = json!("unrequested");
        assert_eq!(
            desktop_frame(status.clone()),
            Some(json!({"type":"messaging:live:result","client_request_id":id}))
        );
        status["client_request_id"] = "not a request".into();
        assert!(desktop_frame(status).is_none());
    }

    #[test]
    fn automation_revision_is_offered_only_by_regular_native_main() {
        let hello = json!({"type":"hello","ready":true,"view_role":"main","host_runtime":"rust",
            "service_runtime":"native","trial_profile":false,"automation_revision":true});
        let enabled = |v: &Value| regular_offer(v, "automation_revision");
        assert!(enabled(&hello));
        for (field, value) in [
            ("automation_revision", json!(1)),
            ("automation_revision", Value::Null),
            ("view_role", json!("detached_chat")),
            ("trial_profile", json!(true)),
            ("service_runtime", json!("adapter")),
        ] {
            let mut v = hello.clone();
            v[field] = value;
            assert!(!enabled(&v));
        }
    }

    #[test]
    fn provider_recovery_edit_offer_requires_a_regular_native_main() {
        let hello = json!({"type":"hello","ready":true,"view_role":"main","host_runtime":"rust",
            "service_runtime":"native","trial_profile":false,"provider_recovery_edit":true});
        let enabled = |v: &Value| regular_offer(v, "provider_recovery_edit");
        assert!(enabled(&hello));
        for (field, value) in [
            ("provider_recovery_edit", json!(1)),
            ("provider_recovery_edit", Value::Null),
            ("view_role", json!("detached_chat")),
            ("trial_profile", json!(true)),
            ("service_runtime", json!("adapter")),
        ] {
            let mut v = hello.clone();
            v[field] = value;
            assert!(!enabled(&v));
        }
    }

    #[test]
    fn delete_review_requires_the_native_regular_main_and_literal_offer() {
        let good = json!({"type":"hello","ready":true,"view_role":"main","host_runtime":"rust",
            "service_runtime":"native","trial_profile":false,"session_delete_review":true});
        let offered = |v: &Value| regular_offer(v, "session_delete_review");
        assert!(offered(&good));
        for (key, value) in [
            ("view_role", json!("detached_chat")),
            ("ready", json!(false)),
            ("trial_profile", json!(true)),
            ("trial_profile", Value::Null),
            ("session_delete_review", json!(1)),
            ("session_delete_review", Value::Null),
        ] {
            let mut changed = good.clone();
            changed[key] = value;
            assert!(!offered(&changed));
        }
    }

    #[test]
    fn turn_changes_only_use_the_exact_regular_native_window_offer() {
        for role in ["main", "detached_chat"] {
            let hello = json!({"type":"hello","ready":true,"view_role":role,"host_runtime":"rust",
                "service_runtime":"native","trial_profile":false,"turn_changes_version":1});
            assert!(offers_turn_changes(&hello, role));
            for (key, value) in [
                ("type", json!("chat:session")),
                ("ready", json!(false)),
                ("view_role", json!("other")),
                ("host_runtime", json!("other")),
                ("service_runtime", json!("other")),
                ("trial_profile", json!(true)),
                ("turn_changes_version", json!(true)),
                ("turn_changes_version", json!(2)),
            ] {
                let mut invalid = hello.clone();
                invalid[key] = value;
                assert!(!offers_turn_changes(&invalid, role));
            }
        }
        let msg = json!({"type":"chat:changes","ok":false,"request_id":"a",
            "run_id":"r","session_id":"s","error":"changes_unavailable"});
        assert!(matches!(incoming(msg.clone()),Some(Event::Frame(frame)) if frame == msg));
    }

    #[test]
    fn recent_cells_require_a_regular_main_native_window() {
        let hello = json!({"type":"hello","ready":true,"view_role":"main","host_runtime":"rust",
            "service_runtime":"native","trial_profile":false,"kernel_recent":true});
        assert!(regular_offer(&hello, "kernel_recent"));
        let mut control = hello.clone();
        assert!(!regular_offer(&control, "kernel_cell_review"));
        control["kernel_cell_review"] = true.into();
        assert!(regular_offer(&control, "kernel_cell_review"));
        control["trial_profile"] = true.into();
        assert!(!regular_offer(&control, "kernel_cell_review"));
        for (field, value) in [
            ("view_role", json!("detached_chat")),
            ("kernel_recent", json!(1)),
            ("trial_profile", Value::Null),
            ("trial_profile", json!(true)),
            ("service_runtime", json!("python")),
            ("ready", json!(false)),
        ] {
            let mut invalid = hello.clone();
            invalid[field] = value;
            assert!(!regular_offer(&invalid, "kernel_recent"));
        }
    }

    #[test]
    fn searxng_requires_a_regular_native_main_window() {
        let hello = json!({"type":"hello","ready":true,"view_role":"main","host_runtime":"rust",
            "service_runtime":"native","trial_profile":false,"searxng_review":true});
        assert!(regular_offer(&hello, "searxng_review"));
        for (key, value) in [
            ("searxng_review", json!("true")),
            ("view_role", json!("detached_chat")),
            ("trial_profile", json!(true)),
            ("trial_profile", Value::Null),
            ("ready", json!(false)),
        ] {
            let mut other = hello.clone();
            other[key] = value;
            assert!(!regular_offer(&other, "searxng_review"));
        }
    }

    #[test]
    fn web_search_uses_a_native_main_capability_and_a_content_free_change_notice() {
        let hello =
            json!({"type":"hello","ready":true,"view_role":"main","web_search_choices":true});
        let edits =
            json!({"type":"tools","web_search":{"credentials":"never forward"},"items":["hidden"]});
        assert!(offers_search_settings(&hello));
        assert_eq!(
            desktop_frame(edits.clone()),
            Some(json!({"type":"tools","web_search":true}))
        );
        for (key, value) in [
            ("view_role", json!("detached_chat")),
            ("web_search_choices", json!("true")),
            ("ready", json!(false)),
        ] {
            let mut stale = hello.clone();
            stale[key] = value;
            assert!(!offers_search_settings(&stale));
        }
    }

    #[test]
    fn trial_indicator_requires_an_explicit_native_hello() {
        let mut hello = json!({"type":"hello","trial_profile":true,"ready":true});
        assert!(trial_profile(&hello));
        for (key, value) in [
            ("type", json!("chat:session")),
            ("ready", json!(false)),
            ("trial_profile", json!(false)),
            ("trial_profile", json!(1)),
            ("trial_profile", json!("true")),
            ("trial_profile", Value::Null),
        ] {
            let mut msg = hello.clone();
            msg[key] = value;
            assert!(!trial_profile(&msg));
        }
        hello.as_object_mut().unwrap().remove("trial_profile");
        assert!(!trial_profile(&hello));
    }

    #[test]
    fn managed_browser_registration_requires_native_main_capability() {
        let hello =
            json!({"type":"hello","ready":true,"view_role":"main","managed_browser_only":true});
        let offered = |hello: &Value| main_offer(hello, "managed_browser_only");
        assert!(offered(&hello));
        for (key, value) in [
            ("type", json!("other")),
            ("ready", json!(false)),
            ("view_role", json!("pinned")),
            ("managed_browser_only", json!(1)),
            ("managed_browser_only", Value::Null),
        ] {
            let mut other = hello.clone();
            other[key] = value;
            assert!(!offered(&other));
        }
    }

    #[test]
    fn managed_capture_requires_explicit_main_native_support() {
        let preview = json!({"type":"hello","ready":true,"view_role":"main",
            "managed_browser_only":true,"managed_browser_preview":true});
        assert_eq!(
            managed_capture_supported(&preview),
            cfg!(any(target_os = "windows", target_os = "linux"))
        );
        for (key, value) in [
            ("view_role", json!("detached_chat")),
            ("ready", json!(false)),
            ("managed_browser_only", json!(false)),
            ("managed_browser_preview", json!("true")),
        ] {
            let mut invalid = preview.clone();
            invalid[key] = value;
            assert!(!managed_capture_supported(&invalid));
        }
        let hello = json!({"view_role":"main","managed_tab_capture":true});
        assert_eq!(managed_capture_supported(&hello), cfg!(target_os = "macos"));
        for other in [
            json!({"view_role":"detached_chat","managed_tab_capture":true}),
            json!({"view_role":"main"}),
            json!({"view_role":"main","managed_tab_capture":"true"}),
            json!({"managed_tab_capture":true}),
        ] {
            assert!(!managed_capture_supported(&other));
        }
    }

    #[test]
    fn messaging_drops_unrelated_profile_fields_before_the_ui_queue() {
        let event = json!({"type":"messaging:gateway","client_request_id":"session","config_error":"","pairing_guard":"a".repeat(64),
           "adapters":[{"id":"team","connected":false,"config":{"enabled":false,"prefix":"private"},"values":{"token":"private"},"last_error":"private"}],
           "pairing":{"pending":[{"platform":"team","user_id":"7","text":"private"}],"approved":[],"unrelated":"private"},"other":"private"});
        let frame = desktop_frame(event).unwrap();
        assert!(!frame.to_string().contains("private"));
        assert_eq!(frame["adapters"][0]["config"]["enabled"], false);
        assert_eq!(frame["pairing"]["pending"][0]["user_id"], "7");
        assert_eq!(frame["pairing_guard"], "a".repeat(64));
        assert_eq!(frame["client_request_id"], "session");
    }

    #[test]
    fn only_requested_native_accounts_reach_the_account_panel() {
        let (_, cmd) = crate::accounts::Accounts::open(Instant::now());
        let reply = json!({"type":"cloud:oauth:pending","request_id":cmd["request_id"],
        "provider":"minimax-oauth","verification_url":"https://api.minimax.io/verify","user_code":"TEST","expires_in":30,
        "token":"private","other":{"secrets":["private"]}});
        assert!(matches!(incoming(reply), Some(Event::Account(_))));
        assert!(matches!(
            incoming(json!({"type":"config","request_id":cmd["request_id"],"other":"private"})),
            Some(Event::Account(_))
        ));
        for kind in [
            "cloud:oauth:pending",
            "cloud:oauth:error",
            "cloud:oauth:complete",
            "cloud:oauth:unknown",
            "cloud:foundry:saved",
            "cloud:credential:accepted",
            "cloud:credential:items",
            "cloud:credential:rejected",
        ] {
            assert!(incoming(json!({"type":kind,"provider":"minimax-oauth","request_id":"other-client","token":"private"})).is_none());
        }
    }

    #[test]
    fn public_summary_frames_are_typed_and_projected() {
        let message = json!({"type":"thinking","summary_source":"provider_summary","text":"outline","run_id":"r"});
        for source in [Value::Null, json!("reasoning.encrypted"), json!("summary")] {
            assert!(
                incoming(json!({"type":"thinking","summary_source":source,"text":"omitted"}))
                    .is_none()
            );
        }
        let mut full = message.clone();
        full["reasoning"] = json!("excluded");
        full["reasoning_details"] = json!([{"type":"reasoning.text","text":"excluded"}]);
        full["private"] = json!("excluded");
        for source in ["provider_reasoning", "provider_summary"] {
            let mut expected = message.clone();
            full["summary_source"] = json!(source);
            expected["summary_source"] = json!(source);
            assert_eq!(desktop_frame(full.clone()), Some(expected));
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn speech_status_does_not_forward_the_host_configuration() {
        for kind in ["config", "engine"] {
            let projected = json!({
                "type":kind, "request_id":"probe",
                "voice":{"tts":{"provider":"kokoro", "enabled":true, "available":true, "config_key":"b".repeat(64)}}
            });
            let mut full = projected.clone();
            full["other"] = "private".into();
            full["voice"]["stt"] = json!({"drop_path":"private"});
            full["voice"]["tts"]["providers"] = json!([{"base_url":"private"}]);
            assert_eq!(desktop_frame(full), Some(projected));
            assert!(desktop_frame(json!({"type":kind,"other":"private"})).is_none());
        }
    }
    #[test]
    fn unconfirmed_receipts_keep_only_routing_and_status() {
        let event = json!({"type":"activity","event":"run:settlement_unknown","status":"unknown","session_id":"a","run_id":"r","admission_id":"m","ticket_id":"t"});
        let mut raw = event.clone();
        raw["text"] = "not for display".into();
        raw["durable"] = false.into();
        assert_eq!(desktop_frame(raw), Some(event.clone()));
        for key in [
            "ticket_id",
            "admission_id",
            "run_id",
            "session_id",
            "status",
        ] {
            let mut invalid = event.clone();
            invalid.as_object_mut().unwrap().remove(key);
            assert!(desktop_frame(invalid).is_none());
        }
    }

    #[test]
    fn only_correlated_catalog_replies_reach_the_inspector() {
        let msg =
            json!({"type":"tools","catalog":{"source":"native"},"chat_id":"a","request_id":"read"});
        let mut full = msg.clone();
        full["items"] = json!([{"alias":"extra"}]);
        full["web_search"] = json!({"providers":[{}]});
        assert_eq!(desktop_frame(full), Some(msg.clone()));
        for key in ["chat_id", "request_id"] {
            let mut missing = msg.clone();
            missing[key] = Value::Null;
            assert!(desktop_frame(missing).is_none());
        }
        assert!(desktop_frame(json!({"type":"activity","event":"other"})).is_none());
        assert!(desktop_frame(json!({"type":"activity","event":"tool:result"})).is_some());
    }
}
