mod input;
mod mutation;

use super::super::{send, Native, Peer, Request};
use super::{credentials, field, form, public, records, CredentialStore, Draft, Problem, BAD_FORM};
use crate::native::recovery::Policy;
use anyhow::{ensure, Context, Result};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, OnceLock,
};

const STALE: &str = "Endpoint settings changed. Refresh the list and review the destination again.";
const HELD: &str = "This endpoint is still referenced or cannot be changed from this panel.";
static REVISION: AtomicU64 = AtomicU64::new(0);

struct Review {
    reserved: Vec<String>,
    store: Option<CredentialStore>,
    stamp: String,
}

impl Review {
    fn load(host: &Native, settings: &Value, peer: &str) -> Result<Self> {
        static SEED: OnceLock<Option<[u8; 32]>> = OnceLock::new();
        let seed = SEED
            .get_or_init(|| {
                let mut bytes = [0; 32];
                getrandom::fill(&mut bytes).ok().map(|_| bytes)
            })
            .as_ref()
            .context(Problem(STALE))?;
        let store = host
            .catalog
            .credential_path()
            .map(CredentialStore::open)
            .transpose()?;
        let mut reserved = host.store.reserved_custom_providers()?;
        reserved.extend(Policy::reserved_providers(settings)?);
        let cloud = &settings["cloud"];
        reserved.push(field(cloud, "provider").into());
        if let Some(chain) = cloud.get("fallback_chain") {
            for id in chain.as_array().context(Problem(STALE))? {
                reserved.push(id.as_str().context(Problem(STALE))?.into());
            }
        }
        reserved.sort_unstable();
        reserved.dedup();
        let mut digest = Sha256::new();
        serde_json::to_writer(
            &mut digest,
            &(
                REVISION.load(Ordering::SeqCst),
                peer,
                settings,
                &reserved,
                store.is_some(),
            ),
        )?;
        let mut mac = Hmac::<Sha256>::new_from_slice(seed)?;
        mac.update(&digest.finalize());
        Ok(Self {
            reserved,
            store,
            stamp: format!("{:x}", mac.finalize().into_bytes()),
        })
    }

    fn describe(&self, settings: &Value, row: &Value) -> Result<Value> {
        let mut item = public(settings, row)?;
        let id = field(row, "id");
        let base = field(&item, "base_url");
        let cloud = &settings["cloud"];
        let count = item["credential_count"].as_u64().context(Problem(STALE))?;
        let simple = matches!(field(row, "api_style"), "" | "openai")
            && field(row, "wire_transport").is_empty();
        let in_use = self.reserved.iter().any(|s| s == id);
        let safe = simple
            && input::destination(base)
            && row["base_url"] == base
            && input::visible(field(row, "name"))
            && row["name"] == field(&item, "name")
            && input::model(field(row, "model"))
            && row["model"] == field(&item, "model")
            && row
                .get("models")
                .is_none_or(|names| names == &item["models"])
            && row.get("discover_models").is_none_or(Value::is_boolean)
            && cloud["oauth"][id].is_null()
            && credentials::review::count(cloud, id, base).ok() == Some(count as usize);
        let editable = safe && !in_use;
        item["protocol"] = if simple {
            "openai.chat_completions"
        } else {
            "other"
        }
        .into();
        item["in_use"] = in_use.into();
        item["editable"] = editable.into();
        item["can_remove"] = (editable && count == 0).into();
        item["can_replace_key"] = (safe && count <= 1 && self.store.is_some()).into();
        Ok(item)
    }

    fn list(&self, settings: &Value) -> Result<Value> {
        let items = records(settings)?
            .iter()
            .map(|row| self.describe(settings, row))
            .collect::<Result<Vec<_>>>()?;
        Ok(
            json!({"guarded_controls":true,"revision":self.stamp,"can_store_key":self.store.is_some(),"items":items}),
        )
    }
}

pub(in crate::native::model_endpoints) async fn handle(
    host: &Arc<Native>,
    peer: &Peer,
    msg: &Value,
    request: Request,
) -> Result<()> {
    let action = request.operation == "apply";
    let valid = !request.request.is_empty()
        && request.request.len() <= 160
        && request
            .request
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
        && msg["request_id"] == request.request
        && msg["type"] == format!("cloud:custom-endpoint:{}", request.operation);
    let deny = || request.reject(&Problem(BAD_FORM).into());
    if !valid || peer.pinned.is_some() {
        return send(&peer.out, deny()).await;
    }
    let owner = peer.id.clone();
    let out = peer.out.clone();
    let service = host.clone();
    let result = if action {
        let Ok(change) = input::parse(msg) else {
            return send(&peer.out, deny()).await;
        };
        tokio::task::spawn_blocking(move || {
            service.catalog.update_cloud(|settings| {
                let review = Review::load(&service, settings, &owner)?;
                ensure!(
                    change.revision == review.stamp && !out.is_closed(),
                    Problem(STALE)
                );
                let receipt = review.apply(settings, change)?;
                ensure!(!out.is_closed(), Problem(STALE));
                REVISION.fetch_add(1, Ordering::SeqCst);
                Ok(receipt)
            })
        })
        .await?
    } else {
        if msg.as_object().is_none_or(|m| m.len() != 2) {
            return send(&peer.out, deny()).await;
        }
        tokio::task::spawn_blocking(move || {
            service
                .catalog
                .inspect_cloud(|settings| Review::load(&service, settings, &owner)?.list(settings))
        })
        .await?
    };
    match result {
        Err(error) => send(&peer.out, request.reject(&error)).await,
        Ok(details) if !action => send(&peer.out, request.reply("reviewed", details)).await,
        Ok(details) => {
            let sent = send(&peer.out, request.reply("applied", details)).await;
            let status = host.model_configuration().await?;
            host.notify("", status.clone(), Some(&peer.id));
            sent?;
            send(&peer.out, status).await
        }
    }
}
