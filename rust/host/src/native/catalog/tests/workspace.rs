use super::{choose, prepare, Protected, FIRST, SECOND};
use anyhow::Result;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use variant1_host::credentials::subscription::{CHATGPT, WORKSPACE};

const MODEL: &str = "gpt-example";

fn old_workspace(f: &Protected) -> Value {
    let model = "kimi-k3.1-pro";
    let mut settings = f.settings(WORKSPACE, model);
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
        "workspace_models":[{"id":model,"context_length":65536}]
    });
    settings
}

#[test]
fn a_retired_workspace_grant_stays_saved_but_cannot_bind_a_chat_or_discover_models() -> Result<()> {
    let f = Protected::new();
    let settings = old_workspace(&f);
    let store = f.profile.sessions();
    let chat = store.create("", "owner")?.session_id;
    let catalog = f.open(&settings);
    assert!(catalog.snapshot().binding(&chat, WORKSPACE).is_none());
    assert!(catalog.new_chat_route().is_null());
    assert!(catalog
        .save_session(&store, &chat, &choose(WORKSPACE, "kimi-k3.1-pro"))
        .is_err());
    assert!(catalog.subscription_check(&settings, WORKSPACE).is_err());
    assert_eq!(f.profile.get(), settings);
    Ok(())
}

// Exercise the persisted grant format through the public host API. The library
// test issuer isn't linked into this separate binary test target.
fn sign(f: &Protected, row: &mut Value) {
    let mut binding = Sha256::new();
    let registration = &row["registrations"][0];
    for field in [
        &registration["subject"],
        &registration["client_id"],
        &row["scope"],
        &row["native_login"],
        &row["access_token"],
        &row["refresh_token"],
        &row["id_token"],
    ] {
        binding.update(field.as_str().unwrap().as_bytes());
        binding.update([0]);
    }
    binding.update(row["expires_at"].as_u64().unwrap().to_be_bytes());
    binding.update([0]);
    let mut models = row["workspace_models"].clone();
    models.sort_all_objects();
    binding.update(serde_json::to_vec(&models).unwrap());
    row["grant_proof"] = f
        .store
        .seal(&format!(
            "variant1.chatgpt.grant.v1:{:x}",
            binding.finalize()
        ))
        .unwrap()
        .encoded()
        .into();
}

fn settings(f: &Protected) -> Value {
    let mut settings = f.settings(CHATGPT, MODEL);
    let cloud = &mut settings["cloud"];
    cloud["keys"] = json!({});
    let subject = "af".repeat(32);
    let client = "oaiapp_test";
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(format!(
            "variant1.chatgpt.registration.v1\0{client}\0{subject}"
        ))
    );
    let item = json!({"client_id":client,"subject":subject,"id": &fingerprint[..16],
       "proof":f.store.seal(&format!("variant1.chatgpt.client.v1:{fingerprint}")).unwrap().encoded()});
    let mut row = json!({"provider":CHATGPT,"auth_flow":"pkce","registration_id":item["id"],"registrations":[item],
        "scope":"openid offline_access resource.invoke chatgpt.tokens.use.direct",
        "managed_external":false,"token_type":"Bearer","expires_at":4_102_444_800u64,
        "access_token":f.store.seal(FIRST).unwrap().encoded(),
        "refresh_token":f.store.seal(SECOND).unwrap().encoded(),
        "id_token":f.store.seal("synthetic-identity").unwrap().encoded(),
        "native_login":"00".repeat(32),
        "workspace_models":[{"id":MODEL,"label":"GPT Example","context_length":65536}]
    });
    sign(f, &mut row);
    cloud["oauth"][CHATGPT] = row;
    settings
}

#[tokio::test]
async fn only_the_reviewed_chat_keeps_its_live_plan_through_refresh_and_restart() -> Result<()> {
    let f = Protected::new();
    let store = f.profile.sessions();
    let a = store.create("", "owner")?.session_id;
    let b = store.create("", "other")?.session_id;
    let catalog = f.open(&settings(&f));
    let mut choice = choose(CHATGPT, MODEL);
    assert!(catalog.save_session(&store, &a, &choice).is_err());
    choice["expected_account_binding"] = catalog.snapshot().binding(&b, CHATGPT).unwrap().into();
    assert!(catalog.save_session(&store, &a, &choice).is_err());
    choice["expected_account_binding"] = catalog.snapshot().binding(&a, CHATGPT).unwrap().into();
    assert!(catalog.new_chat_route().is_null());
    let route = catalog.save_session(&store, &a, &choice)?;
    let verified = store.model_receipt(&a, &route)?.unwrap();
    assert_eq!(verified["detail"]["id"], MODEL);
    assert!(!verified.to_string().contains("oaiapp_test"));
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
        let record = &mut next["cloud"]["oauth"][CHATGPT];
        record["access_token"] = f.store.seal("renewed-test-token")?.encoded().into();
        record["refresh_token"] = f.store.seal("renewed-test-refresh")?.encoded().into();
        sign(&f, record);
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
    assert_eq!(request.url, "https://api.openai.com/v1/responses");
    drop(catalog);
    let saved = f.profile.get();
    let reopened = f.open(&saved);
    assert!(reopened.pin(Some((&store, &a)), &route).is_ok());
    drop(reopened);
    for (field, other) in [
        ("registration_id", json!("ab".repeat(8))),
        ("grant_proof", json!("invalid")),
        ("native_login", json!("fe".repeat(32))),
    ] {
        let mut changed = saved.clone();
        changed["cloud"]["oauth"][CHATGPT][field] = other;
        let replaced = f.open(&changed);
        assert!(replaced.pin(Some((&store, &a)), &route).is_err());
        assert!(replaced.save_session(&store, &a, &route).is_err());
        assert_eq!(store.model_receipt(&a, &route)?.as_ref(), Some(&verified));
    }
    Ok(())
}

#[test]
fn verified_chatgpt_list_changes_expire_old_models_and_survive_restart() -> Result<()> {
    let f = Protected::new();
    let store = f.profile.sessions();
    let chat = store.create("", "reviewed")?.session_id;
    let mut initial = settings(&f);
    initial["cloud"]["provider_options"] = json!({});
    initial["action_surface"]["support_matrix"] = json!([]);
    let catalog = f.open(&initial);
    let mut request = choose(CHATGPT, MODEL);
    request["expected_account_binding"] =
        catalog.snapshot().binding(&chat, CHATGPT).unwrap().into();
    let route = catalog.save_session(&store, &chat, &request)?;
    let original = catalog.pin(Some((&store, &chat)), &route)?;
    let next = vec![json!({"id":"gpt-updated","label":"GPT Updated","context_length":123456})];
    let ready = json!({"state":"ready"});
    let denied = json!({"state":"unavailable"});
    let old = catalog.begin_probe(CHATGPT)?;
    let active = catalog.begin_probe(CHATGPT)?;
    assert!(catalog
        .finish_probe(old, next.clone(), &ready, || true, Some(&store))
        .is_err());
    assert!(catalog
        .finish_probe(active, next.clone(), &ready, || false, Some(&store))
        .is_err());
    let malformed = vec![json!({"id":"gpt-updated","unknown":"excluded"})];
    assert!(catalog
        .finish_probe(
            catalog.begin_probe(CHATGPT)?,
            malformed,
            &ready,
            || true,
            Some(&store)
        )
        .is_err());
    assert_eq!(f.profile.get(), initial);
    catalog.pinned(&original, &route, &chat)?;
    catalog.finish_probe(
        catalog.begin_probe(CHATGPT)?,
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
        saved["cloud"]["oauth"][CHATGPT]["workspace_models"],
        json!(next)
    );
    let checked = f.open(&saved);
    request["model"] = "gpt-updated".into();
    assert!(checked.save_session(&store, &chat, &request).is_err());
    request["expected_account_binding"] =
        checked.snapshot().binding(&chat, CHATGPT).unwrap().into();
    let new = checked.save_session(&store, &chat, &request)?;
    assert!(checked.pin(Some((&store, &chat)), &new).is_ok());
    checked.finish_probe(
        checked.begin_probe(CHATGPT)?,
        vec![],
        &denied,
        || true,
        None,
    )?;
    assert!(checked.pin(Some((&store, &chat)), &new).is_ok());
    checked.finish_probe(
        checked.begin_probe(CHATGPT)?,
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
        closed.begin_probe(CHATGPT)?,
        next,
        &ready,
        || true,
        Some(&store),
    )?;
    assert!(closed.snapshot().resolve(&new).is_some());
    assert!(closed.pin(Some((&store, &chat)), &new).is_err());
    Ok(())
}
