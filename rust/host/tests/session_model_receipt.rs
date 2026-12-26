use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use tempfile::TempDir;
use variant1_host::{gateway::RouteKey, sessions::SessionStore};

const PRIVATE: &str = "_checked_model_v1";

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Result<Self> {
        ensure!(
            std::env::var_os("VARIANT1_CONVERSATION_DB").is_none(),
            "unset VARIANT1_CONVERSATION_DB"
        );
        Ok(Self(tempfile::tempdir()?))
    }

    fn open(&self) -> Result<SessionStore> {
        SessionStore::open(self.0.path())
    }

    fn key(&self) -> PathBuf {
        self.0
            .path()
            .join("data/conversations/.model-selection.key")
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(
            self.0
                .path()
                .join("data/conversations/conversations.sqlite3"),
        )?)
    }

    fn raw(&self, id: &str) -> Result<String> {
        Ok(self.db()?.query_row(
            "SELECT state_json FROM conversation_session_state WHERE runtime_chat_id=?",
            [id],
            |row| row.get(0),
        )?)
    }

    fn replace(&self, id: &str, data: &str) -> Result<()> {
        assert_eq!(
            self.db()?.execute(
                "UPDATE conversation_session_state SET state_json=? WHERE runtime_chat_id=?",
                params![data, id]
            )?,
            1
        );
        Ok(())
    }

    fn signed(&self) -> Result<String> {
        let store = self.open()?;
        let head = store.create("", "checked")?;
        store.set_model_route_checked(&head.session_id, &route(), Some(&evidence()))?;
        Ok(head.session_id)
    }
}

fn route() -> Value {
    json!({"mode":"cloud","provider":"openai","model":"example-rack","reasoning_effort":"high"})
}

fn evidence() -> Value {
    json!({"provider_stamp":"ab".repeat(32),"detail":{"id":"example-rack","context_length":39000}})
}

#[test]
fn checked_choice_is_private_and_survives_other_metadata_and_reopening() -> Result<()> {
    let profile = Fixture::new()?;
    let store = profile.open()?;
    let head = store.create("", "checked")?;
    let sid = &head.session_id;
    assert!(store.model_receipt(sid, &route())?.is_none());
    assert!(!profile.key().exists());
    store.set_model_route_checked(sid, &route(), Some(&evidence()))?;
    assert_eq!(profile.key().metadata()?.len(), 32);
    assert_eq!(store.model_route(sid)?, Some(route()));
    assert_eq!(store.model_receipt(sid, &route())?, Some(evidence()));
    store.append(
        &head,
        &[json!({"role":"user","text":"hello","ticket_id":"one"})],
    )?;
    store.set_project_snapshot(sid, profile.0.path().to_str())?;
    for public in [
        store.get(sid)?.unwrap(),
        store.get_session_metadata(sid)?.unwrap(),
        json!(store.list()?),
        json!(store.list_session_metadata()?),
        store.model_route(sid)?.unwrap(),
    ] {
        let text = public.to_string();
        assert!(!text.contains(PRIVATE));
        assert!(!text.contains("provider_stamp"));
        assert!(!text.contains("context_length"));
    }
    drop(store);
    let mut state: Value = serde_json::from_str(&profile.raw(sid)?)?;
    assert!(state[PRIVATE].is_string());
    assert_eq!(state["model_route"].as_object().unwrap().len(), 5);
    state["other"] = json!({"enabled":false});
    profile.replace(sid, &serde_json::to_string_pretty(&state)?)?;
    let store = profile.open()?;
    assert_eq!(store.model_receipt(sid, &route())?, Some(evidence()));
    let mut changed = route();
    changed["reasoning_effort"] = "low".into();
    assert!(store.model_receipt(sid, &changed)?.is_none());
    store.set_model_route(sid, &route())?;
    assert_eq!(store.model_route(sid)?, Some(route()));
    assert!(store.model_receipt(sid, &route())?.is_none());
    drop(store);
    let state: Value = serde_json::from_str(&profile.raw(sid)?)?;
    assert!(state.get(PRIVATE).is_none());
    assert_eq!(state["other"]["enabled"], false);
    Ok(())
}

#[test]
fn malformed_selections_and_gateway_requests_cannot_create_authority() -> Result<()> {
    let profile = Fixture::new()?;
    let store = profile.open()?;
    let sid = store.create("", "ordinary")?.session_id;
    let legacy = json!({"mode":"cloud","provider":"demo","model":"existing"});
    store.set_model_route(&sid, &legacy)?;
    for (name, value) in [
        ("account_id", json!("account")),
        ("credential_id", json!("credential")),
        ("provider", json!("p".repeat(81))),
        ("provider", json!("")),
        ("model", json!("m".repeat(301))),
        ("model", json!(" example-rack")),
        ("model", json!("a\u{0000}b")),
        ("mode", json!("local")),
        ("reasoning_effort", json!("HIGH")),
        ("reasoning_enabled", json!(true)),
        ("reasoning_enabled", json!("true")),
        ("updated_at", json!(1.0)),
        (PRIVATE, json!("untrusted")),
    ] {
        let mut bad = route();
        bad[name] = value;
        assert!(
            store
                .set_model_route_checked(&sid, &bad, Some(&evidence()))
                .is_err(),
            "{name}"
        );
        assert!(store.model_receipt(&sid, &bad)?.is_none());
    }
    let mut huge = evidence();
    huge["detail"]["id"] = "x".repeat(16384).into();
    let mut extra = evidence();
    extra["raw"] = true.into();
    for bad in [
        json!({}),
        json!(false),
        huge,
        extra,
        json!({"provider_stamp":"ab".repeat(31),"detail":{}}),
        json!({"provider_stamp":"AB".repeat(32),"detail":{}}),
        json!({"provider_stamp":"ab".repeat(32),"detail":false}),
    ] {
        assert!(store
            .set_model_route_checked(&sid, &route(), Some(&bad))
            .is_err());
    }
    let gateway = store.create_gateway(
        &RouteKey {
            adapter: "telegram".into(),
            conversation_id: "-9".into(),
            message_thread_id: None,
        },
        &legacy,
    )?;
    for id in [gateway.session_id, "missing".into(), format!(" {sid} ")] {
        assert!(store
            .set_model_route_checked(&id, &route(), Some(&evidence()))
            .is_err());
    }
    assert!(!profile.key().exists());
    assert_eq!(store.model_route(&sid)?, Some(legacy));
    Ok(())
}

#[test]
fn branch_profile_and_exact_saved_timestamp_are_part_of_the_proof() -> Result<()> {
    let first = Fixture::new()?;
    let sid = first.signed()?;
    let second = Fixture::new()?;
    assert_eq!(sid, second.signed()?);
    let original = first.raw(&sid)?;
    second.replace(&sid, &original)?;
    assert!(second.open()?.model_receipt(&sid, &route())?.is_none());
    let other = first
        .open()?
        .create_with_default("", "other", &route())?
        .session_id;
    first.replace(&other, &original)?;
    assert!(first.open()?.model_receipt(&other, &route())?.is_none());
    let original_value: Value = serde_json::from_str(&original)?;
    let mut damaged = original_value.clone();
    damaged["model_route"]["updated_at"] = 1.0.into();
    let mut tampered = original_value.clone();
    let token = tampered[PRIVATE].as_str().unwrap();
    tampered[PRIVATE] = format!(
        "{}{}",
        if token.starts_with('a') { "b" } else { "a" },
        &token[1..]
    )
    .into();
    let mut pinned = original_value.clone();
    pinned["model_route"]["credential_id"] = "other".into();
    let mut remapped = original_value.clone();
    remapped["model_route"]["model"] = "another".into();
    let duplicate = original.replacen(
        "\"model_route\":{",
        "\"model_route\":{\"model\":\"other\",",
        1,
    );
    assert_ne!(duplicate, original);
    for changed in [
        damaged.to_string(),
        pinned.to_string(),
        tampered.to_string(),
        duplicate,
        format!(r#"{{"{PRIVATE}":"old",{}"#, &original[1..]),
        format!(r#"{{"model_route":{{}},{}"#, &original[1..]),
        remapped.to_string(),
    ] {
        first.replace(&sid, &changed)?;
        let store = first.open()?;
        assert!(store.model_receipt(&sid, &route())?.is_none());
        if let Some(route) = store.model_route(&sid).ok().flatten() {
            assert!(store.model_receipt(&sid, &route)?.is_none());
        }
    }
    first.replace(&sid, &original)?;
    let store = first.open()?;
    assert_eq!(store.model_receipt(&sid, &route())?, Some(evidence()));
    let changed = json!({"mode":"cloud","provider":"openai","model":"example-rack","reasoning_enabled":false});
    store.set_model_route_checked(&sid, &changed, Some(&evidence()))?;
    assert_eq!(store.model_receipt(&sid, &changed)?, Some(evidence()));
    store.set_model_route_checked(&sid, &changed, None)?;
    assert!(store.model_receipt(&sid, &changed)?.is_none());
    Ok(())
}

#[test]
fn database_damage_or_rejection_rolls_back_both_route_and_receipt() -> Result<()> {
    let profile = Fixture::new()?;
    let sid = profile.signed()?;
    let original = profile.raw(&sid)?;
    let mut updated = route();
    updated["reasoning_effort"] = "low".into();
    for statement in [
        "SELECT RAISE(ABORT,'test refusal')",
        "UPDATE conversation_session_state SET state_json=json_remove(state_json,'$._checked_model_v1') WHERE runtime_chat_id=NEW.runtime_chat_id"
    ] {
        profile.db()?.execute_batch(&format!("CREATE TRIGGER interrupt AFTER UPDATE ON conversation_session_state BEGIN {statement}; END;"))?;
        let store=profile.open()?;
        assert!(store.set_model_route_checked(&sid,&updated,Some(&evidence())).is_err());
        assert_eq!(store.model_route(&sid)?,Some(route()));
        assert_eq!(store.model_receipt(&sid,&route())?,Some(evidence()));
        drop(store);
        assert_eq!(profile.raw(&sid)?,original);
        profile.db()?.execute_batch("DROP TRIGGER interrupt")?;
    }
    Ok(())
}

#[test]
fn missing_or_unusable_keys_never_get_created_or_replaced_by_a_read() -> Result<()> {
    let profile = Fixture::new()?;
    let sid = profile.signed()?;
    let key = profile.key();
    let saved = key.with_file_name("saved.key");
    fs::rename(&key, &saved)?;
    let store = profile.open()?;
    assert!(store.model_receipt(&sid, &route())?.is_none());
    assert!(!key.exists());
    fs::write(&key, b"broken")?;
    assert!(store.model_receipt(&sid, &route())?.is_none());
    assert!(store
        .set_model_route_checked(&sid, &route(), Some(&evidence()))
        .is_err());
    assert_eq!(fs::read(&key)?, b"broken");
    fs::remove_file(&key)?;
    fs::hard_link(&saved, &key)?;
    assert!(store.model_receipt(&sid, &route())?.is_none());
    fs::remove_file(&key)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        symlink(&saved, &key)?;
        assert!(store.model_receipt(&sid, &route())?.is_none());
        assert!(store
            .set_model_route_checked(&sid, &route(), Some(&evidence()))
            .is_err());
        fs::remove_file(&key)?;
        fs::set_permissions(&saved, fs::Permissions::from_mode(0o644))?;
        fs::rename(&saved, &key)?;
        assert!(store.model_receipt(&sid, &route())?.is_none());
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    fs::rename(&saved, &key)?;
    assert_eq!(store.model_receipt(&sid, &route())?, Some(evidence()));
    Ok(())
}

#[test]
fn a_damaged_optional_receipt_never_replays_a_choice_or_overwrites_the_valid_neighbor() -> Result<()>
{
    let profile = Fixture::new()?;
    let first = profile.signed()?;
    let neighbor = {
        let store = profile.open()?;
        let id = store.create("", "neighbor")?.session_id;
        store.set_model_route_checked(&id, &route(), Some(&evidence()))?;
        id
    };
    let pristine = profile.raw(&first)?;
    let other = profile.raw(&neighbor)?;
    let mut broken: Value = serde_json::from_str(&pristine)?;
    broken[PRIVATE] = "invalid".into();
    let damaged = broken.to_string();
    profile.replace(&first, &damaged)?;
    for _ in 0..2 {
        let store = profile.open()?;
        assert_eq!(store.model_route(&first)?, Some(route()));
        assert!(store.model_receipt(&first, &route())?.is_none());
        assert_eq!(store.model_receipt(&neighbor, &route())?, Some(evidence()));
        drop(store);
        assert_eq!(profile.raw(&first)?, damaged);
        assert_eq!(profile.raw(&neighbor)?, other);
    }
    profile.replace(&first, &pristine)?;
    assert_eq!(
        profile.open()?.model_receipt(&first, &route())?,
        Some(evidence())
    );
    Ok(())
}
