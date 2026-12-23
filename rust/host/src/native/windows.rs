use super::{field, send, Listener, Native, Peer};
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

const UNAVAILABLE: &str = "window_unavailable";
const STALE: &str = "stale_window";

pub(super) enum Window {
    Regular,
    Waiting,
    Attached { main: String },
    Retired,
}

impl Window {
    pub(super) fn new(transfer: bool) -> Self {
        if transfer {
            Self::Waiting
        } else {
            Self::Regular
        }
    }
}

type Roster = HashMap<String, Listener>;

pub(super) struct Submission<'a> {
    native: &'a Native,
    owner: String,
}

impl Drop for Submission<'_> {
    fn drop(&mut self) {
        if let Some(socket) = self.native.listeners.lock().unwrap().get_mut(&self.owner) {
            socket.submitting = None;
        }
    }
}

fn attached<'a>(listeners: &'a Roster, chat: &str) -> Option<(&'a str, &'a str)> {
    listeners
        .iter()
        .find_map(|(id, socket)| match &socket.window {
            Window::Attached { main } if socket.pinned.as_deref() == Some(chat) => {
                Some((id.as_str(), main.as_str()))
            }
            _ => None,
        })
}

pub(super) fn can_admit(listeners: &Roster, chat: &str, origin: &str) -> bool {
    if let Some((id, _)) = attached(listeners, chat) {
        return id == origin;
    }
    origin == "gateway"
        || listeners.get(origin).is_some_and(|socket| {
            matches!(socket.window, Window::Regular)
                && socket.pinned.as_deref().is_none_or(|id| id == chat)
        })
}

pub(super) fn inline(listeners: &Roster, chat: &str, origin: &str) -> bool {
    listeners.get(origin).is_some_and(|socket| {
        socket.viewed == chat
            && (socket.pinned.is_none() || matches!(socket.window, Window::Attached { .. }))
            && can_admit(listeners, chat, origin)
    })
}

pub(super) fn reads_history(listeners: &Roster, chat: &str, origin: &str) -> bool {
    listeners
        .get(origin)
        .is_some_and(|socket| socket.viewed == chat)
        && can_admit(listeners, chat, origin)
}

pub(super) fn invalidate_view(sockets: &mut Roster, chat: &str) {
    for listener in sockets.values_mut().filter(|socket| socket.viewed == chat) {
        listener.history = None;
        listener.review_scope = Arc::default();
    }
}

fn response(chat: &str, request: &str, window: &str, state: &str) -> Value {
    json!({"type":"chat:window:state","session_id":chat,"request_id":request,
           "window_id":window,"state":state,"ok":true})
}

fn status(listeners: &Roster, peer: &Peer, chat: &str, request: &str) -> Value {
    if let Some((id, main)) = attached(listeners, chat) {
        if peer.id == id || peer.id == main {
            return response(chat, request, id, "detached");
        }
        return response(chat, request, "", "elsewhere");
    }
    if listeners
        .get(&peer.id)
        .is_some_and(|l| matches!(l.window, Window::Waiting))
    {
        return response(chat, request, &peer.id, "waiting");
    }
    response(chat, request, "", "docked")
}

impl Native {
    pub(super) fn window_allows(&self, peer: &Peer, kind: &str) -> bool {
        if peer.pinned.is_none() || matches!(kind, "chat" | "ping" | "chat:session:get") {
            return true;
        }
        self.listeners
            .lock()
            .unwrap()
            .get(&peer.id)
            .is_some_and(|socket| {
                matches!(socket.window, Window::Regular | Window::Attached { .. })
            })
    }

    pub(super) fn review_scope(&self, chat: &str, owner: &str) -> Option<Weak<()>> {
        let sockets = self.listeners.lock().ok()?;
        let socket = sockets.get(owner)?;
        (socket.pinned.is_none() && can_admit(&sockets, chat, owner))
            .then(|| Arc::downgrade(&socket.review_scope))
    }

    pub(super) fn claim_window(&self, chat: &str, owner: &str) -> Option<Submission<'_>> {
        let mut sockets = self.listeners.lock().unwrap();
        if !can_admit(&sockets, chat, owner) {
            return None;
        }
        let socket = sockets.get_mut(owner)?;
        if socket.submitting.is_some() {
            return None;
        }
        socket.submitting = Some(chat.to_owned());
        Some(Submission {
            native: self,
            owner: owner.to_owned(),
        })
    }

    pub(super) fn admits(&self, chat: &str, owner: &str) -> bool {
        can_admit(&self.listeners.lock().unwrap(), chat, owner)
    }

    pub(super) fn drop_window(&self, leaving: &str) {
        let mut sockets = self.listeners.lock().unwrap();
        if let Some(Listener {
            pinned: Some(chat),
            window: Window::Attached { main },
            ..
        }) = sockets.remove(leaving)
        {
            invalidate_view(&mut sockets, &chat);
            if let Some(parent) = sockets.get(&main) {
                let mut event = response(&chat, "", leaving, "docked");
                event["reason"] = "disconnected".into();
                let _ = parent.out.try_send(event);
            }
        }
        for (id, socket) in sockets.iter_mut() {
            if matches!(&socket.window, Window::Attached {main} if main == leaving) {
                socket.window = Window::Retired;
                if let Some(chat) = &socket.pinned {
                    let mut event = response(chat, "", id, "docked");
                    event["reason"] = "disconnected".into();
                    let _ = socket.out.try_send(event);
                }
            }
        }
    }

    fn transfer_window(&self, peer: &Peer, msg: &Value) -> Result<Option<Value>, &'static str> {
        let kind = field(msg, "type");
        let chat = field(msg, "session_id");
        let id = field(msg, "window_id");
        let request = field(msg, "request_id");
        let active = self.active.lock().unwrap();
        if *self.stopping.borrow() || self.deletions.blocked(chat) {
            return Err(UNAVAILABLE);
        }
        let mut sockets = self.listeners.lock().unwrap();
        let caller = sockets.get(&peer.id).ok_or(STALE)?;
        let held = attached(&sockets, chat);
        if kind == "chat:window:get" {
            if caller.pinned.is_some() && caller.viewed != chat {
                return Err(STALE);
            }
            return Ok(Some(status(&sockets, peer, chat, request)));
        }
        if active.contains_key(chat)
            || sockets
                .values()
                .any(|s| s.submitting.as_deref() == Some(chat))
        {
            return Err("window_busy");
        }
        let target = sockets
            .get(id)
            .filter(|s| s.pinned.as_deref() == Some(chat) && s.viewed == chat)
            .ok_or(STALE)?;
        let (main, next, state) = if kind == "chat:window:detach" {
            if caller.pinned.is_some()
                || caller.viewed != chat
                || held.is_some()
                || !matches!(target.window, Window::Waiting)
            {
                return Err(STALE);
            }
            (
                peer.id.as_str(),
                Window::Attached {
                    main: peer.id.clone(),
                },
                "detached",
            )
        } else {
            let (_, parent) = held
                .filter(|(window, main)| *window == id && (peer.id == *main || peer.id == id))
                .ok_or(STALE)?;
            (parent, Window::Retired, "docked")
        };
        let parent = sockets
            .get(main)
            .ok_or(STALE)?
            .out
            .clone()
            .try_reserve_owned()
            .map_err(|_| UNAVAILABLE)?;
        let detached = target
            .out
            .clone()
            .try_reserve_owned()
            .map_err(|_| UNAVAILABLE)?;
        let event = response(chat, request, id, state);
        sockets.get_mut(id).ok_or(STALE)?.window = next;
        invalidate_view(&mut sockets, chat);
        self.detach_server_chat(chat);
        self.browser.clear_capture(chat);
        parent.send(event.clone());
        detached.send(event);
        Ok(None)
    }

    pub(super) async fn window_control(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let chat = field(msg, "session_id");
        let request = field(msg, "request_id");
        let kind = field(msg, "type");
        let id = field(msg, "window_id");
        let count = if kind == "chat:window:get" { 3 } else { 4 };
        let valid = matches!(
            kind,
            "chat:window:detach" | "chat:window:return" | "chat:window:get"
        ) && msg.as_object().is_some_and(|m| m.len() == count)
            && msg["type"] == kind
            && msg["session_id"] == chat
            && !chat.is_empty()
            && msg["request_id"] == request
            && !request.is_empty()
            && request.len() <= 200
            && !request.chars().any(char::is_control)
            && (count == 3 || msg["window_id"] == id && !id.is_empty() && id.len() <= 200)
            && peer.pinned.as_deref().is_none_or(|owner| owner == chat);
        let result = if valid && self.has_session(chat).await && self.interactive_chat(chat).await {
            self.transfer_window(peer, msg)
        } else {
            Err(UNAVAILABLE)
        };
        let ack = match result {
            Ok(None) => return Ok(()),
            Ok(Some(value)) => value,
            Err(code) => json!({"type":"chat:window:state","session_id":chat,"request_id":request,
                "window_id":id,"ok":false,"error":code}),
        };
        send(&peer.out, ack).await
    }
}
