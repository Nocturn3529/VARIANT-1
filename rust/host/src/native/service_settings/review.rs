use super::{
    field, hub, records, request_id, send, Arc, Context, Native, Peer, Result, Value, FAILED,
};
use crate::native::web;
use anyhow::ensure;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    sync::Weak,
    time::{Duration, Instant},
};
use variant1_host::credentials::{service_key, CredentialPools, CredentialStore};
use zeroize::Zeroizing;

const TTL: Duration = Duration::from_secs(120);
const SCHEMA: &str = "variant1.service-keys.v1";
const STALE: &str = "Review service keys again in the main window before saving.";

pub(in crate::native) struct KeyReview {
    scope: Weak<()>,
    id: String,
    request: String,
    expires: Instant,
    settings: [u8; 32],
    generation: u64,
    access: Option<CredentialPools>,
    items: Vec<Value>,
}

fn digest(settings: &Value) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, settings)?;
    Ok(hash.finalize().into())
}

fn row(
    settings: &Value,
    service: &str,
    provider: &str,
    destination: &str,
    active: bool,
) -> Result<Value> {
    let name = service_key(service, provider)?;
    let cloud = &settings["cloud"];
    ensure!(cloud["oauth"].get(&name).is_none(), FAILED);
    let stored = hub::metadata(settings, &name, destination)?.is_some();
    ensure!(
        (records::revision(settings, &name, false)?.1 == "stored") == stored,
        FAILED
    );
    Ok(
        json!({"service":service,"provider":provider,"destination":destination,"stored":stored,"active":active}),
    )
}

impl KeyReview {
    fn open(host: &Native, scope: Weak<()>, request: String) -> Result<Self> {
        let web = &host.integrations.search;
        let mut nonce = [0u8; 32];
        getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!(FAILED))?;
        let access = web
            .service_storage()
            .1
            .map(CredentialStore::open)
            .transpose()?
            .map(|store| CredentialPools::from_settings(&json!({}), store))
            .transpose()?;
        let browsers = if access.is_some() {
            host.browser.external.idle_keys()
        } else {
            Vec::new()
        };
        web.inspect_services(|settings, config, generation| {
            let mut items = Vec::new();
            if access.is_some() {
                if let Ok(model) = row(settings, "models", "huggingface", hub::ORIGIN, false) {
                    items.push(model);
                }
                for provider in browsers {
                    let destination = records::fixed("browser", provider).context(FAILED)?;
                    if let Ok(item) = row(settings, "browser", provider, destination, false) {
                        items.push(item);
                    }
                }
                let status = web.passive_status();
                for name in [
                    "brave-free",
                    "exa",
                    "firecrawl",
                    "keenable",
                    "parallel",
                    "tavily",
                    "xai",
                ] {
                    let Ok(url) = web::key_destination(config, name) else {
                        continue;
                    };
                    if let Ok(item) = row(settings, "web", name, url, status["provider"] == name) {
                        items.push(item);
                    }
                }
            }
            Ok(Self {
                scope,
                request,
                access,
                items,
                generation,
                id: nonce.iter().map(|b| format!("{b:02x}")).collect(),
                expires: Instant::now() + TTL,
                settings: digest(settings)?,
            })
        })
    }

    fn check(&self, settings: &Value, generation: u64, store: &CredentialStore) -> Result<()> {
        ensure!(
            self.generation == generation && digest(settings)? == self.settings,
            FAILED
        );
        self.access.as_ref().context(FAILED)?.verify_store(store)?;
        ensure!(
            self.scope.strong_count() != 0 && Instant::now() < self.expires,
            FAILED
        );
        Ok(())
    }
}

impl Native {
    async fn key_operation(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
        request: &str,
    ) -> Result<Value> {
        let previous = peer.key_review.take();
        ensure!(
            peer.pinned.is_none()
                && !request.is_empty()
                && request.len() <= 128
                && request.bytes().all(|b| b.is_ascii_graphic())
                && msg["session_id"] == peer.viewed
                && !peer.viewed.is_empty(),
            FAILED
        );
        let scope = self.review_scope(&peer.viewed, &peer.id).context(FAILED)?;
        let fields = msg.as_object().context(FAILED)?;
        let host = self.clone();
        if msg["type"] == "service-keys:get" {
            ensure!(fields.len() == 3, FAILED);
            let id = request.to_owned();
            let review =
                tokio::task::spawn_blocking(move || KeyReview::open(&host, scope, id)).await??;
            ensure!(review.scope.strong_count() != 0, FAILED);
            let result = json!({"access":review.access.is_some(),"items":review.items,
                "review_id":review.id,"expires_in_ms":TTL.as_millis()});
            peer.key_review = Some(review);
            return Ok(result);
        }
        let review = previous.context(FAILED)?;
        ensure!(
            msg["confirmed"] == true
                && review.id == msg["review_id"]
                && request != review.request
                && review.scope.ptr_eq(&scope)
                && Instant::now() < review.expires,
            FAILED
        );
        let item = review
            .items
            .iter()
            .find(|item| {
                ["service", "provider", "destination"]
                    .iter()
                    .all(|k| item[*k] == msg[*k])
            })
            .context(FAILED)?;
        let key = match msg["type"].as_str() {
            Some("service-keys:set") if fields.len() == 9 => {
                let key = msg["key"].as_str().context(FAILED)?;
                ensure!(
                    (1..=8192).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic()),
                    FAILED
                );
                Some(Zeroizing::new(key.to_owned()))
            }
            Some("service-keys:clear") if fields.len() == 8 && item["stored"] == true => None,
            _ => anyhow::bail!(FAILED),
        };
        let service = field(item, "service").to_owned();
        let provider = field(item, "provider").to_owned();
        let ack = json!({"service":service,"provider":provider,"destination":item["destination"]});
        let owner = peer.id.clone();
        let chat = peer.viewed.clone();
        let socket = peer.out.clone();
        tokio::task::spawn_blocking(move || {
            let _claim = host.claim_window(&chat, &owner).context(FAILED)?;
            let web = &host.integrations.search;
            let check = |settings: &Value, generation, store: &CredentialStore| {
                ensure!(!socket.is_closed() && !*host.stopping.borrow(), FAILED);
                review.check(settings, generation, store)
            };
            if service == "web" {
                web.service_credential(provider, key, check)
            } else {
                super::with_key_access(&host, &service, &provider, || {
                    web.update_fixed_service(|settings, path, generation| {
                        let name = service_key(&service, &provider)?;
                        let revision = records::revision(settings, &name, false)?.0;
                        records::fixed_edit(
                            settings,
                            path,
                            &service,
                            &provider,
                            &revision,
                            key.as_deref().map(String::as_str),
                            |settings, store| check(settings, generation, store),
                        )
                    })
                })
            }
        })
        .await??;
        Ok(ack)
    }

    pub(in crate::native) async fn service_keys(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let request = request_id(msg);
        let operation = field(msg, "type")
            .strip_prefix("service-keys:")
            .context(FAILED)?;
        let mut reply = json!({"type":"service-keys:result","schema":SCHEMA,"operation":operation,
            "request_id":request,"session_id":peer.viewed,"ok":false});
        match self.key_operation(peer, msg, request).await {
            Ok(Value::Object(fields)) => {
                reply["ok"] = true.into();
                reply.as_object_mut().context(FAILED)?.extend(fields);
            }
            _ => reply["error"] = STALE.into(),
        }
        send(&peer.out, reply).await
    }
}
