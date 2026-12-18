use super::{choose, prepare, Protected, FIRST, SECOND};
use anyhow::Result;
use serde_json::{json, Value};
use variant1_host::credentials::subscription::WORKSPACE;

const MODEL: &str = "kimi-k3.1-pro";

fn settings(f: &Protected) -> Value {
    let mut settings = f.settings(WORKSPACE, MODEL);
    let cloud = &mut settings["cloud"];
    cloud["keys"] = json!({});
    cloud["fallback_chain"] = json!([WORKSPACE]);
    cloud["credential_revisions"][WORKSPACE] = json!(45);
    cloud["oauth"][WORKSPACE] = json!({
        "provider":WORKSPACE,"client_id":"opencode-console-cli","auth_flow":"device_code",
        "managed_external":false,"token_type":"Bearer","expires_at":4_102_444_800u64,
        "access_token":f.store.seal(FIRST).unwrap().encoded(),
        "refresh_token":f.store.seal(SECOND).unwrap().encoded(),
        "native_login":"00".repeat(32),"subject":"af".repeat(32),"org_id":"org-private",
        "workspace_models":[{"id":MODEL,"context_length":65536}]
    });
    settings
}

#[tokio::test]
async fn only_the_reviewed_chat_keeps_its_live_workspace_through_refresh_and_restart() -> Result<()>
{
    let f = Protected::new();
    let store = f.profile.sessions();
    let a = store.create("", "owner")?.session_id;
    let b = store.create("", "other")?.session_id;
    let catalog = f.open(&settings(&f));
    let mut choice = choose(WORKSPACE, MODEL);
    assert!(catalog.save_session(&store, &a, &choice).is_err());
    choice["expected_account_binding"] = catalog.snapshot().binding(&b, WORKSPACE).unwrap().into();
    assert!(catalog.save_session(&store, &a, &choice).is_err());
    choice["expected_account_binding"] = catalog.snapshot().binding(&a, WORKSPACE).unwrap().into();
    assert!(catalog.new_chat_route().is_null());
    let route = catalog.save_session(&store, &a, &choice)?;
    let verified = store.model_receipt(&a, &route)?.unwrap();
    assert_eq!(verified["detail"]["id"], MODEL);
    assert!(!verified.to_string().contains("org-private"));
    store.set_model_route(&b, &route)?;
    assert!(catalog.pin(Some((&store, &b)), &route).is_err());
    assert!(catalog.pin(None, &route).is_err());
    let pin = catalog.pin(Some((&store, &a)), &route)?;
    assert!(catalog.pinned(&pin, &route, &b).is_err());
    let old = catalog
        .pinned(&pin, &route, &a)?
        .request_profile(&route, &a)
        .await?;
    catalog.update_cloud(|next| {
        let record = &mut next["cloud"]["oauth"][WORKSPACE];
        record["access_token"] = f.store.seal("renewed-test-token")?.encoded().into();
        record["refresh_token"] = f.store.seal("renewed-test-refresh")?.encoded().into();
        Ok(())
    })?;
    assert!(prepare(&old).is_err());
    let current = catalog
        .pinned(&pin, &route, &a)?
        .request_profile(&route, &a)
        .await?;
    let request = prepare(&current)?;
    assert_eq!(
        request.headers["authorization"],
        "Bearer renewed-test-token"
    );
    assert_eq!(
        request.url,
        "https://opencode.ai/inference/go/openai/v1/chat/completions"
    );
    drop(catalog);
    let saved = f.profile.get();
    let reopened = f.open(&saved);
    assert!(reopened.pin(Some((&store, &a)), &route).is_ok());
    drop(reopened);
    for (field, other) in [
        ("org_id", json!("org-foreign")),
        ("subject", json!("ab".repeat(32))),
        ("native_login", json!("fe".repeat(32))),
    ] {
        let mut changed = saved.clone();
        changed["cloud"]["oauth"][WORKSPACE][field] = other;
        let replaced = f.open(&changed);
        assert!(replaced.pin(Some((&store, &a)), &route).is_err());
        assert!(replaced.save_session(&store, &a, &route).is_err());
        assert_eq!(store.model_receipt(&a, &route)?.as_ref(), Some(&verified));
    }
    Ok(())
}

#[test]
fn verified_workspace_list_changes_expire_old_models_and_survive_restart() -> Result<()> {
    let f = Protected::new();
    let store = f.profile.sessions();
    let chat = store.create("", "reviewed")?.session_id;
    let mut initial = settings(&f);
    initial["cloud"]["provider_options"] = json!({});
    initial["action_surface"]["support_matrix"] = json!([]);
    let catalog = f.open(&initial);
    let mut request = choose(WORKSPACE, MODEL);
    request["expected_account_binding"] =
        catalog.snapshot().binding(&chat, WORKSPACE).unwrap().into();
    let route = catalog.save_session(&store, &chat, &request)?;
    let original = catalog.pin(Some((&store, &chat)), &route)?;
    let next = vec![json!({"id":"glm-5.4","context_length":123456})];
    let ready = json!({"state":"ready"});
    let denied = json!({"state":"unavailable"});
    let old = catalog.begin_probe(WORKSPACE)?;
    let active = catalog.begin_probe(WORKSPACE)?;
    assert!(catalog
        .finish_probe(old, next.clone(), &ready, || true, Some(&store))
        .is_err());
    assert!(catalog
        .finish_probe(active, next.clone(), &ready, || false, Some(&store))
        .is_err());
    let malformed = vec![json!({"id":"glm-5.4","unknown":"excluded"})];
    assert!(catalog
        .finish_probe(
            catalog.begin_probe(WORKSPACE)?,
            malformed,
            &ready,
            || true,
            Some(&store)
        )
        .is_err());
    assert_eq!(f.profile.get(), initial);
    catalog.pinned(&original, &route, &chat)?;
    catalog.finish_probe(
        catalog.begin_probe(WORKSPACE)?,
        next.clone(),
        &ready,
        || true,
        Some(&store),
    )?;
    assert!(catalog.pinned(&original, &route, &chat).is_err());
    assert!(store.model_receipt(&chat, &route)?.is_none());
    assert!(catalog.pin(Some((&store, &chat)), &route).is_err());
    drop(catalog);
    let saved = f.profile.get();
    assert_eq!(
        saved["cloud"]["oauth"][WORKSPACE]["workspace_models"],
        json!(next)
    );
    let checked = f.open(&saved);
    request["model"] = "glm-5.4".into();
    assert!(checked.save_session(&store, &chat, &request).is_err());
    request["expected_account_binding"] =
        checked.snapshot().binding(&chat, WORKSPACE).unwrap().into();
    let new = checked.save_session(&store, &chat, &request)?;
    assert!(checked.pin(Some((&store, &chat)), &new).is_ok());
    checked.finish_probe(
        checked.begin_probe(WORKSPACE)?,
        vec![],
        &denied,
        || true,
        None,
    )?;
    assert!(checked.pin(Some((&store, &chat)), &new).is_ok());
    checked.finish_probe(
        checked.begin_probe(WORKSPACE)?,
        vec![],
        &denied,
        || true,
        Some(&store),
    )?;
    assert!(checked.pin(Some((&store, &chat)), &new).is_err());
    drop(checked);
    let closed = f.open(&f.profile.get());
    assert!(closed.snapshot().resolve(&new).is_none());
    closed.finish_probe(
        closed.begin_probe(WORKSPACE)?,
        next,
        &ready,
        || true,
        Some(&store),
    )?;
    assert!(closed.snapshot().resolve(&new).is_some());
    assert!(closed.pin(Some((&store, &chat)), &new).is_err());
    Ok(())
}
