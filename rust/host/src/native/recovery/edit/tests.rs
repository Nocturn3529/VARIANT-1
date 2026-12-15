use super::*;
use std::fs;

fn stored(wait: &str) -> Value {
    let mut settings = json!({"provider_recovery":{"enabled":true}});
    settings["provider_recovery"]["max_wait_seconds"] = serde_json::from_str(wait).unwrap();
    settings
}

#[test]
fn saved_recovery_wait_must_be_displayable_without_rounding() {
    for wait in ["17", "17.0", "1e-05", "2.50", "0", "600"] {
        assert!(options::read(&stored(wait)).is_ok(), "{wait}");
    }
    for wait in ["17.00000000000000001", "1e-800", "600.00000000000000000002"] {
        assert!(options::read(&stored(wait)).is_err(), "{wait}");
    }
}

#[test]
fn reviewed_catalog_requires_the_same_listing_and_current_confirmation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let profile = temp.path();
    fs::create_dir(profile.join("config"))?;
    let source = profile.join("config/llm_config.json");
    let settings = json!({"mode":"cloud","cloud":{"provider":"hermes"},
        "action_surface":{"support_matrix":[
            {"profile":"trusted-local.v1","provider":"hermes","status":"developer"}]}});
    let original = serde_json::to_vec(&settings)?;
    fs::write(&source, &original)?;
    let catalog = Catalog::open_from(profile, profile, None)?;
    let recovery = Recovery::open(profile, catalog.settings_writer())?;
    let scope = Arc::new(());
    let id = "tencent/hy4-flash:free";
    let listing = || {
        catalog.finish_probe(
            catalog.begin_probe("hermes")?,
            vec![json!({"id":id,"supported_parameters":["reasoning"],
            "reasoning":{"mandatory":false,"default_enabled":true}})],
            &json!({"state":"service_ready"}),
            || true,
            None,
        )
    };
    let open = || {
        Edit::open(
            &recovery,
            &catalog,
            Arc::downgrade(&scope),
            "snapshot".to_owned(),
        )
    };
    let route = json!({"mode":"cloud","provider":"hermes","model":id,"reasoning_enabled":false});
    let confirm = |pending: Edit, connected: bool| {
        let mut draft = recovery.policy().config.clone();
        draft["fallback_routes"] = json!([route]);
        draft["enabled"] = json!(true);
        let message = json!({"type":"provider-recovery:confirm","request_id":"confirm",
            "edit_id":pending.id,"expected_revision":pending.revision,"config":draft,"approved":true});
        pending.confirm(&recovery, &catalog, &message, || connected)
    };
    let (prior, _) = open()?;
    assert!(!profile.join("config/llm_config.json.lock").exists());
    listing()?;
    assert!(confirm(prior, true).unwrap_err().is::<Conflict>());
    let (stale, view) = open()?;
    assert!(view["choices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["provider"] == "hermes"
            && row["model"] == id
            && row["reasoning_toggle"] == true));
    listing()?;
    assert!(confirm(stale, true).unwrap_err().is::<Conflict>());
    let (mut expired, _) = open()?;
    expired.expires = Instant::now();
    assert!(confirm(expired, true).unwrap_err().is::<Conflict>());
    assert!(confirm(open()?.0, false).unwrap_err().is::<Conflict>());
    assert_eq!(fs::read(&source)?, original);
    let saved = confirm(open()?.0, true)?;
    assert_eq!(saved["config"]["fallback_routes"], json!([route]));
    assert_eq!(saved["config"], recovery.policy().config);
    Ok(())
}
