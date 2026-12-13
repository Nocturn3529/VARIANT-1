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

pub enum Event {
    Online(u64, String),
    Frame(Value),
    Offline,
    Failed(String),
}

pub struct Link {
    pub events: Receiver<Event>,
    out: SyncSender<(u64, Value)>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Link {
    pub fn launch(config: Config, ctx: egui::Context) -> Self {
        let (tx, events) = mpsc::sync_channel(128);
        let (out, commands) = mpsc::sync_channel::<(u64, Value)>(32);
        let stop = Arc::new(AtomicBool::new(false));
        let quitting = stop.clone();
        let worker = thread::spawn(move || {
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
            let mut epoch = 0;
            let mut misses = 0;
            while !quitting.load(Ordering::Acquire) {
                if !host.running() {
                    notify(Event::Failed(
                        "The local host exited. Reopen it to continue.".into(),
                    ));
                    break;
                }
                let Some(mut socket) = host.connect() else {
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
                epoch += 1;
                let mut authenticated = false;
                let connected_at = Instant::now();
                'connected: while !quitting.load(Ordering::Acquire) {
                    if !host.running()
                        || (!authenticated && connected_at.elapsed() > Duration::from_secs(5))
                    {
                        break;
                    }
                    for (generation, value) in commands.try_iter().take(16) {
                        if generation == epoch
                            && authenticated
                            && socket
                                .send(Message::Text(value.to_string().into()))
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
                            let kind = frame["type"].as_str().unwrap_or_default();
                            if !authenticated {
                                if kind != "hello" || frame["ready"] == false {
                                    break;
                                }
                                authenticated = true;
                                misses = 0;
                                let origin =
                                    frame["submission_origin"].as_str().unwrap_or_default();
                                if !notify(Event::Online(epoch, origin.to_owned())) {
                                    return;
                                }
                            } else if !matches!(
                                kind,
                                "tool:activity"
                                    | "model:request_manifest"
                                    | "tools"
                                    | "config"
                                    | "engine"
                            ) && (kind != "activity"
                                || matches!(
                                    frame["event"].as_str(),
                                    Some("tool:start" | "tool:result")
                                ))
                                && !notify(Event::Frame(frame))
                            {
                                return;
                            }
                        }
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
            events,
            out,
            stop,
            worker: Some(worker),
        }
    }

    pub fn send(&self, epoch: u64, value: Value) -> bool {
        epoch > 0 && self.out.try_send((epoch, value)).is_ok()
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
