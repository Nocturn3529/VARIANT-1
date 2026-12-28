mod output;
mod review;
pub(super) use output::Reply;

use super::{
    catalog::{document, Catalog},
    field, send,
};
use anyhow::{ensure, Context, Result};
use reqwest::{Request, Url};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use variant1_host::credentials::{service_key, subscription, CredentialPools, CredentialStore};
use variant1_host::models::ModelAccess;
use variant1_runtime::speech::{Speech, SpeechHost, SpeechSession, SpeechTarget};

type Digest32 = [u8; 32];
const UNAVAILABLE: &str = "Speech settings unavailable.";
const LOCKED: &str = "Speech credential unavailable.";

fn stamp(value: &Value) -> Result<Digest32> {
    let mut state = Sha256::new();
    serde_json::to_writer(&mut state, value)?;
    Ok(state.finalize().into())
}

fn bound_url(base: &str) -> Result<()> {
    let url = Url::parse(base)?;
    ensure!(
        url.as_str().trim_end_matches('/') == base
            && !base.contains('\\')
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https"
                || url.scheme() == "http"
                    && url.host_str().is_some_and(|s| s
                        .trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())))
            && !["%2f", "%5c", "%2e", "%25"]
                .iter()
                .any(|s| url.path().to_ascii_lowercase().contains(s)),
        LOCKED
    );
    Ok(())
}

fn clock() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn provider_stamp(cloud: &Value, provider: &str) -> Result<Digest32> {
    let mut state = Sha256::new();
    for section in [
        "credential_pools",
        "keys",
        "pool_cursors",
        "pool_strategies",
        "provider_options",
        "credential_revisions",
        "oauth",
    ] {
        serde_json::to_writer(&mut state, &cloud[section][provider])?;
        state.update([0]);
    }
    if provider == "xai" {
        serde_json::to_writer(&mut state, &cloud["xai_credential_policy"])?;
    }
    Ok(state.finalize().into())
}

struct Bindings {
    signature: Digest32,
    bases: HashSet<String>,
    encrypted: bool,
    shared_allowed: bool,
}

impl Bindings {
    fn new(cloud: &Value, name: &str) -> Result<Self> {
        let mut bases = HashSet::new();
        let prefix = if cfg!(windows) { "dpapi:" } else { "fernet:" };
        let mut encrypted = true;
        let fallback = if name.starts_with("service-") {
            ""
        } else {
            field(&cloud["provider_options"][name], "base_url").trim_end_matches('/')
        };
        let mut record = |token: &str, base: &str| {
            if !token.is_empty() {
                encrypted &= token.strip_prefix(prefix).is_some_and(|s| !s.is_empty());
                bases.insert(
                    if base.is_empty() {
                        fallback
                    } else {
                        base.trim_end_matches('/')
                    }
                    .to_owned(),
                );
            }
        };
        let mut legacy = true;
        for row in cloud["credential_pools"][name]
            .as_array()
            .into_iter()
            .flatten()
        {
            if row["id"] == "legacy-primary" && !field(row, "secret").is_empty() {
                legacy = false;
            }
            if row["enabled"] != false {
                record(field(row, "secret"), field(row, "base_url"));
            }
        }
        if legacy {
            record(field(&cloud["keys"], name), "");
        }
        Ok(Self {
            signature: provider_stamp(cloud, name)?,
            shared_allowed: !subscription::xai_restricted(cloud, name)
                && ModelAccess::permits_shared_key(cloud, name),
            bases,
            encrypted,
        })
    }

    fn permits(&self, target: &SpeechTarget, shared: bool) -> bool {
        self.encrypted
            && (!shared || self.shared_allowed)
            && !self.bases.is_empty()
            && self.bases.iter().all(|base| {
                base == &target.requested_base
                    || (!shared && base.is_empty() && target.requested_base == target.trusted_base)
            })
    }
}

struct Access {
    pools: CredentialPools,
    bindings: HashMap<String, Bindings>,
}

impl Access {
    fn load(key: &Path, settings: &Value) -> Result<Self> {
        let pools = CredentialPools::from_settings(settings, CredentialStore::open(key)?)?;
        let cloud = &settings["cloud"];
        let mut bindings = HashMap::new();
        for section in ["credential_pools", "keys"] {
            for provider in cloud[section]
                .as_object()
                .into_iter()
                .flat_map(|v| v.keys())
            {
                if !bindings.contains_key(provider) {
                    bindings.insert(provider.clone(), Bindings::new(cloud, provider)?);
                }
            }
        }
        Ok(Self { pools, bindings })
    }

    fn candidate(&self, target: &SpeechTarget, now: u64) -> Result<(String, bool)> {
        bound_url(&target.requested_base)?;
        let dedicated = service_key(target.capability, target.provider)?;
        let (provider, shared) = if self.pools.summary(&dedicated, now)?.stored == 0 {
            (target.shared_provider.context(LOCKED)?.to_owned(), true)
        } else {
            (dedicated, false)
        };
        ensure!(
            self.pools.summary(&provider, now)?.eligible > 0
                && self
                    .bindings
                    .get(&provider)
                    .is_some_and(|b| b.permits(target, shared)),
            LOCKED
        );
        Ok((provider, shared))
    }

    fn authorize(
        &self,
        settings: &Value,
        target: &SpeechTarget,
        request: &mut Request,
    ) -> Result<()> {
        let now = clock()?;
        let (name, shared) = self.candidate(target, now)?;
        let cloud = &settings["cloud"];
        let dedicated = service_key(target.capability, target.provider)?;
        if shared {
            ensure!(
                !subscription::xai_restricted(cloud, &name)
                    && ModelAccess::permits_shared_key(cloud, &name)
                    && cloud["credential_pools"][&dedicated]
                        .as_array()
                        .is_none_or(Vec::is_empty)
                    && field(&cloud["keys"], &dedicated).is_empty(),
                LOCKED
            );
        }
        ensure!(
            self.bindings[&name].signature == provider_stamp(cloud, &name)?,
            LOCKED
        );
        let lease = self
            .pools
            .resolve_service(
                target.capability,
                target.provider,
                &target.requested_base,
                if shared { target.shared_provider } else { None },
                now,
            )?
            .context(LOCKED)?;
        ensure!(lease.provider() == name, LOCKED);
        let url = request.url().clone();
        lease.with_secret_for(url.as_str(), |key| target.apply(request, key))??;
        Ok(())
    }
}

struct Session {
    session: SpeechSession,
    review: review::Review,
    out: mpsc::Sender<Value>,
    closed: AtomicBool,
    output: Mutex<Option<output::Playback>>,
}
impl Session {
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.review.clear();
        self.invalidate(None, None);
        self.session.close();
    }
}

#[derive(Clone)]
struct Settings {
    voice: Digest32,
    access: Option<Arc<Access>>,
}

impl Settings {
    fn validate(&self, settings: &Value) -> Result<()> {
        ensure!(
            settings.get("voice").is_none_or(Value::is_object)
                && stamp(&settings["voice"])? == self.voice,
            UNAVAILABLE
        );
        Ok(())
    }
}

struct Host {
    dir: PathBuf,
    writer: Arc<Mutex<()>>,
    key: Option<PathBuf>,
    current: Mutex<Settings>,
    sessions: Mutex<Vec<Weak<Session>>>,
}

fn replace(settings: &mut Value, target: &SpeechTarget, token: Option<&str>) -> Result<()> {
    let name = service_key(target.capability, target.provider)?;
    if settings.get("cloud").is_none() {
        settings["cloud"] = json!({})
    }
    let cloud = &mut settings["cloud"];
    ensure!(cloud.is_object(), UNAVAILABLE);
    for section in [
        "keys",
        "credential_pools",
        "credential_revisions",
        "pool_cursors",
    ] {
        ensure!(cloud.get(section).is_none_or(Value::is_object), UNAVAILABLE);
    }
    let mut changed = false;
    for section in ["keys", "credential_pools"] {
        if let Some(map) = cloud.get_mut(section).and_then(Value::as_object_mut) {
            changed |= map.remove(&name).is_some();
        }
    }
    if let Some(token) = token {
        bound_url(&target.requested_base)?;
        let mut id = [0u8; 6];
        getrandom::fill(&mut id).map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
        let id = id.iter().map(|b| format!("{b:02x}")).collect::<String>();
        cloud["credential_pools"][&name] = json!([{"id":id,
            "label":format!("{} {} credential",target.provider,target.capability),
            "secret":token,"base_url":target.requested_base,"priority":0,"enabled":true,
            "status":"ready","failures":0,"cooldown_until":0}]);
        changed = true;
    }
    if changed {
        let revision = match cloud["credential_revisions"].get(&name) {
            Some(v) => v.as_u64().context(UNAVAILABLE)?,
            None => 0,
        };
        cloud["credential_revisions"][&name] = revision.checked_add(1).context(UNAVAILABLE)?.into();
        if let Some(rows) = cloud.get_mut("pool_cursors").and_then(Value::as_object_mut) {
            rows.remove(&name);
        }
    }
    Ok(())
}

impl Host {
    fn invalidate_reviews(&self) {
        for session in self.sessions() {
            session.review.clear();
            session.invalidate(None, None);
        }
    }

    fn change_credential(
        &self,
        target: &SpeechTarget,
        key: Option<&str>,
        verify: impl FnOnce(&Value, bool) -> Result<()>,
    ) -> Result<()> {
        let path = self.key.as_ref().context(LOCKED)?;
        let _guard = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
        let current = self.snapshot()?;
        let name = service_key(target.capability, target.provider)?;
        let access = current.access.as_ref().context(LOCKED)?;
        let store = CredentialStore::open(path)?;
        access.pools.verify_store(&store)?;
        let token = key.map(|k| store.seal(k)).transpose()?;
        let refreshed = document::update(&self.dir, |settings| {
            current.validate(settings)?;
            let cloud = &settings["cloud"];
            if let Some(previous) = access.bindings.get(&name) {
                ensure!(previous.signature == provider_stamp(cloud, &name)?, LOCKED);
            } else {
                ensure!(
                    cloud["credential_pools"][&name].is_null() && cloud["keys"][&name].is_null(),
                    LOCKED
                );
            }
            let actual = SpeechTarget::new(target.capability, target.provider, &settings["voice"])?;
            ensure!(actual.requested_base == target.requested_base, LOCKED);
            verify(
                settings,
                access
                    .candidate(&actual, clock()?)
                    .is_ok_and(|(_, shared)| shared),
            )?;
            replace(settings, &actual, token.as_ref().map(|t| t.encoded()))?;
            Access::load(path, settings)
        })?;
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .access = Some(Arc::new(refreshed));
        self.invalidate_reviews();
        Ok(())
    }

    fn snapshot(&self) -> Result<Settings> {
        Ok(self
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?
            .clone())
    }

    fn sessions(&self) -> Vec<Arc<Session>> {
        let mut entries = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|entry| entry.strong_count() > 0);
        entries
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|p| !p.closed.load(Ordering::SeqCst))
            .collect()
    }

    fn inspect(
        &self,
        target: &SpeechTarget,
        request: &mut Request,
        reviewed: Option<Digest32>,
    ) -> Result<()> {
        let _guard = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
        let active = self.snapshot()?;
        let access = active.access.as_ref().context(LOCKED)?;
        let mut signed = Request::new(request.method().clone(), request.url().clone());
        document::inspect(&self.dir, |settings| {
            active.validate(settings)?;
            if let Some(expected) = reviewed {
                ensure!(stamp(settings)? == expected, LOCKED);
            }
            let actual = SpeechTarget::new(target.capability, target.provider, &settings["voice"])?;
            ensure!(actual.requested_base == target.requested_base, LOCKED);
            access.authorize(settings, &actual, &mut signed)
        })?;
        request
            .headers_mut()
            .extend(std::mem::take(signed.headers_mut()));
        Ok(())
    }

    fn save_checked(&self, voice: &Value, reviewed: Option<Digest32>) -> Result<()> {
        let _guard = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
        let current = self.snapshot()?;
        let revision = document::update(&self.dir, |settings| {
            current.validate(settings)?;
            if let Some(expected) = reviewed {
                ensure!(stamp(settings)? == expected, UNAVAILABLE);
            }
            settings["voice"] = voice.clone();
            stamp(voice)
        })?;
        self.current.lock().unwrap_or_else(|e| e.into_inner()).voice = revision;
        self.invalidate_reviews();
        Ok(())
    }

    fn authorize_checked(
        &self,
        target: &SpeechTarget,
        request: &mut Request,
        reviewed: Option<Digest32>,
    ) -> Result<()> {
        if tokio::runtime::Handle::try_current()
            .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        {
            tokio::task::block_in_place(|| self.inspect(target, request, reviewed))
        } else {
            self.inspect(target, request, reviewed)
        }
    }
}

impl SpeechHost for Host {
    fn save(&self, voice: &Value) -> Result<()> {
        self.save_checked(voice, None)
    }

    fn configured(&self, target: &SpeechTarget) -> bool {
        let Ok(current) = self.snapshot() else {
            return false;
        };
        current
            .access
            .as_ref()
            .is_some_and(|access| clock().is_ok_and(|now| access.candidate(target, now).is_ok()))
    }

    fn credential(&self, target: &SpeechTarget, key: Option<&str>) -> Result<()> {
        self.change_credential(target, key, |_, _| Ok(()))
    }

    fn authorize(&self, target: &SpeechTarget, request: &mut Request) -> Result<()> {
        self.authorize_checked(target, request, None)
    }

    fn broadcast(&self, event: Value) -> bool {
        let mut delivered = false;
        for session in self.sessions() {
            delivered |= session.out.try_send(event.clone()).is_ok();
        }
        delivered
    }
}

pub(super) struct SpeechRuntime {
    runtime: Speech,
    host: Arc<Host>,
}

pub(super) struct SpeechPeer(Arc<Session>);

impl SpeechRuntime {
    pub(super) fn service_credential(
        &self,
        capability: &str,
        provider: &str,
        key: Option<&str>,
        verify: impl FnOnce(&Value, bool) -> Result<()>,
    ) -> Result<()> {
        let target = SpeechTarget::new(capability, provider, &self.runtime.config())?;
        self.host.change_credential(&target, key, verify)
    }

    pub(super) fn open(
        app_root: &Path,
        profile: &Path,
        catalog: &Catalog,
        interpreter: impl AsRef<Path>,
        packaged: bool,
        key: Option<&Path>,
    ) -> Result<Self> {
        Self::with_key(
            app_root,
            profile,
            catalog.settings_writer(),
            interpreter.as_ref(),
            packaged,
            key.map(Path::to_owned),
        )
    }

    fn with_key(
        app_root: &Path,
        profile: &Path,
        writer: Arc<Mutex<()>>,
        interpreter: &Path,
        packaged: bool,
        key: Option<PathBuf>,
    ) -> Result<Self> {
        let key = key.filter(|p| {
            p.is_absolute()
                && !p.components().any(|c| c == Component::ParentDir)
                && p.symlink_metadata().is_ok_and(|m| m.is_file())
        });
        let dir = profile.canonicalize()?.join("config");
        let settings = document::load(&dir).unwrap_or(Value::Null);
        let voice = &settings["voice"];
        let access = key
            .as_ref()
            .and_then(|p| Access::load(p, &settings).ok())
            .map(Arc::new);
        let host = Arc::new(Host {
            dir,
            writer,
            key,
            current: Mutex::new(Settings {
                voice: stamp(voice)?,
                access,
            }),
            sessions: Mutex::default(),
        });
        let mut runtime =
            Speech::new(app_root, profile, voice.clone(), voice.clone())?.with_host(host.clone());
        if packaged {
            runtime = runtime.with_worker(interpreter)?;
        } else if interpreter.is_absolute() && interpreter.is_file() {
            runtime = runtime.with_python(interpreter)?;
        }
        Ok(Self { runtime, host })
    }

    pub(super) fn refresh_credentials(&self) -> Result<()> {
        let Some(key) = self.host.key.as_ref() else {
            return Ok(());
        };
        let _guard = self
            .host
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
        let current = self.host.snapshot()?;
        let next = document::inspect(&self.host.dir, |settings| {
            current.validate(settings)?;
            Access::load(key, settings)
        });
        let next = next.map(Arc::new);
        self.host
            .current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .access = next.as_ref().ok().cloned();
        self.host.invalidate_reviews();
        next.map(|_| ())
    }

    pub(super) fn session(&self, out: mpsc::Sender<Value>) -> SpeechPeer {
        let inner = Arc::new(Session {
            session: self.runtime.session(out.clone()),
            review: review::Review::new(self.runtime.clone(), self.host.clone()),
            out,
            closed: AtomicBool::new(false),
            output: Mutex::default(),
        });
        let mut list = self.host.sessions.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|entry| entry.strong_count() > 0);
        list.push(Arc::downgrade(&inner));
        SpeechPeer(inner)
    }

    pub(super) async fn state(&self) -> Result<Value> {
        self.runtime.wait_for_discovery().await;
        let runtime = self.runtime.clone();
        Ok(tokio::task::spawn_blocking(move || runtime.state()).await?)
    }

    pub(super) async fn cancel(&self, chat: &str) -> bool {
        self.supersede(chat);
        let sessions = self.host.sessions();
        futures_util::future::join_all(sessions.iter().map(|s| s.session.cancel(chat)))
            .await
            .into_iter()
            .any(|c| c)
    }

    pub(super) async fn shutdown(&self) -> Result<()> {
        for session in self.host.sessions() {
            session.close();
        }
        self.runtime.shutdown().await
    }
}

fn marked_reply(msg: &Value) -> bool {
    [
        "expected_revision",
        "approved",
        "node_id",
        "text_sha256",
        "choice",
    ]
    .iter()
    .any(|key| msg.get(key).is_some())
}

impl SpeechPeer {
    pub(super) async fn control(
        &self,
        chat: &str,
        scope: Option<Weak<()>>,
        msg: &Value,
        allow_sample: bool,
    ) -> Result<()> {
        self.0.control(chat, scope, msg, allow_sample).await
    }

    pub(super) async fn dispatch(&self, viewed: &str, pinned: bool, msg: &Value) -> Result<bool> {
        let kind = field(msg, "type");
        if matches!(kind, "tts:preview" | "tts:preview:cancel") && marked_reply(msg) {
            send(
                &self.0.out,
                json!({"type":"speech:rejected","request_id":field(msg,"request_id"),
             "error":"Review the reply before playback."}),
            )
            .await?;
            return Ok(true);
        }
        if pinned
            && matches!(
                kind,
                "tts:set" | "speech:credential:set" | "speech:credential:clear"
            )
        {
            send(
                &self.0.out,
                json!({"type":"speech:rejected","request_id":field(msg,"request_id"),
                "error":"Change speech settings in the main window."}),
            )
            .await?;
            return Ok(true);
        }
        self.0.session.dispatch(viewed, msg).await
    }

    pub(super) async fn cancel_transcription(&self, chat: &str) -> bool {
        self.0.review.clear();
        self.0.invalidate(Some(chat), None);
        self.0.session.cancel_transcription(chat).await
    }

    pub(super) fn close(&self) {
        self.0.close()
    }
}

impl Drop for SpeechPeer {
    fn drop(&mut self) {
        self.close()
    }
}

#[cfg(test)]
#[path = "speech_tests.rs"]
mod tests;
