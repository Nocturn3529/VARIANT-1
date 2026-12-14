use super::*;

const MODEL: &str = "gemma4:31b-cloud";
const ID: &str = "ollama";
fn publish(catalog: &Catalog, status: &str, rows: Vec<Value>) -> Result<()> {
    catalog.finish_probe(
        catalog.begin_probe(ID)?,
        rows,
        &json!({"state":status}),
        || true,
        None,
    )
}

#[test]
fn desktop_requires_a_current_service_check_and_can_revoke_a_checked_default() -> Result<()> {
    let profile = Fixture::new();
    let catalog = profile.open();
    let request = choose(ID, MODEL);
    assert!(catalog.save_default(&request).is_err());
    let rows = || vec![json!({"id":MODEL})];
    let first = catalog.begin_probe(ID)?;
    publish(&catalog, "ready", rows())?;
    assert!(catalog
        .finish_probe(
            first,
            rows(),
            &json!({"state":"service_ready"}),
            || true,
            None
        )
        .is_err());
    assert!(catalog.save_default(&request).is_err());
    publish(&catalog, "service_ready", rows())?;
    let route = catalog.save_default(&request).unwrap();
    assert_eq!(route["provider"], ID);
    assert_eq!(catalog.default_route()["model"], MODEL);
    let normalized = catalog.default_route();
    let pin = catalog.pin(None, &normalized)?;
    catalog.update_cloud(|doc| {
        doc["cloud"]["provider_options"]["openai"]["enabled"] = false.into();
        Ok(())
    })?;
    assert_eq!(catalog.default_route(), normalized);
    assert!(catalog.pinned(&pin, &normalized, "alpha").is_ok());
    publish(&catalog, "unavailable", vec![])?;
    assert!(catalog.default_route().is_null());
    assert!(catalog.pinned(&pin, &normalized, "alpha").is_err());
    assert_eq!(profile.get()["cloud"]["provider"], ID);
    let fresh = profile.open();
    assert!(fresh.default_route().is_null());
    publish(&fresh, "service_ready", rows())?;
    assert_eq!(fresh.default_route(), normalized);
    Ok(())
}

#[test]
fn restored_helper_tag_is_scoped_to_the_saved_chat_and_requires_the_same_policy() -> Result<()> {
    for restricted in [false, true] {
        let profile = Fixture::new();
        let mut settings = profile.get();
        if restricted {
            settings["cloud"]["provider_options"][ID] = json!({"models":[MODEL]});
            profile.put(&settings);
        }
        let store = profile.sessions();
        let owner = store.create("", "one")?.session_id;
        let other = store.create("", "two")?.session_id;
        let catalog = profile.open();
        let request = choose(ID, MODEL);
        publish(&catalog, "service_ready", vec![json!({"id":MODEL})])?;
        let route = catalog.save_session(&store, &owner, &request)?;
        assert!(store.model_receipt(&owner, &route)?.is_some());
        drop(catalog);
        let fresh = profile.open();
        assert!(fresh.profile_for(&route).is_none());
        let pin = fresh.pin(Some((&store, &owner)), &route)?;
        assert!(fresh.pinned(&pin, &route, &owner).is_ok());
        assert!(fresh.pinned(&pin, &route, &other).is_err());
        assert!(fresh.pin(Some((&store, &other)), &route).is_err());
        assert!(fresh.pin(None, &route).is_err());
        publish(&fresh, "unavailable", vec![])?;
        assert!(fresh.pinned(&pin, &route, &owner).is_err());
        assert!(fresh.pin(Some((&store, &owner)), &route).is_err());
        settings["cloud"]["provider_options"][ID]["enabled"] = false.into();
        profile.put(&settings);
        assert!(profile.open().pin(Some((&store, &owner)), &route).is_err());
    }
    Ok(())
}

#[test]
fn nous_preflight_binds_the_wire_parameter_and_the_saved_chat() -> Result<()> {
    let profile = Fixture::new();
    let store = profile.sessions();
    let first = store.create("", "first")?.session_id;
    let second = store.create("", "second")?.session_id;
    let provider = "hermes";
    let model = "qwen/qwen4-max:free";
    let request = choose(provider, model);
    let publish = |catalog: &Catalog, field: &str| {
        catalog.finish_probe(
            catalog.begin_probe(provider)?,
            vec![json!({
                "id":model,"context_length":12345,"supported_parameters":[field],
                "reasoning":{"default_effort":"high","supported_efforts":["high","low"]}
            })],
            &json!({"state":"service_ready"}),
            || true,
            Some(&store),
        )
    };
    let catalog = profile.open();
    assert!(catalog.save_session(&store, &first, &request).is_err());
    publish(&catalog, "reasoning")?;
    let route = catalog.save_session(&store, &first, &request)?;
    assert_eq!(route["model"], model);
    assert_eq!(route["reasoning_effort"], "high");
    drop(catalog);
    let fresh = profile.open();
    let pin = fresh.pin(Some((&store, &first)), &route)?;
    assert!(fresh.pinned(&pin, &route, &first).is_ok());
    assert!(fresh.pin(Some((&store, &second)), &route).is_err());
    publish(&fresh, "reasoning")?;
    assert!(fresh.pinned(&pin, &route, &first).is_ok());
    publish(&fresh, "reasoning_effort")?;
    assert!(fresh.pinned(&pin, &route, &first).is_err());
    assert!(fresh.pin(Some((&store, &first)), &route).is_ok());
    fresh.finish_probe(
        fresh.begin_probe(provider)?,
        vec![json!({"id":"qwen/qwen4-max"})],
        &json!({"state":"service_ready"}),
        || true,
        Some(&store),
    )?;
    assert!(fresh.pin(Some((&store, &first)), &route).is_err());
    assert_eq!(store.model_route(&first)?.unwrap(), route);
    assert!(store.model_receipt(&first, &route)?.is_none());
    assert!(profile.open().pin(Some((&store, &first)), &route).is_err());
    Ok(())
}
