use super::*;
use std::{fs, path::Path};
use tempfile::tempdir;
use variant1_host::models::{Endpoint, ModelCatalog};

fn catalog(directory: &Path, cloud: Value) -> Result<Catalog> {
    fs::create_dir_all(directory.join("config"))?;
    let settings = json!({
        "mode":"local","cloud":cloud,
        "action_surface":{"support_matrix":[
            {"profile":"trusted-local.v1","provider":"custom-*","status":"developer"},
            {"profile":"trusted-local.v1","model":"forbidden","status":"revoked"}
        ]}
    });
    fs::write(
        directory.join("config/llm_config.json"),
        serde_json::to_vec(&settings)?,
    )?;
    Catalog::open_from(directory, directory, None)
}

fn row() -> Value {
    json!({"name":"Studio Rack","base_url":"http://127.0.0.1:4555/v1/","model":"demo","models":["demo","beta","demo"]})
}

fn draft(src: &Value) -> Result<Draft> {
    Draft::parse(src, false)
}

#[test]
fn known_identity_is_preserved_on_legacy_edits() -> Result<()> {
    for (style, transport, endpoint) in [
        ("openai", "", Endpoint::Cloud),
        ("openai", "responses", Endpoint::Responses),
        ("anthropic", "", Endpoint::Anthropic),
        ("gemini", "", Endpoint::Gemini),
    ] {
        let tmp = tempdir()?;
        let mut original = row();
        original["id"] = "custom-studio-rack".into();
        original["api_style"] = style.into();
        original["wire_transport"] = transport.into();
        original["private_extension"] = "do-not-disclose".into();
        let runtime = catalog(tmp.path(), json!({"custom_endpoints":[original]}))?;
        let mut public = runtime.inspect_cloud(edit::list)?[0].take();
        assert!(!public.to_string().contains("do-not-disclose"));
        assert_eq!(public["models"], json!(["demo", "beta"]));
        public["name"] = "Renamed".into();
        public["make_default"] = true.into();
        let saved = edit::save(&runtime, draft(&public)?, &[])?;
        assert_eq!(saved["id"], "custom-studio-rack");
        assert_eq!(saved["name"], "Renamed");
        let active = runtime.default_route();
        assert_eq!(runtime.profile_for(&active).unwrap().endpoint(), endpoint);
        assert_eq!(
            runtime.inspect_cloud(|s| Ok(s["cloud"]["custom_endpoints"][0]
                ["private_extension"]
                .clone()))?,
            "do-not-disclose"
        );
        let before = fs::read(tmp.path().join("config/llm_config.json"))?;
        public["model"] = "forbidden".into();
        assert!(edit::save(&runtime, draft(&public)?, &[]).is_err());
        assert_eq!(runtime.default_route(), active);
        assert_eq!(fs::read(tmp.path().join("config/llm_config.json"))?, before);
    }
    Ok(())
}

#[test]
fn historical_reservations_outlive_removal_and_are_bounded_to_the_exact_slug() -> Result<()> {
    let tmp = tempdir()?;
    let runtime = catalog(
        tmp.path(),
        json!({
            "keys":{"custom-studio-rack":"reserved"},
            "provider_options":{"custom-studio-rack-2":{"base_url":"http://127.0.0.1:4999"}},
            "custom-studio-rack-3_model":"demo",
            "context_windows":{"custom-studio-rack-4/demo":32768},
            "fallback_chain":["custom-studio-rack-5"]
        }),
    )?;
    let names = vec!["custom-studio-rack-6".to_string()];
    let saved = edit::save(&runtime, draft(&row())?, &names)?;
    assert_eq!(saved["id"], "custom-studio-rack-7");
    assert_eq!(saved["credential_count"], 0);
    assert_eq!(
        edit::remove(&runtime, "custom-studio-rack-7")?["removed"],
        true
    );
    let doc = runtime.inspect_cloud(|s| Ok(s.clone()))?;
    assert!(!doc.to_string().contains("custom-studio-rack-7"));
    let mut stale = doc.clone();
    stale["cloud"]["custom_endpoints"] = json!([saved]);
    assert!(ModelCatalog::from_settings(&stale)?.is_empty());
    let rebound = Catalog::open_from(tmp.path(), tmp.path(), None)?;
    let other = edit::save(&rebound, draft(&row())?, &names)?;
    assert_eq!(other["id"], "custom-studio-rack-8");
    Ok(())
}

#[test]
fn bounded_registry_handles_full_length_ids_and_rejects_additional_rows() -> Result<()> {
    let tmp = tempdir()?;
    let entries=(0..63).map(|i|json!({
        "id":format!("custom-lab-{i}"), "base_url":"http://127.0.0.1:4123/v1", "model":"demo"
    })).collect::<Vec<_>>();
    let runtime = catalog(tmp.path(), json!({"custom_endpoints":entries}))?;
    let mut input = row();
    input["name"] = "a".repeat(120).into();
    let reserved = vec![format!("custom-{}", "a".repeat(72))];
    let saved = edit::save(&runtime, draft(&input)?, &reserved)?;
    assert_eq!(saved["id"], format!("custom-{}-2", "a".repeat(71)));
    let before = runtime.inspect_cloud(edit::list)?;
    assert_eq!(before.as_array().unwrap().len(), 64);
    assert!(edit::save(&runtime, draft(&row())?, &[]).is_err());
    assert_eq!(runtime.inspect_cloud(edit::list)?, before);
    let mut rename = saved;
    rename["name"] = "Short".into();
    assert_eq!(edit::save(&runtime, draft(&rename)?, &[])?["name"], "Short");
    Ok(())
}
