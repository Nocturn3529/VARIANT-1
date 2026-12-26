mod choices;
mod config;
mod credentials;
mod storage;

use super::{
    catalog::{document, Catalog},
    field, send, Native, Peer,
};
use anyhow::{ensure, Context, Result};
pub(super) use choices::ChoiceReview;
pub(super) use credentials::exact as key_destination;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use storage::Snapshot;
use variant1_host::credentials::CredentialStore;
use variant1_runtime::{
    broker::ToolRegistry,
    web_search::{
        managed::{normalized_config, ManagedSearxng},
        WebSearch, WebSearchControl,
    },
};
use zeroize::Zeroizing;

const FAILED: &str = "Web search settings are unavailable or have changed.";
const BAD_INPUT: &str = "Check the provider and web search settings.";
const BAD_KEY: &str = "Check the provider, configured destination and credential store.";

fn managed_config(config: &Value) -> Result<Value> {
    let mut result = json!({});
    for name in ["provider", "enabled"] {
        if let Some(value) = config.get(name) {
            result[name] = value.clone();
        }
    }
    if let Some(options) = config.get("searxng") {
        ensure!(options.is_object() || options.is_null(), FAILED);
        for name in [
            "base_url",
            "host",
            "port",
            "managed",
            "autostart",
            "container_name",
            "docker_image",
        ] {
            if let Some(value) = options.get(name) {
                result["searxng"][name] = value.clone();
            }
        }
    }
    Ok(result)
}

struct SearchConfig {
    active: Value,
    managed: Value,
    isolated: bool,
}

impl SearchConfig {
    fn checked(mut active: Value) -> Result<Self> {
        let managed = managed_config(&active)?;
        let normalized = normalized_config(&managed)?;
        if let Some(base) = normalized["searxng"].get("base_url") {
            active["searxng"]["base_url"] = base.clone();
        }
        Ok(Self {
            active,
            managed,
            isolated: false,
        })
    }

    fn read(config: &Value) -> Result<Self> {
        let search = Self::effective(config);
        if config.get("native_choice").is_none() {
            return search;
        }
        match search {
            Ok(valid) if valid.validate_choice().is_ok() => Ok(valid),
            _ => Ok(Self {
                isolated: true,
                ..Self::checked(json!({"provider":"disabled"}))?
            }),
        }
    }

    fn effective(config: &Value) -> Result<Self> {
        match Self::checked(config.clone()) {
            Err(_)
                if config.get("searxng").is_some()
                    && (config["enabled"] == false
                        || !field(config, "provider").eq_ignore_ascii_case("searxng")) =>
            {
                let mut clean = config.clone();
                clean.as_object_mut().context(FAILED)?.remove("searxng");
                Ok(Self {
                    isolated: true,
                    ..Self::checked(clean)?
                })
            }
            result => result,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    tools: [u8; 32],
    credentials: [u8; 32],
    generation: u64,
}

#[derive(Clone)]
struct Reader {
    dir: PathBuf,
    key: Option<PathBuf>,
    writer: Arc<Mutex<()>>,
}

impl Reader {
    fn inspect<T>(
        &self,
        stamp: Stamp,
        read: impl FnOnce(&Value, &Value) -> Result<T>,
    ) -> Result<T> {
        let _serial = self.writer.lock().ok().context(FAILED)?;
        let snapshot = Snapshot::load(&self.dir)?;
        ensure!(stamp.tools == snapshot.digest, FAILED);
        let value = document::inspect(&self.dir, |settings| {
            ensure!(stamp.credentials == credentials::stamp(settings)?, FAILED);
            read(settings, &snapshot.tools["web_search"])
        })?;
        snapshot.unchanged()?;
        Ok(value)
    }

    fn prepare(&self, config: &SearchConfig, stamp: Stamp) -> Result<WebSearch> {
        let reader = self.clone();
        Ok(
            WebSearch::new(&config.active)?.with_credentials(Arc::new(move |provider| {
                reader.inspect(stamp, |settings, config| {
                    choices::lookup(
                        settings,
                        config,
                        reader.key.as_deref(),
                        provider,
                        str::to_owned,
                    )
                })
            })),
        )
    }
}

#[derive(Clone)]
pub(super) struct Web {
    reader: Reader,
    control: WebSearchControl,
    stamp: Arc<Mutex<Stamp>>,
    managed: ManagedSearxng,
}

enum Update {
    Settings(Value, Option<ChoiceReview>),
    Credential(String, Option<Zeroizing<String>>),
}

impl Web {
    pub(super) fn open(profile: &Path, catalog: &Catalog, key: Option<&Path>) -> Result<Self> {
        let reader = Reader {
            dir: profile.canonicalize()?.join("config"),
            key: key.map(Path::to_owned),
            writer: catalog.settings_writer(),
        };
        let snapshot = Snapshot::load(&reader.dir)?;
        let stamp = Stamp {
            tools: snapshot.digest,
            credentials: document::inspect(&reader.dir, credentials::stamp)?,
            generation: 0,
        };
        let config = SearchConfig::read(&snapshot.tools["web_search"])?;
        let service = reader.prepare(&config, stamp)?;
        Ok(Self {
            reader,
            control: WebSearchControl::new(service),
            stamp: Arc::new(Mutex::new(stamp)),
            managed: ManagedSearxng::new(profile, &config.managed)?,
        })
    }

    pub(super) fn searxng_handle(&self) -> Result<ManagedSearxng> {
        Ok(self.managed.clone())
    }

    pub(super) fn managed_searxng(&self) -> Result<ManagedSearxng> {
        let stamp = self.stamp.lock().ok().context(FAILED)?;
        self.reader.inspect(*stamp, |_, config| {
            ensure!(!SearchConfig::read(config)?.isolated, FAILED);
            self.searxng_handle()
        })
    }

    pub(super) fn register(&self, registry: &mut ToolRegistry) -> Result<()> {
        self.control.register(registry)
    }

    pub(super) fn passive_status(&self) -> Value {
        self.control.passive_status()
    }

    pub(super) fn public_status(&self) -> Value {
        let state = self.stamp.lock().unwrap_or_else(|e| e.into_inner());
        let mut status = self.control.public_status();
        let result = self.reader.inspect(*state, |settings, config| {
            let search = SearchConfig::read(config)?;
            config::project(&mut status, &search.active);
            for row in status["providers"].as_array_mut().context(FAILED)? {
                let provider = field(row, "id");
                let token = if credentials::destination(provider).is_some() {
                    choices::lookup(
                        settings,
                        config,
                        self.reader.key.as_deref(),
                        provider,
                        |_| (),
                    )
                } else {
                    Ok(None)
                };
                let configured = matches!(token, Ok(Some(_)));
                let available = (configured || token.is_ok() && row["keyless"] == true)
                    && !(search.isolated && provider == "searxng");
                row["configured"] = configured.into();
                row["available"] = available.into();
            }
            Ok(search.isolated)
        });
        if result.is_err() {
            if let Some(rows) = status["providers"].as_array_mut() {
                for row in rows {
                    row["configured"] = false.into();
                    row["available"] = false.into();
                }
            }
        } else if matches!(result, Ok(true)) {
            status["searxng"] = json!({"autostart":false,"managed":false,"owned":false,
                "running":false,"ready":false,"error":"Check the saved SearXNG settings in tools.json."});
        } else if let (Some(status), Value::Object(live)) = (
            status["searxng"].as_object_mut(),
            self.managed.public_status(),
        ) {
            status.extend(live);
        }
        for (block, id) in [("brave", "brave-free"), ("tavily", "tavily")] {
            let configured = status["providers"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["id"] == id && row["configured"] == true)
            });
            status[block]["has_api_key"] = configured.into();
        }
        status
    }

    pub(super) fn service_storage(&self) -> (&Path, Option<&Path>) {
        (&self.reader.dir, self.reader.key.as_deref())
    }

    pub(super) fn inspect_services<T>(
        &self,
        read: impl FnOnce(&Value, &Value, u64) -> Result<T>,
    ) -> Result<T> {
        let state = self.stamp.lock().ok().context(FAILED)?;
        self.reader.inspect(*state, |settings, config| {
            read(settings, config, state.generation)
        })
    }

    pub(super) fn update_fixed_service(
        &self,
        change: impl FnOnce(&mut Value, &Path, u64) -> Result<()>,
    ) -> Result<()> {
        let state = self.stamp.lock().ok().context(FAILED)?;
        let _serial = self.reader.writer.lock().ok().context(FAILED)?;
        let snapshot = Snapshot::load(&self.reader.dir)?;
        ensure!(snapshot.digest == state.tools, FAILED);
        let key = self.reader.key.as_deref().context(FAILED)?;
        document::update(&self.reader.dir, |settings| {
            change(settings, key, state.generation)?;
            snapshot.unchanged()
        })
    }

    pub(super) fn service_credential(
        &self,
        provider: String,
        key: Option<Zeroizing<String>>,
        verify: impl FnOnce(&Value, u64, &CredentialStore) -> Result<()>,
    ) -> Result<()> {
        self.apply_guarded(
            Update::Credential(provider, key),
            |settings, generation, store| verify(settings, generation, store.context(FAILED)?),
        )
    }

    fn apply(&self, change: Update) -> Result<()> {
        self.apply_guarded(change, |_, _, _| Ok(()))
    }

    fn apply_guarded(
        &self,
        change: Update,
        verify: impl FnOnce(&Value, u64, Option<&CredentialStore>) -> Result<()>,
    ) -> Result<()> {
        let mut state = self.stamp.lock().ok().context(FAILED)?;
        let _serial = self.reader.writer.lock().ok().context(FAILED)?;
        let mut snapshot = Snapshot::load(&self.reader.dir)?;
        ensure!(snapshot.digest == state.tools, FAILED);
        let key = self.reader.key.as_deref();
        let dir = &self.reader.dir;
        let disabled = WebSearch::new(&Value::Null)?;
        let generation = state.generation.checked_add(1).context(FAILED)?;
        let (service, stamp) = match change {
            Update::Settings(msg, review) => {
                let prior = snapshot.tools["web_search"]["searxng"].clone();
                if let Some(review) = &review {
                    if let Some(edit) = msg.get("searxng") {
                        ensure!(review.valid(*state), FAILED);
                        review.configure(&mut snapshot.tools["web_search"], edit)?;
                    } else {
                        review
                            .select(&mut snapshot.tools["web_search"], &config::provider(&msg)?)?;
                    }
                } else {
                    config::update(&mut snapshot.tools, &msg)?;
                }
                let config = &snapshot.tools["web_search"];
                let search = SearchConfig::read(config)?;
                ensure!(!search.isolated || prior == config["searxng"], FAILED);
                let (data, digest) = snapshot.encode()?;
                let next = Stamp {
                    tools: digest,
                    generation,
                    ..*state
                };
                let service = document::inspect_then(
                    dir,
                    |settings| {
                        ensure!(state.credentials == credentials::stamp(settings)?, FAILED);
                        if let Some(review) = &review {
                            if msg.get("searxng").is_some() {
                                ensure!(
                                    review.valid(*state)
                                        && self.passive_status()["provider"] == msg["provider"],
                                    FAILED
                                );
                            } else {
                                ensure!(search.active["provider"] == msg["provider"], FAILED);
                                let choice =
                                    self.choice(settings, config, field(&msg, "provider"))?;
                                ensure!(review.accepts(*state, &choice), FAILED);
                            }
                            verify(settings, state.generation, None)?;
                        } else if msg.get("provider").is_some() {
                            let provider = config::provider(&msg)?;
                            if credentials::destination(&provider).is_some() {
                                let configured =
                                    credentials::lookup(settings, config, key, &provider, |_| ())?
                                        .is_some();
                                ensure!(
                                    configured
                                        || !matches!(provider.as_str(), "brave-free" | "xai"),
                                    BAD_KEY
                                );
                            }
                        }
                        self.reader.prepare(&search, next)
                    },
                    |service| {
                        self.managed.configure_with(&search.managed, || {
                            if let Some(review) = &review {
                                ensure!(review.valid(*state), FAILED);
                            }
                            snapshot.save(&data)
                        })?;
                        Ok(service)
                    },
                )?;
                (service, next)
            }
            Update::Credential(provider, value) => {
                let config = &snapshot.tools["web_search"];
                document::update(dir, |settings| {
                    ensure!(state.credentials == credentials::stamp(settings)?, FAILED);
                    let key = key.context(FAILED)?;
                    let store = CredentialStore::open(key)?;
                    verify(settings, state.generation, Some(&store))?;
                    credentials::edit(
                        settings,
                        config,
                        key,
                        &store,
                        &provider,
                        value.as_ref().map(|v| v.as_str()),
                    )?;
                    let next = Stamp {
                        credentials: credentials::stamp(settings)?,
                        generation,
                        ..*state
                    };
                    let service = self.reader.prepare(&SearchConfig::read(config)?, next)?;
                    snapshot.unchanged()?;
                    Ok((service, next))
                })?
            }
        };
        *state = stamp;
        if let Err(error) = self.control.replace(service) {
            self.control.replace(disabled)?;
            return Err(error);
        }
        Ok(())
    }
}

struct Request {
    id: String,
    operation: &'static str,
}

impl Request {
    fn new(msg: &Value) -> Self {
        let mut id = field(msg, "request_id");
        if id.len() > 256
            || id.chars().any(char::is_control)
            || [msg, &msg["options"], &msg["variant1"], &msg["searxng"]]
                .iter()
                .any(|block| {
                    ["key", "api_key", "secret", "token"].iter().any(|k| {
                        let key = field(block, k);
                        !key.is_empty() && id.contains(key)
                    })
                })
        {
            id = "";
        }
        Self {
            id: id.to_owned(),
            operation: match field(msg, "type") {
                "web_search:set" => "web_search.set",
                "web_search:credential:set" => "web_search.credential.set",
                "web_search:credential:clear" => "web_search.credential.clear",
                _ => "",
            },
        }
    }

    fn parse(&self, msg: &Value) -> Result<Update> {
        ensure!(!self.id.is_empty() && msg["request_id"] == self.id, FAILED);
        let names = msg
            .as_object()
            .context(FAILED)?
            .keys()
            .filter(|s| !matches!(s.as_str(), "type" | "request_id"))
            .collect::<Vec<_>>();
        match self.operation {
            "web_search.set" => {
                ensure!(
                    !names.is_empty()
                        && names.iter().all(|s| matches!(
                            s.as_str(),
                            "provider"
                                | "variant1"
                                | "searxng"
                                | "options"
                                | "searxng_base_url"
                                | "searxng_autostart"
                                | "searxng_managed"
                        )),
                    FAILED
                );
                Ok(Update::Settings(msg.clone(), None))
            }
            "web_search.credential.set" | "web_search.credential.clear" => {
                let name = config::provider(msg)?;
                ensure!(credentials::destination(&name).is_some(), FAILED);
                let value = if self.operation == "web_search.credential.set" {
                    let key = msg["key"].as_str().context(FAILED)?;
                    ensure!(
                        names.len() == 2
                            && !key.is_empty()
                            && key.len() <= 8192
                            && key.bytes().all(|b| b.is_ascii_graphic()),
                        FAILED
                    );
                    Some(Zeroizing::new(key.to_owned()))
                } else {
                    ensure!(names.len() == 1, FAILED);
                    None
                };
                Ok(Update::Credential(name, value))
            }
            _ => anyhow::bail!(FAILED),
        }
    }

    fn reply(&self, error: Option<&str>) -> Value {
        let mut value = json!({"type":if error.is_some(){"tools:rejected"}else{"tools:accepted"},
            "operation":self.operation,"request_id":self.id});
        if let Some(text) = error {
            value["error"] = text.into();
        }
        value
    }
}

impl Native {
    pub(super) async fn web_search(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let request = Request::new(msg);
        let reject = |error| send(&peer.out, request.reply(Some(error)));
        if peer.pinned.is_some() {
            return reject("Manage web search in the main window.").await;
        }
        let Ok(update) = request.parse(msg) else {
            return reject(BAD_INPUT).await;
        };
        let error = if matches!(update, Update::Settings(..)) {
            FAILED
        } else {
            BAD_KEY
        };
        let service = self.integrations.search.clone();
        let result = tokio::task::spawn_blocking(move || service.apply(update)).await;
        if !matches!(result, Ok(Ok(()))) {
            return reject(error).await;
        }
        let sent = send(&peer.out, request.reply(None)).await;
        let status = self
            .integrations
            .settings(
                &self.tools,
                &peer.viewed,
                self.browser.clone(),
                self.reviews.enabled(peer, super::review::Channel::Patch),
                self.reviews.enabled(peer, super::review::Channel::Desktop),
            )
            .await?;
        self.notify(
            "",
            json!({"type":"tools","web_search":status["web_search"]}),
            Some(&peer.id),
        );
        sent?;
        send(&peer.out, status).await
    }
}
