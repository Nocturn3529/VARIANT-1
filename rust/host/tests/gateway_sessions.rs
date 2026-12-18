use anyhow::{bail, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use tempfile::{tempdir, TempDir};
use variant1_host::{
    gateway::{Gateway, MessageId, RouteKey, Router, Ticket, Turn},
    sessions::{SessionHead, SessionStore},
};

fn profile() -> Result<TempDir> {
    for key in [
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_AGENT_SNAPSHOT_DB",
        "VARIANT1_AGENT_SNAPSHOT_DIR",
    ] {
        assert!(
            std::env::var_os(key).is_none(),
            "unset {key} before testing"
        );
    }
    Ok(tempdir()?)
}

fn channel(topic: Option<u64>) -> RouteKey {
    RouteKey {
        adapter: "telegram".into(),
        conversation_id: "-9".into(),
        message_thread_id: topic,
    }
}

fn turn(head: &SessionHead, message: &str) -> Turn {
    let route = channel(Some(12));
    let id = MessageId {
        adapter: route.adapter.clone(),
        conversation_id: route.conversation_id.clone(),
        message_id: message.into(),
    };
    Turn {
        ticket: Ticket {
            route,
            session_id: head.session_id.clone(),
            user_id: "7".into(),
            message_id: id.message_id.clone(),
            ticket_id: id.ticket_id(),
        },
        text: format!("question {message} Ω"),
        attachments: Default::default(),
    }
}

fn reply(run: &str, text: &str) -> Value {
    json!({"role":"assistant","text":text,"run_id":run})
}

fn receipt(run: &str, status: &str) -> Value {
    json!({"run_id":run,"status":status,"settled":true,"models":["fixture"]})
}

fn finish(
    store: &SessionStore,
    head: &SessionHead,
    turn: &Turn,
    run: &str,
    text: &str,
) -> Result<SessionHead> {
    store.complete_gateway(head, &turn.ticket, &reply(run, text), &receipt(run, "ok"))
}

#[test]
fn creation_is_idempotent_topic_scoped_and_never_changes_selection() -> Result<()> {
    let root = profile()?;
    let store = SessionStore::open(root.path())?;
    let route = channel(Some(12));
    let model = json!({"mode":"cloud","provider":"p","model":"stable"});
    let first = store.create_gateway(&route, &model)?;
    let desktop = store.active()?;
    assert_ne!(first.session_id, desktop.session_id);
    assert!(store.is_gateway(&first.session_id)?);
    assert!(!store.is_gateway(&desktop.session_id)?);
    assert_ne!(store.create("ordinary", &route.key())?, first);
    store.select(&desktop.session_id)?;
    assert_ne!(store.create_gateway(&channel(None), &Value::Null)?, first);
    assert_ne!(
        store.create_gateway(&channel(Some(13)), &Value::Null)?,
        first
    );
    assert_ne!(
        store.create_gateway(
            &RouteKey {
                conversation_id: "-8".into(),
                ..route.clone()
            },
            &Value::Null
        )?,
        first
    );
    assert!(store
        .create_gateway(&channel(Some(0)), &Value::Null)
        .is_err());
    assert!(store
        .create_gateway(
            &RouteKey {
                adapter: "discord".into(),
                ..route.clone()
            },
            &Value::Null
        )
        .is_err());
    assert!(store
        .create_gateway(
            &RouteKey {
                conversation_id: "-9:topic:12".into(),
                ..channel(None)
            },
            &Value::Null
        )
        .is_err());
    assert_eq!(store.active()?, desktop);
    assert_eq!(
        store.get(&first.session_id)?.unwrap()["title"],
        "Telegram: -9 (topic 12)"
    );
    drop(store);
    let store = SessionStore::open(root.path())?;
    assert_eq!(
        store.create_gateway(&route, &json!({"mode":"local"}))?,
        first
    );
    assert_eq!(store.model_route(&first.session_id)?, Some(model));
    assert!(!store.is_gateway(&store.active()?.session_id)?);
    Ok(())
}

#[test]
fn a_legacy_fork_cannot_be_promoted_to_the_route_or_selected_at_startup() -> Result<()> {
    let root = profile()?;
    let store = SessionStore::open(root.path())?;
    let desktop = store.active()?;
    let first = store.create_gateway(&channel(Some(12)), &Value::Null)?;
    drop(store);
    let db = Connection::open(root.path().join("data/conversations/conversations.sqlite3"))?;
    db.execute(
        "INSERT INTO conversation_branch(branch_id,conversation_id,name,parent_branch_id,runtime_chat_id,created_at,updated_at)
            SELECT 'fork', conversation_id, 'Other', branch_id, 'chat:fork', created_at, updated_at+10
            FROM conversation_branch WHERE branch_id=?",
        [&first.branch_id],
    )?;
    db.execute(
        "UPDATE conversation SET default_branch_id='fork' WHERE conversation_id=?",
        [&first.conversation_id],
    )?;
    drop(db);

    let store = SessionStore::open(root.path())?;
    assert_eq!(store.active()?, desktop);
    let fork = store.head("chat:fork")?;
    for branch in [first, fork] {
        assert!(store.is_gateway(&branch.session_id)?);
        assert!(store.gateway_head(&turn(&branch, "1").ticket).is_err());
        assert!(store
            .append(&branch, &[reply("run", "local message")])
            .is_err());
    }
    assert!(store
        .create_gateway(&channel(Some(12)), &Value::Null)
        .is_err());
    Ok(())
}

#[test]
fn crash_between_admission_and_completion_cannot_redispatch_or_claim_a_later_reply() -> Result<()> {
    let root = profile()?;
    let store = SessionStore::open(root.path())?;
    let first = store.create_gateway(&channel(Some(12)), &Value::Null)?;
    let old = turn(&first, "1");
    assert_eq!(store.gateway_head(&old.ticket)?, first);
    assert_eq!(store.gateway_reply(&old.ticket)?, None);
    let held = store.begin_gateway(&first, &old, "run-1")?;
    drop(store);
    let store = SessionStore::open(root.path())?;
    assert!(store.has_ticket(&first.session_id, &old.ticket.ticket_id)?);
    assert_eq!(store.gateway_reply(&old.ticket)?, None);
    assert!(store.begin_gateway(&held, &old, "retry").is_err());
    let next = turn(&held, "2");
    assert!(store.begin_gateway(&first, &next, "stale").is_err());
    let pending = store.begin_gateway(&held, &next, "run-2")?;
    assert!(finish(&store, &held, &old, "run-1", "too late").is_err());
    assert!(finish(&store, &pending, &old, "run-1", "wrong user node").is_err());
    assert!(finish(&store, &pending, &next, "run-1", "wrong run").is_err());
    assert!(finish(&store, &pending, &next, "run-2", "  ").is_err());
    let mut unsettled = receipt("run-2", "ok");
    unsettled["settled"] = false.into();
    assert!(store
        .complete_gateway(&pending, &next.ticket, &reply("run-2", "early"), &unsettled)
        .is_err());
    let mut conflicting = reply("run-2", "failed diagnostic");
    conflicting["receipt"] = receipt("run-2", "error");
    assert!(store
        .complete_gateway(
            &pending,
            &next.ticket,
            &conflicting,
            &receipt("run-2", "ok")
        )
        .is_err());
    assert_eq!(store.gateway_head(&next.ticket)?, pending);
    let done = finish(&store, &pending, &next, "run-2", "Only this answer 🌎")?;
    assert!(finish(&store, &done, &next, "run-2", "double").is_err());
    let later = turn(&done, "3");
    let pending = store.begin_gateway(&done, &later, "run-3")?;
    let final_head = finish(&store, &pending, &later, "run-3", "later answer")?;
    drop(store);
    let store = SessionStore::open(root.path())?;
    assert_eq!(store.gateway_reply(&old.ticket)?, None);
    for _ in 0..3 {
        assert_eq!(
            store.gateway_reply(&next.ticket)?.as_deref(),
            Some("Only this answer 🌎")
        );
        assert_eq!(
            store.gateway_reply(&later.ticket)?.as_deref(),
            Some("later answer")
        );
        assert_eq!(store.head(&first.session_id)?, final_head);
    }
    assert_eq!(store.provider_history(&final_head)?.len(), 5);
    assert_eq!(
        store.get_last_run_receipt(&first.session_id)?["run_id"],
        "run-3"
    );
    Ok(())
}

#[test]
fn exact_sender_topic_and_run_are_proven_even_when_the_ticket_hash_is_unchanged() -> Result<()> {
    let root = profile()?;
    let store = SessionStore::open(root.path())?;
    let first = store.create_gateway(&channel(Some(12)), &Value::Null)?;
    let second = store.create_gateway(&channel(Some(13)), &Value::Null)?;
    let incoming = turn(&first, "1");
    let pending = store.begin_gateway(&first, &incoming, "run-1")?;
    let mut stranger = incoming.ticket.clone();
    stranger.user_id = "70".into();
    stranger.validate()?;
    assert!(store
        .complete_gateway(
            &pending,
            &stranger,
            &reply("run-1", "forged"),
            &receipt("run-1", "ok")
        )
        .is_err());
    let mut topic = incoming.ticket.clone();
    topic.route.message_thread_id = Some(13);
    topic.validate()?;
    let mut elsewhere = topic.clone();
    elsewhere.session_id = second.session_id.clone();
    let mut digest = incoming.ticket.clone();
    digest.message_id = "changed".into();
    let duplicate = Turn {
        ticket: elsewhere.clone(),
        text: "same hash in other topic".into(),
        attachments: Default::default(),
    };
    assert!(store.begin_gateway(&second, &duplicate, "run-2").is_err());
    assert_eq!(store.head(&second.session_id)?, second);
    let end = finish(&store, &pending, &incoming, "run-1", "real answer")?;
    for forged in [stranger, topic, elsewhere, digest] {
        assert!(store.gateway_head(&forged).is_err());
        assert!(store.gateway_reply(&forged).is_err());
    }
    assert_eq!(
        store.gateway_reply(&incoming.ticket)?.as_deref(),
        Some("real answer")
    );
    assert_eq!(
        store.provider_history(&end)?[0],
        json!({"role":"user","content":incoming.text})
    );
    drop(store);
    let db = Connection::open(root.path().join("data/conversations/conversations.sqlite3"))?;
    db.execute(
        "UPDATE conversation_turn SET run_id='wrong' WHERE run_id='run-1'",
        [],
    )?;
    drop(db);
    assert!(SessionStore::open(root.path())?
        .gateway_reply(&incoming.ticket)
        .is_err());
    Ok(())
}

#[test]
fn normal_ui_peer_and_goal_transcripts_are_never_gateway_turns() -> Result<()> {
    let root = profile()?;
    let store = SessionStore::open(root.path())?;
    let branch = store.create_gateway(&channel(Some(12)), &Value::Null)?;
    for origin in [
        Value::Null,
        json!({"kind":"peer","peer_id":"other","message_id":"m"}),
        json!({"kind":"goal","goal_id":"g","event":"continuation"}),
    ] {
        let ui = store.create("Telegram: -9 (topic 12)", "")?;
        let fake = turn(&ui, "1");
        let user = json!({"role":"user","text":fake.text,"origin":origin,"ticket_id":fake.ticket.ticket_id,"transcript_id":"turn:run-1"});
        assert!(store.append(&branch, std::slice::from_ref(&user)).is_err());
        let ui = store.append(&ui, &[user, reply("run-1", "private desktop reply")])?;
        assert!(store.has_ticket(&ui.session_id, &fake.ticket.ticket_id)?);
        assert!(store.gateway_head(&fake.ticket).is_err());
        assert!(store.gateway_reply(&fake.ticket).is_err());
        assert!(store.begin_gateway(&ui, &fake, "forged").is_err());
    }
    let incoming = turn(&branch, "1");
    let pending = store.begin_gateway(&branch, &incoming, "run-1")?;
    let malicious = reply("run-1", "spoofed");
    let id = &incoming.ticket.ticket_id;
    assert!(store.complete_reply(&pending, id, &malicious).is_err());
    assert!(store
        .complete_reply_with_receipt(&pending, id, &malicious, &receipt("run-1", "ok"))
        .is_err());
    assert_eq!(store.gateway_reply(&incoming.ticket)?, None);
    finish(&store, &pending, &incoming, "run-1", "genuine")?;
    assert_eq!(
        store.gateway_reply(&incoming.ticket)?.as_deref(),
        Some("genuine")
    );
    Ok(())
}

#[test]
fn failed_and_cancelled_results_are_durable_but_never_return_diagnostic_text() -> Result<()> {
    let root = profile()?;
    let store = SessionStore::open(root.path())?;
    let mut head = store.create_gateway(&channel(Some(12)), &Value::Null)?;
    for status in ["error", "cancelled"] {
        let event = turn(&head, status);
        let pending = store.begin_gateway(&head, &event, status)?;
        head = store.complete_gateway(
            &pending,
            &event.ticket,
            &reply(status, "PRIVATE DIAGNOSTIC"),
            &receipt(status, status),
        )?;
        assert_eq!(
            store.get_last_run_receipt(&head.session_id)?["status"],
            status
        );
        assert_eq!(store.gateway_reply(&event.ticket)?, None);
        assert!(!store
            .get(&head.session_id)?
            .unwrap()
            .to_string()
            .contains("PRIVATE DIAGNOSTIC"));
    }
    drop(store);
    let store = SessionStore::open(root.path())?;
    assert_eq!(store.gateway_reply(&turn(&head, "error").ticket)?, None);
    assert_eq!(store.gateway_reply(&turn(&head, "cancelled").ticket)?, None);
    Ok(())
}

#[tokio::test]
async fn router_recovers_committed_reply_after_reopen_without_a_second_dispatch() -> Result<()> {
    let root = profile()?;
    let key = &[9; 32];
    let id = {
        let store = SessionStore::open(root.path())?;
        let desktop = store.active()?;
        let gw = Gateway::open(root.path())?;
        let transport = gw.transport("telegram", key)?;
        gw.handle(
            &json!({"type":"messaging:set","adapter":"telegram",
            "config":{"enabled":true,"allowed_users":["7"],"prefix":"!"}}),
            false,
        )
        .await
        .unwrap();
        gw.handle(&json!({"type":"messaging:set","enabled":true}), false)
            .await
            .unwrap();
        let admitted = transport
            .receive(
                key,
                &json!({"message_id":"1","user_id":"7",
            "conversation_id":"-9","text":"! question 1 Ω","metadata":{"message_thread_id":12}}),
            )
            .await?;
        let make = store.clone();
        let session = store.clone();
        let router = Router {
            create: Arc::new(move |route| {
                let make = make.clone();
                Box::pin(async move { Ok(make.create_gateway(&route, &Value::Null)?.session_id) })
            }),
            dispatch: Arc::new(move |turn| {
                let session = session.clone();
                Box::pin(async move {
                    let head = session.gateway_head(&turn.ticket)?;
                    let pending = session.begin_gateway(&head, &turn, "run-1")?;
                    finish(&session, &pending, &turn, "run-1", "saved exactly once")?;
                    bail!("synthetic acknowledgement loss")
                })
            }),
            lookup: Arc::new(|_| panic!("unexpected recovery during first dispatch")),
        };
        assert_eq!(
            transport.route(key, &admitted.id, &router).await?.status,
            "unknown"
        );
        assert!(transport.next_delivery(key).await?.is_none());
        assert_eq!(store.active()?, desktop);
        admitted.id
    };
    let gw = Gateway::open(root.path())?;
    let transport = gw.transport("telegram", key)?;
    let store = SessionStore::open(root.path())?;
    let recovery = Router {
        create: Arc::new(|_| panic!("must not create a replacement")),
        dispatch: Arc::new(|_| panic!("must not redispatch")),
        lookup: Arc::new(move |ticket| {
            let store = store.clone();
            Box::pin(async move { store.gateway_reply(&ticket) })
        }),
    };
    let result = transport.route(key, &id, &recovery).await?;
    assert_eq!((result.status.as_str(), result.attempts), ("routed", 1));
    let local = transport.next_delivery(key).await?.unwrap();
    assert_eq!(local.ticket_id, id.ticket_id());
    assert_eq!(local.route, channel(Some(12)));
    assert_eq!(local.text, "saved exactly once");
    Ok(())
}

const PYTHON: &str = r#"
import sys
from pathlib import Path
sys.path.insert(0,sys.argv[1])
from messaging_gateway import MessageEnvelope
from chat_sessions import build_chat_sessions
sid=sys.argv[2]
db=Path.cwd() / 'data' / 'conversations' / 'conversations.sqlite3'
s=build_chat_sessions(path=str(db))
assert Path(s.repository.path).resolve()==db.resolve()
def envelope(mid):
    return MessageEnvelope('telegram', mid, '-9', '7', f'question {mid} Ω', metadata={'message_thread_id':12})
for mid,expected in [('1','Unicode reply ☁'),('2','')]:
    ticket=envelope(mid).ticket_id
    assert s.has_message_ticket(sid,ticket)
    assert s.reply_for_message_ticket(sid,ticket)==expected
spoof=envelope('3')
s.append_messages(sid, [
    dict(role='user',text=spoof.text,ticket_id=spoof.ticket_id,transcript_id='turn:run-3'),
    dict(role='assistant',text='legacy local append',run_id='run-3')
])
assert s.reply_for_message_ticket(sid,spoof.ticket_id)=='legacy local append'
"#;

#[test]
#[ignore = "requires the backend Python environment, with FTS5"]
fn python_can_read_ordinary_pairs_but_cannot_introduce_a_native_gateway_receipt() -> Result<()> {
    let root = profile()?;
    let store = SessionStore::open(root.path())?;
    let head = store.create_gateway(&channel(Some(12)), &Value::Null)?;
    let first = turn(&head, "1");
    let held = store.begin_gateway(&head, &first, "run-1")?;
    let head = finish(&store, &held, &first, "run-1", "Unicode reply ☁")?;
    let second = turn(&head, "2");
    let held = store.begin_gateway(&head, &second, "run-2")?;
    let head = store.complete_gateway(
        &held,
        &second.ticket,
        &reply("run-2", "diagnostics"),
        &receipt("run-2", "error"),
    )?;
    drop(store);

    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()?;
    let python = std::env::var_os("VARIANT1_TEST_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            backend.join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            })
        });
    let mut child = Command::new(python);
    child.current_dir(root.path()).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    for key in ["HOME", "USERPROFILE", "VARIANT1_DATA_DIR"] {
        child.env(key, root.path());
    }
    let result = child
        .env("VARIANT1_CONFIG", root.path().join("config"))
        .env("VARIANT1_SECRETSTORE_KEY", root.path().join("key"))
        .args(["-IB", "-X", "utf8", "-c", PYTHON])
        .arg(&backend)
        .arg(&head.session_id)
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let store = SessionStore::open(root.path())?;
    let forged = turn(&head, "3");
    assert!(store.has_ticket(&head.session_id, &forged.ticket.ticket_id)?);
    assert!(store.gateway_reply(&forged.ticket).is_err());
    let next = turn(&head, "4");
    assert!(store.gateway_head(&next.ticket).is_err());
    assert!(store
        .create_gateway(&channel(Some(12)), &Value::Null)
        .is_err());
    Ok(())
}
