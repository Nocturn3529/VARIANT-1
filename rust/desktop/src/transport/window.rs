use super::*;
use crate::host::Connection;

pub(super) struct Open {
    pub epoch: u64,
    chat: String,
    response: SyncSender<Connection>,
}

impl Open {
    pub fn connect(self, host: &Host) {
        if let Some(socket) = host.connect(Some(&self.chat)) {
            let _ = self.response.try_send(socket);
        }
    }
}

fn origin(hello: &Value) -> Option<&str> {
    hello["submission_origin"].as_str().filter(|s| {
        !s.is_empty()
            && s.len() <= 59
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    })
}

pub(super) fn supports(hello: &Value) -> bool {
    hello["type"] == "hello"
        && hello["ready"] == true
        && hello["chat_windows"] == true
        && hello["view_role"] == "main"
        && hello["view_handoff"] == false
        && origin(hello).is_some()
}

fn window_id<'a>(hello: &'a Value, chat: &str) -> Option<&'a str> {
    if hello["type"] != "hello"
        || hello["ready"] != true
        || hello["chat_windows"] != true
        || hello["view_role"] != "detached_chat"
        || hello["view_handoff"] != true
        || hello["view_chat_id"] != chat
    {
        return None;
    }
    origin(hello)
}

impl Link {
    pub fn pin(&self, chat: &str, epoch: u64, ctx: egui::Context) -> Option<Self> {
        let (response, wait) = mpsc::sync_channel(1);
        self.open
            .as_ref()?
            .try_send(Open {
                epoch,
                chat: chat.to_owned(),
                response,
            })
            .ok()?;
        let (tx, events) = mpsc::sync_channel(128);
        let (out, commands) = mpsc::sync_channel::<(u64, Outbound)>(32);
        let stop = Arc::new(AtomicBool::new(false));
        let quitting = stop.clone();
        let owner = chat.to_owned();
        let worker = thread::Builder::new()
            .name("chat-window".into())
            .spawn(move || {
                let notify = |event| {
                    let sent = tx.send(event).is_ok();
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                    sent
                };
                let deadline = Instant::now() + Duration::from_secs(10);
                let (mut socket, greeting) = loop {
                    if quitting.load(Ordering::Acquire) {
                        return;
                    }
                    match wait.recv_timeout(Duration::from_millis(40)) {
                        Ok(socket) => break socket,
                        Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => (),
                        Err(_) => {
                            notify(Event::Offline);
                            return;
                        }
                    }
                };
                let mut ready = false;
                'connection: while !quitting.load(Ordering::Acquire)
                    && (ready || Instant::now() < deadline)
                {
                    if ready {
                        for (generation, cmd) in commands.try_iter().take(16) {
                            if generation == epoch
                                && socket
                                    .send(Message::Text(cmd.0.to_string().into()))
                                    .is_err()
                            {
                                break 'connection;
                            }
                        }
                    }
                    match socket.read() {
                        Ok(Message::Text(raw)) => {
                            let Ok(frame) = serde_json::from_str::<Value>(&raw) else {
                                break;
                            };
                            if !ready {
                                if !greeting.accepts(&frame) {
                                    break;
                                }
                                let Some(id) = window_id(&frame, &owner) else {
                                    break;
                                };
                                ready = true;
                                if !notify(Event::Online {
                                    epoch,
                                    origin: id.to_owned(),
                                    application_version: None,
                                    chat_windows: false,
                                    managed_capture: false,
                                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                                    managed_browser_only: false,
                                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                                    managed_browser_revoke: false,
                                    web_search_choices: false,
                                    searxng_review: false,
                                    usage_summary: false,
                                    performance_summary: false,
                                    context_export: false,
                                    service_key_review: false,
                                    prewarm_review: false,
                                    plugin_review: false,
                                    plugin_queue: false,
                                    kernel_release_review: false,
                                    kernel_recent: false,
                                    kernel_cell_review: false,
                                    project_notebook: false,
                                    turn_changes: offers_turn_changes(&frame, "detached_chat"),
                                    session_delete_review: false,
                                    provider_recovery_edit: false,
                                    automation_revision: false,
                                    messaging_live: false,
                                    exit_activity: false,
                                    #[cfg(target_os = "macos")]
                                    speech_sample: false,
                                    #[cfg(target_os = "macos")]
                                    speech_reply: false,
                                    trial_profile: trial_profile(&frame),
                                }) {
                                    break;
                                }
                            } else if let Some(Event::Frame(frame)) = incoming(frame)
                                && !notify(Event::Frame(frame))
                            {
                                break;
                            }
                        }
                        Ok(Message::Binary(_)) if !ready => break,
                        Ok(Message::Close(_)) => break,
                        Ok(_) => (),
                        Err(ref e) if timed_out(e) => (),
                        Err(_) => break,
                    }
                }
                let _ = socket.close(None);
                notify(Event::Offline);
            })
            .ok()?;
        Some(Self {
            open: None,
            events,
            out,
            stop,
            worker: Some(worker),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detached_handshake_requires_an_exact_owner_and_fresh_pinned_role() {
        let hello = json!({"type":"hello","ready":true,"chat_windows":true,"view_role":"detached_chat","view_handoff":true,
            "view_chat_id":"A / 東京","submission_origin":"w_18"});
        assert_eq!(window_id(&hello, "A / 東京"), Some("w_18"));
        assert_eq!(window_id(&hello, "A / 東京 "), None);
        assert!(!supports(&hello));
        for key in hello.as_object().unwrap().keys() {
            let mut missing = hello.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert_eq!(window_id(&missing, "A / 東京"), None);
        }
        let mut main = hello;
        main["view_role"] = "main".into();
        main["view_handoff"] = false.into();
        assert!(supports(&main));
        assert!(window_id(&main, "A / 東京").is_none());
        main["chat_windows"] = "true".into();
        assert!(!supports(&main));
    }
}
