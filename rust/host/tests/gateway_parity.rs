use anyhow::Result;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use tempfile::tempdir;
use variant1_host::gateway::{Gateway, Router};

fn python(root: &Path, phase: &str) -> Result<Value> {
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
    child.current_dir(root).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    let out = child
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("VARIANT1_DATA_DIR", root)
        .env("VARIANT1_CONFIG", root.join("config"))
        .env("VARIANT1_SECRETSTORE_KEY", root.join("key"))
        .arg("-IB")
        .arg("-c")
        .arg(PY)
        .arg(&backend)
        .arg(phase)
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

const PY: &str = r#"
import json,sys,os
from pathlib import Path
sys.path.insert(0,sys.argv[1])
from messaging_gateway import MessageEnvelope, MessagingGateway
from messaging_gateway.catalog import definitions
root=Path(os.environ['VARIANT1_DATA_DIR'])
if sys.argv[2].startswith('credential-'):
    from messaging_gateway.credentials import MessagingCredentialStore
    store=MessagingCredentialStore(str(root/'config'/'messaging_credentials.json'))
    if sys.argv[2]=='credential-seed':
        store.set_token('discord','fixture-python')
        store.set('slack','SLACK_BOT_TOKEN','fixture-slack')
        store.set('ntfy','NTFY_TOKEN','fixture-optional')
    else:
        assert store.token('telegram')=='fixture-native'
        assert store.token('discord')=='fixture-python'
        assert store.get('slack','SLACK_APP_TOKEN')=='fixture-second'
        assert not store.token('ntfy')
    g=MessagingGateway(str(root/'config'/'messaging.json'),
        credential_required_getter=store.supports, credential_status_getter=store.configured,
        credential_fields_getter=store.credentials)
    print(json.dumps({r['id']:{k:r[k] for k in ('configured','configured_fields','credential_required','credential_configured')}
        for r in g.public_state()['adapters']}))
    sys.exit(0)
gateway=MessagingGateway(str(root/'config'/'messaging.json'))
def msg(message):
    return MessageEnvelope('telegram',message,'-9','7',' ! hello Ω ',metadata={'message_thread_id':9,'ratio':1.2e-7})
original=msg('1')
incoming=msg('2')
discord=MessageEnvelope('discord','74','90','7','! hello Ω',metadata={'guild_id':'8','attachment_count':0})
if sys.argv[2]=='seed':
    gateway.update(enabled=True)
    gateway.update(adapter='telegram',values={'enabled':True,'allowed_users':['7'],'prefix':'!'})
    gateway.update(adapter='discord',values={'enabled':True,'allowed_users':['7'],'prefix':'!','mention_only':True})
    first=gateway.ingress.admit(original,gateway.clean_text(original))
    gateway.ingress.set_adapter_cursor('telegram',10)
    print(json.dumps(dict(fingerprint=first.request_fingerprint,ticket=original.ticket_id,
        route=original.route_key,platforms=definitions())))
else:
    first=gateway.ingress.admit(original,'hello Ω')
    second=gateway.ingress.admit(incoming,'hello Ω')
    assert first.duplicate and second.duplicate
    assert gateway.ingress.admit(discord,'hello Ω').duplicate
    assert first.reply=='answer 🌎' and second.reply=='next'
    assert first.status==second.status=='routed'
    assert first.attempts==second.attempts==1
    assert gateway.ingress.adapter_cursor('telegram')==11
    assert gateway.session_id(original.route_key)=='pinned'
    import sqlite3
    from contextlib import closing
    assert gateway.ingress.pending_outbound(adapter='telegram')==[]
    for envelope in (original,incoming):
        assert gateway.ingress.outbound_delivery(envelope)==('',0)
    with closing(sqlite3.connect(gateway.ingress.path)) as db:
        rows=db.execute(
            "SELECT message_id,status,reply,confirmed_chars,attempts FROM messaging_outbox "
            "WHERE adapter='telegram' AND conversation_id='-9' ORDER BY message_id"
        ).fetchall()
    if sys.argv[2]=='uncertain':
        assert rows==[('1','unknown_effect',first.reply,0,0),('2','pending',second.reply,0,0)]
    else:
        assert rows==[('1','delivered',first.reply,len(first.reply),1),
                      ('2','delivered',second.reply,len(second.reply),1)]
    print(json.dumps(dict(cursor=gateway.ingress.adapter_cursor('telegram'))))
"#;

#[tokio::test]
#[ignore = "requires the Python backend environment"]
async fn python_and_native_share_identity_tickets_and_outbox_without_replaying_unconfirmed_delivery(
) -> Result<()> {
    let profile = tempdir()?;
    let prior = python(profile.path(), "seed")?;
    let gateway = Gateway::open(profile.path())?;
    let key = &[97; 32];
    let transport = gateway.transport("telegram", key)?;
    let discord = gateway.transport("discord", key)?;
    let received=discord.receive(key,&json!({"message_id":"74","conversation_id":"90","user_id":"7",
        "text":"! hello Ω","metadata":{"guild_id":"8","attachment_count":0,"mentioned":true,"reply_to_bot":false}})).await?;
    assert_eq!(received.status, "admitted");
    drop(discord);
    let state = gateway
        .handle(&json!({"type":"messaging:get"}), false)
        .await
        .unwrap();
    let defs = prior["platforms"].as_array().unwrap();
    let platform = state[0]["adapters"].as_array().unwrap();
    assert_eq!(defs.len(), platform.len());
    for (a, b) in defs.iter().zip(platform) {
        assert_eq!(a["id"], b["id"]);
        assert_eq!(a["name"], b["display_name"]);
        assert_eq!(a["fields"], b["fields"]);
    }
    let raw = |id: &str| {
        json!({"adapter":"telegram","message_id":id,"conversation_id":"-9","user_id":"7",
        "text":" ! hello Ω ","metadata":{"message_thread_id":9,"ratio":1.2e-7}})
    };
    let first = transport.receive(key, &raw("1")).await?;
    assert!(first.duplicate);
    assert_eq!(first.id.ticket_id(), prior["ticket"]);
    let second = transport
        .receive_with_cursor(key, &raw("2"), Some(11))
        .await?;
    assert!(!second.duplicate);
    let router = Router {
        create: Arc::new(move |route| {
            assert_eq!(route.key(), prior["route"]);
            Box::pin(async { Ok("pinned".to_owned()) })
        }),
        dispatch: Arc::new(|turn| {
            Box::pin(async move {
                assert_eq!(turn.text, "hello Ω");
                assert_eq!(turn.ticket.session_id, "pinned");
                Ok(if turn.ticket.message_id == "1" {
                    "answer 🌎"
                } else {
                    "next"
                }
                .into())
            })
        }),
        lookup: Arc::new(|_| panic!("not recovering")),
    };
    transport.route(key, &first.id, &router).await?;
    let held = transport.next_delivery(key).await?.unwrap();
    assert_eq!(held.id, first.id);
    transport.route(key, &second.id, &router).await?;
    drop((transport, gateway));
    assert_eq!(python(profile.path(), "uncertain")?["cursor"], 11);
    let fresh = Gateway::open(profile.path())?;
    let transport = fresh.transport("telegram", key)?;
    let pending = transport.next_delivery(key).await?.unwrap();
    assert_eq!(pending.id, second.id);
    transport.confirm(key, &pending, "proof-2").await?;
    transport.confirm(key, &pending, "proof-2").await?;
    transport.confirm(key, &held, "proof-1").await?;
    assert!(transport.next_delivery(key).await?.is_none());
    drop((transport, fresh));
    assert_eq!(python(profile.path(), "done")?["cursor"], 11);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the Python backend environment"]
async fn isolated_python_and_native_encrypted_credentials_and_catalog_readiness_match() -> Result<()>
{
    use variant1_host::{credentials::CredentialStore, gateway::MessagingCredentials};
    let root = tempdir()?;
    let first = python(root.path(), "credential-seed")?;
    let store = Arc::new(CredentialStore::open(&root.path().join("key"))?);
    let service = MessagingCredentials::open(root.path(), store)?;
    let gw = Gateway::open(root.path())?.with_credentials(service.operator())?;
    assert!(service.resolver()("discord")?.is_some_and(|s| s.as_str() == "fixture-python"));
    for phase in ["before", "after"] {
        let python = if phase == "before" {
            first.clone()
        } else {
            service.set("telegram", "", "fixture-native")?;
            service.set("slack", "SLACK_APP_TOKEN", "fixture-second")?;
            service.clear("ntfy", "NTFY_TOKEN")?;
            python(root.path(), "credential-check")?
        };
        let state = gw
            .handle(&json!({"type":"messaging:get"}), false)
            .await
            .unwrap();
        let adapters = state[0]["adapters"].as_array().unwrap();
        assert_eq!(adapters.len(), python.as_object().unwrap().len());
        for row in adapters {
            let name = row["id"].as_str().unwrap();
            for (k, v) in python[name].as_object().unwrap() {
                assert_eq!(row[k], *v, "{phase}: {name} {k}");
            }
        }
        assert!(!json!(state).to_string().contains("fixture-"));
    }
    Ok(())
}
