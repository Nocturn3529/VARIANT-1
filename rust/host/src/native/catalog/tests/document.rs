use super::super::Catalog;
use super::*;
use std::thread;
use tempfile::tempdir;

#[cfg(unix)]
#[test]
fn releasing_the_lock_does_not_wait_for_a_forked_descriptor_to_close() -> Result<()> {
    let root = tempdir()?;
    let dir = root.path().canonicalize()?;
    fs::write(dir.join("llm_config.json"), b"{}")?;
    let first = lock(&dir)?;
    let inherited = first.try_clone()?;
    assert!(inspect::<()>(&dir, |_| panic!("active writer was bypassed")).is_err());
    assert!(update::<()>(&dir, |_| panic!("active writer was bypassed")).is_err());
    drop(first);
    let second = lock(&dir)?;
    drop(inherited);
    assert!(lock(&dir).is_err());
    drop(second);
    inspect(&dir, |settings| {
        assert_eq!(settings, &json!({}));
        Ok(())
    })
}

#[test]
fn shared_model_and_service_writes_remain_ordered_and_visible() -> Result<()> {
    let root = tempdir()?;
    let dir = root.path().canonicalize()?.join("config");
    fs::create_dir(&dir)?;
    let settings = json!({
        "mode":"cloud", "voice":{"revision":0},
        "cloud":{"provider":"custom-demo","model":"a","custom_endpoints":[{
            "id":"custom-demo","base_url":"http://127.0.0.1:5893/v1","model":"a","models":["b"]
        }]},
        "action_surface":{"support_matrix":[{"profile":"trusted-local.v1","status":"developer"}]}
    });
    fs::write(dir.join("llm_config.json"), serde_json::to_vec(&settings)?)?;
    let catalog = Catalog::open(root.path(), None)?;
    let writer = catalog.settings_writer();
    thread::scope(|workers| {
        workers.spawn(|| {
            for model in ["b", "a", "b"] {
                let message = json!({"mode":"cloud","provider":"custom-demo","model":model});
                catalog.save_default(&message).unwrap();
            }
        });
        for _ in 0..3 {
            workers.spawn(|| {
                let _writer = writer.lock().unwrap();
                let revision = update(&dir, |settings| {
                    let next = settings["voice"]["revision"].as_u64().unwrap() + 1;
                    settings["voice"]["revision"] = next.into();
                    Ok(next)
                })
                .unwrap();
                inspect(&dir, |settings| {
                    assert_eq!(settings["voice"]["revision"], revision);
                    let model = settings["cloud"]
                        .get("custom-demo_model")
                        .unwrap_or(&settings["cloud"]["model"]);
                    assert_eq!(model, &catalog.default_route()["model"]);
                    Ok(())
                })
                .unwrap();
            });
        }
    });
    assert_eq!(load(&dir)?["voice"]["revision"], 3);
    assert_eq!(catalog.default_route()["model"], "b");
    assert_eq!(
        Catalog::open(root.path(), None)?.default_route(),
        catalog.default_route()
    );
    Ok(())
}

#[test]
fn dependent_selection_failure_restores_exact_settings_without_overwriting_later_edits(
) -> Result<()> {
    let root = tempdir()?;
    let dir = root.path().canonicalize()?;
    let path = dir.join("llm_config.json");
    let old = br#"{"local": {"model":"a"},"keep":1}"#;
    fs::write(&path, old)?;
    let edit = |s: &mut Value| {
        s["local"]["model"] = "b".into();
        Ok(())
    };
    let failed = update_then(&dir, edit, || {
        assert_eq!(load(&dir)?["local"]["model"], "b");
        assert!(lock(&dir).is_err());
        anyhow::bail!("synthetic failed transaction")
    });
    assert!(failed.is_err());
    assert_eq!(fs::read(&path)?, old);
    let newer = br#"{"local":{"model":"c"}}"#;
    assert!(update_then(&dir, edit, || {
        fs::write(&path, newer)?;
        anyhow::bail!("synthetic concurrent change")
    })
    .is_err());
    assert_eq!(fs::read(&path)?, newer);
    assert!(inspect_then(
        &dir,
        |_| {
            fs::write(&path, old)?;
            Ok(())
        },
        |_| -> Result<()> { panic!("stale selection reached session store") }
    )
    .is_err());
    assert_eq!(fs::read(&path)?, old);
    Ok(())
}
