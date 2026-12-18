use super::*;

const REPO: &str = "sample/project";
const REV: &str = "1234567890abcdef1234567890abcdef12345678";
const FILE: &str = "model.gguf";

fn download(state: &mut HubReviews) -> Result<Value> {
    let files = json!({"repo":REPO,"revision":REV,
        "files":[{"path":FILE,"projector":false,"bytes":1024,"sha256":""}],
        "variants":[{"label":FILE,"paths":[FILE],"bytes":1024,"complete":true,"projector":false}]});
    let receipt = state.files(files)?;
    Ok(
        json!({"type":"local-models:review","request_id":"one","action":{
        "operation":"download","origin":hub::ORIGIN,"credential":"anonymous","credential_revision":"",
        "repo":REPO,"revision":REV,"paths":[FILE],"catalog_id":receipt["catalog_id"]}}),
    )
}

fn confirmation(proof: &Value) -> Value {
    json!({"type":"local-models:confirm","request_id":"two","action":proof["action"],
        "approved":true,"review_id":proof["review_id"]})
}

#[test]
fn manifests_match_the_exact_listing_and_are_consumed_on_any_attempt() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let engine = LocalEngine::unavailable(tmp.path())?;
    let mut state = HubReviews::default();
    let mut snapshot = engine.library_snapshot()?;
    state.inventory(
        &mut snapshot,
        engine.hub_generation(),
        "binding".into(),
        None,
    );
    let ask = download(&mut state)?;
    for (name, field) in [
        ("repo", json!("other/project")),
        ("revision", json!("main")),
        ("catalog_id", json!("stale")),
        ("paths", json!([FILE, FILE])),
        ("paths", json!(["another.gguf"])),
        ("paths", json!([])),
    ] {
        let mut changed = ask.clone();
        changed["action"][name] = field;
        assert!(state.prepare(&engine, &changed).is_err());
    }
    let proof = state.prepare(&engine, &ask)?;
    assert_eq!(
        proof["manifest"],
        json!({"total_bytes":1024,"files":[
            {"path":FILE,"bytes":1024,"projector":false,"sha256":""}
        ]})
    );
    let confirm = confirmation(&proof);
    let mut wrong = confirm.clone();
    wrong["action"]["credential"] = "saved".into();
    assert!(state.take(&engine, &wrong).is_err());
    assert!(state.take(&engine, &confirm).is_err());
    let confirm = confirmation(&state.prepare(&engine, &ask)?);
    let verified = state.take(&engine, &confirm)?;
    assert_eq!(verified.manifest, proof["manifest"]);
    assert!(state.take(&engine, &confirm).is_err());
    assert_eq!(engine.library_snapshot()?["jobs"], json!([]));
    Ok(())
}

#[test]
fn expired_catalog_or_review_and_replaced_engine_are_rejected() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let engine = LocalEngine::unavailable(tmp.path())?;
    let mut state = HubReviews::default();
    let mut snapshot = engine.library_snapshot()?;
    state.inventory(
        &mut snapshot,
        engine.hub_generation(),
        "binding".into(),
        None,
    );
    let ask = download(&mut state)?;
    let confirm = confirmation(&state.prepare(&engine, &ask)?);
    state.pending.as_mut().unwrap().expires = Instant::now();
    assert!(state.take(&engine, &confirm).is_err());
    let confirm = confirmation(&state.prepare(&engine, &ask)?);
    state.listing.as_mut().unwrap().expires = Instant::now();
    assert!(state.take(&engine, &confirm).is_err());
    assert!(state.prepare(&engine, &ask).is_err());
    let ask = download(&mut state)?;
    let confirm = confirmation(&state.prepare(&engine, &ask)?);
    state.inventory.as_mut().unwrap().generation += 1;
    assert!(state.take(&engine, &confirm).is_err());
    assert!(state.prepare(&engine, &ask).is_err());
    assert_eq!(engine.library_snapshot()?["jobs"], json!([]));
    Ok(())
}
