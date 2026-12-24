use super::*;

use crate::deck::{PendingTurn, Summary};
use form::{Binding, Transport};

fn active() -> Deck {
    let mut d = Deck::default();
    d.online(3);
    d.active = "one".into();
    d.sessions.push(Summary {
        id: "one".into(),
        ..Default::default()
    });
    d.chats.entry("one".into()).or_default().loaded = true;
    d
}
fn form() -> Form {
    Form {
        server: "sample".into(),
        transport: Transport::Http,
        destination: "https://service.invalid/mcp".into(),
        bindings: vec![
            Binding {
                name: "Authorization".into(),
                prefix: "Bearer ",
            },
            Binding {
                name: "X-Other".into(),
                prefix: "",
            },
        ],
        ..Default::default()
    }
}
fn accepted(msg: &Value, result: Value) -> Value {
    json!({"type":"extension-v2:accepted","schema":"variant1.extension-command.v2","operation":"mcp.server",
    "chat_id":msg["chat_id"],"request_id":msg["request_id"],"result":result})
}
fn preview(d: &Deck, now: Instant) -> (Panel, Value) {
    let mut p = Panel::open(d, false).unwrap();
    p.form = form();
    let req = p.prepare(d, Action::Preview, now).unwrap();
    assert!(p.editing() && !p.saving());
    assert_eq!(req["type"], "mcp-v2:server");
    assert_eq!(req["chat_id"], "one");
    assert_eq!(req["action"], "preview");
    assert_eq!(
        req["spec"],
        json!({"transport":"streamable_http","url":"https://service.invalid/mcp",
        "credential_refs":{"headers":{"Authorization":{"reference":"field-1","prefix":"Bearer "},"X-Other":"field-2"}}})
    );
    assert!(req.get("credential_values").is_none() && p.check.is_none());
    let hash = p.form.plan().unwrap().digest;
    let ack = accepted(
        &req,
        json!({"server_id":"sample","spec_digest":hash,"review_id":"a".repeat(48),"remaining_ms":120_000}),
    );
    p.receive(d, &ack, now);
    let Review::Connect(plan) = &mut p.check.as_mut().unwrap().review else {
        panic!()
    };
    for f in &mut plan.secrets {
        f.value.push_str("not-a-live-credential");
    }
    (p, req)
}
#[test]
fn grant_requires_review_and_delivers_each_value_once() {
    let d = active();
    let now = Instant::now();
    let (mut p, msg) = preview(&d, now);
    let cmd = p.confirm(&d, now).unwrap();
    assert_ne!(cmd["request_id"], msg["request_id"]);
    assert_eq!(cmd["action"], "connect");
    assert_eq!(cmd["review_id"], "a".repeat(48));
    assert_eq!(cmd["approved"], true);
    assert!(p.saving());
    assert_eq!(cmd["server_id"], msg["server_id"]);
    assert_eq!(cmd["spec"], msg["spec"]);
    assert_eq!(cmd["approved_spec_digest"], p.form.plan().unwrap().digest);
    assert_eq!(
        cmd["credential_values"],
        json!({"field-1":"not-a-live-credential","field-2":"not-a-live-credential"})
    );
    assert!(p.check.is_none() && p.confirm(&d, now).is_none());
    let reply = accepted(
        &cmd,
        json!({"server_id":"sample","status":"connected","transport":"streamable_http"}),
    );
    p.receive(&d, &reply, now);
    assert_eq!(p.status, "Connected for this chat.");
    assert!(p.confirm(&d, now).is_none());
    p.prepare(&d, Action::Disconnect, now);
    let bye = p.confirm(&d, now).unwrap();
    assert_eq!(bye["action"], "disconnect");
    assert!(bye.get("credential_values").is_none());
    p.receive(
        &d,
        &accepted(&bye, json!({"server_id":"sample","status":"disconnected"})),
        now,
    );
    p.prepare(&d, Action::Remove, now);
    let remove = p.confirm(&d, now).unwrap();
    assert_eq!(remove["server_id"], "sample");
    assert_eq!(remove["action"], "remove");
    assert_eq!(remove["chat_id"], "one");
    p.receive(
        &d,
        &accepted(
            &remove,
            json!({"server_id":"sample","status":"removed","removed":true}),
        ),
        now,
    );
    assert!(p.entries.unwrap().is_empty());
}
#[test]
fn grants_expire_on_change_or_incomplete_input() {
    for case in [
        "cancel",
        "switch",
        "stop",
        "timeout",
        "server",
        "scope",
        "destination",
        "epoch",
        "missing",
        "turn",
        "control",
    ] {
        let mut d = active();
        let now = Instant::now();
        let (mut p, _) = preview(&d, now);
        let mut at = now;
        match case {
            "cancel" => p.check = None,
            "switch" => d.active = "two".into(),
            "epoch" => {
                d.online(4);
            }
            "stop" => d.sessions.clear(),
            "server" => p.form.server = "other".into(),
            "timeout" => at += Duration::from_secs(121),
            "scope" => d.sessions[0].root = "another".into(),
            "destination" => p.form.destination = "https://other.invalid/".into(),
            "turn" => d.chats.get_mut("one").unwrap().pending = Some(PendingTurn::default()),
            _ => {
                let Review::Connect(plan) = &mut p.check.as_mut().unwrap().review else {
                    panic!()
                };
                plan.secrets[0].value.clear();
                if case == "control" {
                    plan.secrets[0].value.push_str("a\nb");
                }
            }
        }
        assert!(p.confirm(&d, at).is_none(), "{case}");
        assert!(p.check.is_none());
    }
}
#[test]
fn lost_confirmation_needs_refresh_and_an_entirely_new_grant() {
    let d = active();
    let now = Instant::now();
    let (mut p, _) = preview(&d, now);
    let cmd = p.confirm(&d, now).unwrap();
    let mut reply = accepted(
        &cmd,
        json!({"server_id":"sample","status":"connected","transport":"streamable_http"}),
    );
    reply["chat_id"] = "other".into();
    p.receive(&d, &reply, now);
    assert!(p.pending.is_some());
    p.tick(&d, now + Duration::from_secs(31));
    assert!(p.uncertain && p.confirm(&d, now).is_none());
    assert!(p.prepare(&d, Action::Preview, now).is_none());
    let read = p.prepare(&d, Action::List, now).unwrap();
    p.receive(&d, &accepted(&read, json!([])), now);
    assert!(!p.uncertain);
    let req = p.prepare(&d, Action::Preview, now).unwrap();
    p.receive(
        &d,
        &accepted(
            &req,
            json!({"server_id":"sample","spec_digest":"a".repeat(64),"error":"private"}),
        ),
        now,
    );
    assert!(p.check.is_none() && !p.status.contains("private"));
}
#[test]
fn accept_only_plain_destinations_and_unique_references() {
    let mut f = form();
    for s in [
        "http://insecure.invalid",
        "https://bad@site.invalid",
        "https://site.invalid/?key",
        "https://site.invalid/#a",
        "https://site.invalid/ab\u{202e}cd",
    ] {
        f.destination = s.into();
        assert!(f.plan().is_err());
    }
    f.destination = "http://127.0.0.1:8888/mcp".into();
    assert!(f.plan().is_ok());
    f.bindings[1].name = "authoriZation".into();
    assert!(f.plan().is_err());
    f.transport = Transport::Local;
    f.bindings = vec![Binding {
        name: "API_TOKEN".into(),
        prefix: "",
    }];
    f.destination = "local".into();
    assert!(f.plan().is_err());
    f.destination = if cfg!(windows) {
        r"C:\fixture app\run.exe"
    } else {
        "/fixture app/run"
    }
    .into();
    f.arguments = "--file\nname with spaces".into();
    let plan = f.plan().unwrap();
    assert_eq!(
        plan.spec["command"],
        json!([f.destination, "--file", "name with spaces"])
    );
    assert_eq!(
        plan.spec["credential_refs"],
        json!({"env":{"API_TOKEN":"field-1"}})
    );
}
#[test]
fn credential_values_do_not_appear_in_paint_or_reopen() {
    let d = active();
    let now = Instant::now();
    let (mut p, _) = preview(&d, now);
    let ctx = Context::default();
    let mut result = ctx.run_ui(Default::default(), |ui| {
        let cmd = p.draw(ui, &d, &mut sidebar::Manager::default());
        assert!(cmd.is_none());
    });
    result.textures_delta.clear();
    let mut masked = false;
    for shape in result.shapes {
        if let Shape::Text(t) = shape.shape {
            let label = t.galley.text();
            assert!(!label.contains("not-a-live-credential"));
            masked |= label.contains('•');
        }
    }
    assert!(masked);
    p.check = None;
    let req = p.prepare(&d, Action::Preview, now).unwrap();
    let hash = p.form.plan().unwrap().digest;
    p.receive(
        &d,
        &accepted(&req, json!({"server_id":"sample","spec_digest":hash,"review_id":"a".repeat(48),"remaining_ms":120_000})),
        now,
    );
    let Review::Connect(plan) = &p.check.as_ref().unwrap().review else {
        panic!()
    };
    assert!(plan.secrets.iter().all(|s| s.value.is_empty()));
}

#[test]
fn trial_allows_only_passive_mcp_messages() {
    for action in ["list", "status", "preview"] {
        assert!(!trial_blocked(
            &json!({"type":"mcp-v2:server","action":action})
        ));
    }
    assert!(!trial_blocked(&json!({"type":"mcp-v2:catalog"})));
    assert!(!trial_blocked(&json!({"type":"chat:session:get"})));
    for action in [
        "connect",
        "remove",
        "disconnect",
        "reconnect",
        "create",
        "edit",
        "",
    ] {
        assert!(trial_blocked(
            &json!({"type":"mcp-v2:server","action":action})
        ));
    }
    assert!(trial_blocked(&json!({"type":"mcp-v2:server"})));
    assert!(trial_blocked(
        &json!({"type":"mcp-v2:invoke","action":"preview"})
    ));
    assert!(trial_blocked(&json!({"type":"mcp-v2:future"})));
}

#[test]
fn trial_lists_saved_servers_only_on_request_without_connection_forms() {
    let d = active();
    let now = Instant::now();
    let mut p = Panel::open(&d, true).unwrap();
    assert!(p.entries.is_none() && p.check.is_none() && p.pending.is_none());
    let list = p.prepare(&d, Action::List, now).unwrap();
    assert_eq!(
        list,
        json!({"type":"mcp-v2:server","action":"list","chat_id":"one","request_id":list["request_id"]})
    );
    p.receive(
        &d,
        &accepted(
            &list,
            json!([{"server_id":"sample","status":"disconnected"}]),
        ),
        now,
    );
    assert!(p.pending.is_none());
    p.form = form();
    for action in [
        Action::Preview,
        Action::Connect,
        Action::Disconnect,
        Action::Remove,
    ] {
        assert!(p.prepare(&d, action, now).is_none());
        assert!(p.check.is_none() && p.pending.is_none());
    }
    let mut output = Context::default().run_ui(Default::default(), |ui| {
        assert!(p.draw(ui, &d, &mut sidebar::Manager::default()).is_none());
    });
    output.textures_delta.clear();
    let labels = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            Shape::Text(t) => Some(t.galley.text()),
            _ => None,
        })
        .collect::<Vec<_>>();
    for expected in [
        "Trial profile · Read only",
        "Refresh servers",
        "sample",
        "Disconnected",
    ] {
        assert!(labels.contains(&expected), "{expected}");
    }
    for forbidden in [
        "Server ID",
        "Review connection",
        "Add credential",
        "Disconnect…",
        "Remove…",
    ] {
        assert!(!labels.contains(&forbidden), "{forbidden}");
    }
}

#[test]
fn a_pending_connection_review_cannot_be_used_in_trial() {
    let d = active();
    let now = Instant::now();
    let (mut panel, _) = preview(&d, now);
    panel.trial = true;
    assert!(panel.confirm(&d, now).is_none());
    assert!(panel.check.is_none() && panel.pending.is_none());
}

#[test]
fn missing_server_ticket_or_invalid_expiry_never_opens_confirmation() {
    let d = active();
    let now = Instant::now();
    for (ticket, expiry) in [
        (Value::Null, 120000),
        (json!("bad"), 120000),
        (json!("a".repeat(48)), 0),
        (json!("a".repeat(48)), 120001),
    ] {
        let mut p = Panel::open(&d, false).unwrap();
        p.form = form();
        let req = p.prepare(&d, Action::Preview, now).unwrap();
        let data = json!({"server_id":"sample","spec_digest":p.form.plan().unwrap().digest,"review_id":ticket,"remaining_ms":expiry});
        p.receive(&d, &accepted(&req, data), now);
        assert!(p.check.is_none() && p.confirm(&d, now).is_none());
    }
}
