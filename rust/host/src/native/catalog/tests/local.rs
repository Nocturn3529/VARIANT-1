use super::*;

mod fake {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/model_local/build.rs"
    ));
}

#[tokio::test]
async fn local_defaults_switches_and_restart_reuse_only_confirmed_inventory_paths() {
    let fixture = Fixture::new();
    let root = fixture.0.path().canonicalize().unwrap();
    #[cfg(windows)]
    let models = fixture.0.path().join("models").join("user");
    #[cfg(not(windows))]
    let models = root.join("models/user");
    fs::create_dir_all(&models).unwrap();
    let a = models.join("alpha.gguf");
    let b = models.join("Llama-3-7-Instruct.gguf");
    let mmproj = models.join("mmproj-Llama-3-7.gguf");
    let bad = models.join("abort.gguf");
    for p in [&a, &b, &mmproj, &bad] {
        fs::write(p, b"simulated local fixture").unwrap();
    }
    fake::simulator(&root.join("bin"));
    let mut settings = fixture.get();
    settings["local"] = json!({"model":"alpha.gguf","port":0,"threads":2});
    fixture.put(&settings);
    let engine = fixture.open();
    let cloud = engine.default_route();
    assert_eq!(cloud["mode"], "cloud");
    let local = json!({"mode":"local","provider":"local","model":a});
    let desired = json!({"scope":"default","mode":"local","request_id":"request"});
    assert_eq!(engine.normalized_route(&local), Some(local.clone()));
    assert_eq!(
        engine.snapshot().projection_route(&local).unwrap()["model"],
        local["model"]
    );
    assert!(engine
        .normalized_route(&json!({"mode":"local","provider":"local","model":b}))
        .is_none());
    assert!(engine
        .normalized_route(
            &json!({"mode":"local","provider":"local","model":a,"reasoning_effort":"high"})
        )
        .is_none());
    assert!(engine.save_default(&local).is_err());
    let selected = engine.save_default(&desired).unwrap();
    assert_eq!(selected, local);
    assert_eq!(fixture.open().default_route(), local);
    assert_eq!(fixture.get()["cloud"], settings["cloud"]);
    let store = fixture.sessions();
    let head = store.active_with_default(&local).unwrap();
    assert!(!root.join("bin/starts").exists());
    let mut fresh = fixture.get();
    fresh["sampling"] = json!({"max_tokens":4096});
    fixture.put(&fresh);
    let target = engine.local_target(b.to_str().unwrap()).unwrap();
    assert_eq!(target["mmproj"], mmproj.to_str().unwrap());
    for valid in [
        json!({"mode":"local","model":b}),
        json!({"mode":"local","model":b,"mmproj":""}),
        json!({"mode":"local","model":b,"provider":"local","mmproj":mmproj}),
    ] {
        assert_eq!(engine.requested_local(&valid), Some(target.clone()));
    }
    for invalid in [
        json!({"mode":"cloud","model":b}),
        json!({"mode":"local","model":b,"provider":"other"}),
        json!({"mode":"local","model":b,"mmproj":null}),
        json!({"mode":"local","model":b,"mmproj":a}),
        json!({"mode":"local","model":b,"reasoning_effort":"high"}),
    ] {
        assert!(engine.requested_local(&invalid).is_none());
    }
    engine.select_local(b.to_str().unwrap(), "").await.unwrap();
    assert_eq!(fixture.get()["local"]["threads"], 2);
    assert_eq!(fixture.get()["sampling"], fresh["sampling"]);
    assert_eq!(fixture.get()["local"]["mmproj"], target["mmproj"]);
    let stored = fixture.get();
    assert_eq!(engine.default_route()["model"], target["path"]);
    assert_eq!(engine.default_route(), fixture.open().default_route());
    assert_eq!(
        store.model_route(&head.session_id).unwrap(),
        Some(local.clone())
    );
    assert!(engine.profile_for(&local).is_none());
    assert!(engine
        .select_local(bad.to_str().unwrap(), "")
        .await
        .is_err());
    assert_eq!(fixture.get(), stored);
    assert_eq!(engine.local.status()["ready"], true);
    let mut conflict = stored.clone();
    conflict["local"]["threads"] = 8.into();
    fixture.put(&conflict);
    assert!(engine.select_local(a.to_str().unwrap(), "").await.is_err());
    assert_eq!(engine.default_route()["model"], target["path"]);
    assert_eq!(fixture.get(), conflict);
    assert_eq!(engine.save_default(&desired).unwrap_err(), SAVE_FAILED);
    engine.local.shutdown().await.unwrap();
    fs::remove_file(b).unwrap();
    assert!(fixture.open().default_route().is_null());
}

#[test]
fn invalid_local_settings_do_not_hide_a_working_cloud_default() {
    let fixture = Fixture::new();
    let original = fixture.open().default_route();
    let mut settings = fixture.get();
    settings["local"] = json!({"host":"example.invalid","port":123,"autostart":false});
    fixture.put(&settings);
    let boot = fixture.open();
    assert_eq!(boot.default_route(), original);
    assert_eq!(boot.local.default_model(), "");
    assert!(boot.save_default(&json!({"mode":"local"})).is_err());
    assert_eq!(settings, fixture.get());
}

#[tokio::test]
async fn managed_projection_stays_pinned_over_port_allocation_and_rejects_changed_bytes() {
    let fixture = Fixture::new();
    let root = fixture.0.path().canonicalize().unwrap();
    let dir = root.join("models/user");
    fs::create_dir_all(&dir).unwrap();
    let model = dir.join("dynamic.gguf");
    fs::write(&model, b"isolated model").unwrap();
    fake::simulator(&root.join("bin"));
    let mut settings = fixture.get();
    settings["local"] = json!({"model":"dynamic.gguf","port":0,"threads":2});
    fixture.put(&settings);
    let catalog = fixture.open();
    let route = json!({"mode":"local","provider":"local","model":model});
    let pin = catalog.pin(None, &route).unwrap();
    assert!(!root.join("bin/starts").exists());
    let lease = catalog
        .local
        .acquire(model.to_str().unwrap())
        .await
        .unwrap();
    assert_eq!(
        catalog
            .pinned(&pin, &route, "test")
            .unwrap()
            .projection_route(&route),
        Some(pin.projection_route())
    );
    drop(lease);
    catalog.local.shutdown().await.unwrap();
    fs::write(&model, b"replacement model with a different size").unwrap();
    let reopened = fixture.open();
    assert!(reopened.pinned(&pin, &route, "test").is_err());
}
