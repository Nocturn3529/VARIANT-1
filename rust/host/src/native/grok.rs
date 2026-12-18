mod acp;
pub(super) mod control;
mod files;
mod install;
mod running;
pub(super) mod sessions;

use super::{field, secret, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Weak,
    time::{Duration, Instant},
};

const LIFETIME: Duration = Duration::from_secs(60);
const PLUGIN: &str = "variant1-peers";
const SETUP: &str = "peers:grok:setup";

#[derive(Clone)]
pub(super) struct Config {
    executable: PathBuf,
    home: PathBuf,
    discovery: PathBuf,
    profile: PathBuf,
    bridge: PathBuf,
    runs: std::sync::Arc<running::Runs>,
    controls: control::Registry,
}

impl Config {
    pub(super) fn selected(profile: &Path) -> Option<Self> {
        let path = |name| {
            env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        Some(Self {
            executable: path("VARIANT1_RUST_GROK_EXECUTABLE")?,
            home: path("VARIANT1_RUST_GROK_HOME")?,
            discovery: path("VARIANT1_RUST_PEER_DISCOVERY")?,
            profile: profile.to_owned(),
            bridge: env::current_exe().ok()?,
            runs: Default::default(),
            controls: Default::default(),
        })
    }

    fn source(&self) -> PathBuf {
        self.home.join("plugins").join(PLUGIN)
    }
}

pub(super) struct Review {
    id: String,
    request: String,
    profile: String,
    chat: String,
    scope: Weak<()>,
    deadline: Instant,
    state: files::Snapshot,
}

impl Review {
    fn preview(&self, config: &Config) -> Value {
        let previous = &self.state.previous;
        let action = if previous.is_empty() {
            "install"
        } else if previous == &self.profile {
            "repair"
        } else {
            "switch"
        };
        json!({"review":{"schema":"variant1.grok-setup.v1","review_id":self.id,"action":action,
            "expires_in_ms":LIFETIME.as_millis(),"profile_id":self.profile,"previous_profile_id":previous,
            "executable":config.executable,"executable_sha256":self.state.digest,"bridge_executable":config.bridge,
            "adapter_path":config.source(),"discovery_dir":config.discovery}})
    }

    fn matches(&self, msg: &Value, profile: &str, scope: &Weak<()>) -> bool {
        msg.as_object().is_some_and(|o| o.len() == 7)
            && msg["confirmed"] == true
            && msg["request_id"] != self.request
            && msg["chat_id"] == self.chat
            && msg["review_id"] == self.id
            && msg["replace_profile_id"] == self.state.previous
            && msg["expected_profile_id"] == self.profile
            && self.profile == profile
            && self.scope.ptr_eq(scope)
            && Instant::now() < self.deadline
    }
}

impl Native {
    async fn grok_profile(&self, chat: &str, request: &str) -> Option<String> {
        let probe = json!({"type":"peers:grok:status","chat_id":chat,"request_id":request});
        let status = self.peers.handle(&probe, None, &[]).await?;
        status["result"]["profile_id"]
            .as_str()
            .filter(|_| status["ok"] == true && status["result"]["published"] == true)
            .map(str::to_owned)
    }

    pub(super) async fn setup_grok(&self, peer: &mut Peer, msg: &Value) -> Value {
        let request = field(msg, "request_id");
        let chat = &peer.viewed;
        let mut reply = json!({"type":"peers:result","operation":"grok:setup","chat_id":chat,"request_id":request,
            "ok":false,"error":{"code":"grok_setup_unavailable","commit_state":"not_committed",
            "message":"Check the adapter location and refresh the setup review in this chat."}});
        let pending = peer.grok_review.take();
        let Some(config) = self.grok.clone() else {
            return reply;
        };
        if request.is_empty()
            || request.len() > 128
            || msg["request_id"] != request
            || msg["type"] != SETUP
            || !request
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
        {
            return reply;
        }
        let Some(scope) = self.review_scope(chat, &peer.id) else {
            return reply;
        };
        let Some(profile) = self.grok_profile(chat, request).await else {
            return reply;
        };
        let value = if msg["review"] == true && msg.as_object().is_some_and(|o| o.len() == 4) {
            let reader = config.clone();
            let Ok(Ok(state)) = tokio::task::spawn_blocking(move || reader.snapshot()).await else {
                return reply;
            };
            let Ok(id) = secret() else {
                return reply;
            };
            let review = Review {
                id,
                request: request.into(),
                profile,
                chat: chat.clone(),
                scope,
                deadline: Instant::now() + LIFETIME,
                state,
            };
            let value = review.preview(&config);
            peer.grok_review = Some(review);
            value
        } else {
            let Some(review) = pending.filter(|r| r.matches(msg, &profile, &scope)) else {
                return reply;
            };
            let out = peer.out.clone();
            let stop = self.stopping.clone();
            let result = tokio::task::spawn_blocking(move || {
                config.install(review, || out.is_closed() || *stop.borrow())
            })
            .await;
            match result {
                Ok(Ok(())) => {
                    json!({"adapter":"grok-peer-bridge","installed":true,"profile_id":profile,"viewer_chat_id":chat})
                }
                Ok(Err(install::Failure::Rejected)) => return reply,
                _ => {
                    reply["error"] = json!({"code":"grok_setup_unconfirmed","commit_state":"unknown",
                        "message":"Setup could not be confirmed. Inspect the Grok plugin before trying again."});
                    return reply;
                }
            }
        };
        reply["ok"] = true.into();
        reply["result"] = value;
        reply.as_object_mut().unwrap().remove("error");
        reply
    }
}
