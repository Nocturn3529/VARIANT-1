use super::{choose, prepare, Catalog, Protected};
use anyhow::Result;
use serde_json::json;

const PROVIDER: &str = "lmstudio";
const MODEL: &str = "local-model";

fn publish(catalog: &Catalog) -> Result<()> {
    catalog.finish_probe(
        catalog.begin_probe(PROVIDER)?,
        vec![json!({"id":MODEL,"context_length":12345})],
        &json!({"state":"service_ready"}),
        || true,
        None,
    )
}

#[tokio::test]
async fn keyed_chat_must_reconfirm_server_after_restart_and_cannot_reuse_a_prior_key() -> Result<()>
{
    let test = Protected::new();
    let mut settings = test.settings(PROVIDER, MODEL);
    settings["cloud"]["credential_revisions"][PROVIDER] = json!(9);
    let store = test.profile.sessions();
    let chat = store.create("", "checked")?.session_id;
    let catalog = test.open(&settings);
    assert!(catalog.desktop_check(&settings, 9).is_ok());
    assert!(catalog.desktop_check(&settings, 8).is_err());
    let request = choose(PROVIDER, MODEL);
    assert!(catalog.save_session(&store, &chat, &request).is_err());
    publish(&catalog)?;
    let route = catalog.save_session(&store, &chat, &request)?;
    let profile = catalog.request_profile(&route, &chat).await?;
    assert_eq!(profile.url(), "http://127.0.0.1:1234/v1/chat/completions");
    assert!(prepare(&profile)?.headers["authorization"].is_sensitive());
    assert!(store.model_receipt(&chat, &route)?.is_some());
    drop(catalog);
    assert!(prepare(&profile).is_err());
    let catalog = test.open(&settings);
    assert_eq!(store.model_route(&chat)?, Some(route.clone()));
    assert!(catalog.pin(Some((&store, &chat)), &route).is_err());
    publish(&catalog)?;
    let pin = catalog.pin(Some((&store, &chat)), &route)?;
    let prepared = catalog.request_profile(&route, &chat).await?;
    let replacement = test.store.seal("replacement-local-key")?;
    catalog.update_cloud(|doc| {
        doc["cloud"]["keys"][PROVIDER] = json!(replacement.encoded());
        doc["cloud"]["credential_revisions"][PROVIDER] = json!(10);
        Ok(())
    })?;
    assert!(catalog.pinned(&pin, &route, &chat).is_err());
    assert!(prepare(&prepared).is_err());
    assert!(catalog.request_profile(&route, &chat).await.is_err());
    assert!(catalog.desktop_check(&test.profile.get(), 9).is_err());
    assert!(catalog.desktop_check(&test.profile.get(), 10).is_ok());
    assert!(catalog.desktop_check(&settings, 9).is_err());
    Ok(())
}
