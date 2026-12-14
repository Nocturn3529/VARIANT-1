mod diagnostics;
use diagnostics::Problem;

use super::{document, local, Catalog, ChatProfile};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use variant1_host::{
    models::{InputSize, LocalAttachment, RequestKind},
    sessions::{ModelSwitch, SessionStore},
};

const TTL: Duration = Duration::from_secs(30);
const STALE: &str = "local_attachment_required";

#[derive(Clone, PartialEq)]
struct Target {
    runtime: String,
    endpoint: String,
    model: String,
    context: u64,
}

pub(super) fn supported(runtime: &str) -> bool {
    matches!(runtime, "vllm" | "sglang" | "mlx" | "openai_compatible")
}

impl Target {
    fn read(settings: &Value) -> Option<Self> {
        Self::check(settings).ok()
    }

    fn check(settings: &Value) -> Result<Self, Problem> {
        use Problem::*;
        if settings["mode"] != "local"
            || settings["local"].get("enabled").is_some_and(|v| v != true)
        {
            return Err(LocalMode);
        }
        let inference = &settings["inference"];
        let runtime = inference["runtime"]
            .as_str()
            .filter(|r| supported(r))
            .ok_or(Runtime)?;
        let row = inference["runtimes"]
            .get(runtime)
            .and_then(Value::as_object)
            .ok_or(Runtime)?;
        if row.get("api_key_env").is_some_and(|v| v != "") || row.contains_key("api_key") {
            return Err(Anonymous);
        }
        if !row.keys().all(|k| {
            matches!(
                k.as_str(),
                "model" | "context_size" | "api_key_env" | "endpoint"
            )
        }) {
            return Err(Unsupported);
        }
        let model = row
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| LocalAttachment::valid_model(m))
            .ok_or(Model)?;
        let context = row
            .get("context_size")
            .and_then(Value::as_u64)
            .filter(|size| (2048..=1_048_576).contains(size))
            .ok_or(ContextSize)?;
        let raw = row
            .get("endpoint")
            .and_then(Value::as_str)
            .ok_or(Endpoint)?;
        let base = raw.strip_suffix('/').unwrap_or(raw);
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let port = base
            .strip_prefix("http://127.0.0.1:")
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or(Endpoint)?;
        if port == 0 || base != format!("http://127.0.0.1:{port}") {
            return Err(Endpoint);
        }
        let endpoint = format!("{base}/v1");
        let profile = ChatProfile::local(&endpoint, model, None)
            .and_then(|p| p.with_local_runtime(runtime))
            .map_err(|_| Unsupported)?;
        if !LocalAttachment::qualified(&profile, settings) {
            return Err(Unsupported);
        }
        Ok(Self {
            runtime: runtime.into(),
            endpoint,
            model: model.into(),
            context,
        })
    }

    fn route(&self) -> Value {
        json!({"mode":"local","provider":"local","model":self.model})
    }

    fn preview(&self, id: &str) -> Value {
        json!({
            "schema":"variant1.local-attachment.v1","review_id":id,"expires_in_ms":TTL.as_millis(),
            "runtime_id":self.runtime,"model":self.model,"endpoint":self.endpoint,"context_size":self.context
        })
    }
}

pub(in crate::native) struct Server {
    pub(super) owner: String,
    target: Target,
    pub(in crate::native) socket: LocalAttachment,
}

impl Server {
    pub(super) fn matches(&self, route: &Value) -> bool {
        self.socket.live() && self.target.route() == *route
    }

    pub(super) fn status(&self) -> Value {
        json!({"ready":true,"model":self.target.model,"runtime":self.target.runtime,
               "effective_context":self.target.context,"effective_context_source":"configured"})
    }
}

pub(in crate::native) struct Review {
    pub(in crate::native) switch: ModelSwitch,
    target: Target,
    pub(in crate::native) queue: u64,
    disconnect: bool,
    request: String,
    id: String,
    issued: Instant,
    cancel: variant1_runtime::bridge::Cancellation,
}

impl Review {
    pub(in crate::native) fn chat(&self) -> &str {
        &self.switch.head().session_id
    }

    pub(in crate::native) async fn connect(&self) -> Result<LocalAttachment> {
        let target = &self.target;
        let remaining = TTL.checked_sub(self.issued.elapsed()).context(STALE)?;
        tokio::select! {
            biased;
            _ = self.cancel.cancelled()=>anyhow::bail!(STALE),
            _ = tokio::time::sleep(remaining)=>anyhow::bail!(STALE),
            result=LocalAttachment::connect(&target.endpoint,&target.model,&target.runtime)=>result,
        }
    }
}

struct Checking(Arc<Review>);

impl Drop for Checking {
    fn drop(&mut self) {
        self.0.cancel.cancel();
    }
}

#[derive(Default)]
struct Entries {
    active: HashMap<String, Arc<Server>>,
    pending: HashMap<String, Arc<Review>>,
    checking: HashMap<String, Checking>,
}

impl Entries {
    fn retire(&mut self, chat: &str) {
        self.pending.retain(|_, r| r.chat() != chat);
        self.checking.retain(|_, r| r.0.chat() != chat);
        if let Some(server) = self.active.remove(chat) {
            server.socket.revoke();
        }
    }

    fn valid(&self, owner: &str, review: &Review) -> bool {
        review.issued.elapsed() < TTL
            && self
                .checking
                .get(owner)
                .is_some_and(|r| std::ptr::eq(r.0.as_ref(), review))
            && match self.active.get(review.chat()) {
                Some(server) => {
                    review.disconnect && server.owner == owner && server.target == review.target
                }
                None => !review.disconnect,
            }
    }
}

#[derive(Default)]
pub(in crate::native) struct Servers(Mutex<Entries>);
impl Servers {
    pub(in crate::native) fn detach_chat(&self, chat: &str) {
        self.0.lock().unwrap().retire(chat);
    }
    pub(in crate::native) fn detach_owner(&self, owner: &str) {
        let mut book = self.0.lock().unwrap();
        book.pending.remove(owner);
        book.checking.remove(owner);
        let chats: Vec<_> = book
            .active
            .iter()
            .filter(|(_, s)| s.owner == owner)
            .map(|(id, _)| id.clone())
            .collect();
        for chat in chats {
            book.retire(&chat)
        }
    }
    pub(in crate::native) fn shutdown(&self) {
        let mut book = self.0.lock().unwrap();
        for server in book.active.values() {
            server.socket.revoke()
        }
        *book = Entries::default();
    }
    pub(in crate::native) fn attached(&self, chat: &str) -> bool {
        self.0.lock().unwrap().active.contains_key(chat)
    }

    pub(in crate::native) fn take(&self, owner: &str) -> Option<Arc<Review>> {
        let mut book = self.0.lock().unwrap();
        book.checking.remove(owner);
        book.pending.remove(owner)
    }

    pub(in crate::native) fn release(&self, owner: &str, review: &Arc<Review>) {
        let mut book = self.0.lock().unwrap();
        if book
            .checking
            .get(owner)
            .is_some_and(|r| Arc::ptr_eq(&r.0, review))
        {
            book.checking.remove(owner);
        }
    }

    pub(in crate::native) fn claim(
        &self,
        owner: &str,
        request: &str,
        chat: &str,
        disconnect: bool,
        proof: &Value,
        review: &Arc<Review>,
    ) -> Result<()> {
        let mut book = self.0.lock().unwrap();
        ensure!(
            review.chat() == chat
                && review.request != request
                && review.disconnect == disconnect
                && review.issued.elapsed() < TTL
                && review.target.preview(&review.id) == *proof,
            STALE
        );
        book.checking
            .insert(owner.to_owned(), Checking(review.clone()));
        if !book.valid(owner, review) {
            book.checking.remove(owner);
            anyhow::bail!(STALE)
        }
        Ok(())
    }
}

impl Catalog {
    pub(in crate::native) fn review_attachment(
        &self,
        owner: &str,
        request: &str,
        switch: ModelSwitch,
        queue: u64,
        id: String,
    ) -> Result<Value> {
        let chat = &switch.head().session_id;
        let target = self
            .inspect_runtime(|settings| Ok(Target::check(settings)))
            .inspect_err(|_| self.servers.detach_chat(chat))?;
        let route = switch.previous().cloned().unwrap_or(Value::Null);
        let mut book = self.servers.0.lock().unwrap();
        if book.active.get(chat).is_some_and(|s| {
            !s.socket.live() || Some(&s.target) != target.as_ref().ok() || s.target.route() != route
        }) {
            book.retire(chat);
        }
        let disconnect = book.active.contains_key(chat);
        ensure!(
            book.active.get(chat).is_none_or(|s| s.owner == owner),
            STALE
        );
        let target = match target {
            Ok(value) => value,
            Err(problem) => {
                return Ok(json!({"available":false,"attached":false,"route":route,
                "unavailable_reason":problem.code()}))
            }
        };
        let doc = target.preview(&id);
        book.pending.retain(|_, p| p.issued.elapsed() < TTL);
        ensure!(book.pending.len() < 32, STALE);
        book.pending.insert(
            owner.into(),
            Arc::new(Review {
                switch,
                target,
                queue,
                disconnect,
                request: request.into(),
                id,
                issued: Instant::now(),
                cancel: Default::default(),
            }),
        );
        Ok(json!({"available":true,"attached":disconnect,"route":route,"review":doc}))
    }

    pub(in crate::native) fn check_attachment(
        &self,
        store: &SessionStore,
        owner: &str,
        review: &Review,
    ) -> Result<()> {
        ensure!(
            self.servers.0.lock().unwrap().valid(owner, review)
                && store.model_switch_current(&review.switch)?,
            STALE
        );
        if !review.disconnect {
            let target = &review.target;
            let profile = ChatProfile::local(&target.endpoint, &target.model, None)?
                .with_local_runtime(&target.runtime)?;
            let pin = profile.projection_route("local", "");
            let projection = store.inspect_projection(review.switch.head(), &pin)?;
            let history = projection["messages"].as_array().context(STALE)?;
            if !history.is_empty() {
                ensure!(InputSize::projected(history) <= target.context, STALE);
                self.snapshot().state.policy.preflight(
                    RequestKind::Chat,
                    true,
                    Some(target.context),
                    history,
                    None,
                )?;
            }
        }
        self.inspect_runtime(|settings| {
            ensure!(
                Target::read(settings).as_ref() == Some(&review.target),
                STALE
            );
            Ok(())
        })
        .inspect_err(|_| self.servers.detach_chat(review.chat()))
    }

    pub(in crate::native) fn finish_attachment(
        &self,
        store: &SessionStore,
        owner: &str,
        review: &Review,
        socket: Option<LocalAttachment>,
        current: impl Fn() -> bool,
    ) -> Result<Value> {
        let _writer = self.writer.lock().ok().context(STALE)?;
        document::inspect_then(
            &self.dir,
            |settings| {
                self.verify_cloud(settings)?;
                ensure!(
                    local::digest(settings)? == *self.local_settings.lock().ok().context(STALE)?
                        && Target::read(settings).as_ref() == Some(&review.target),
                    STALE
                );
                Ok(())
            },
            |()| {
                let mut book = self.servers.0.lock().unwrap();
                let chat = review.chat();
                let target = &review.target;
                ensure!(
                    book.valid(owner, review) && review.disconnect == socket.is_none() && current(),
                    STALE
                );
                let route = target.route();
                if let Some(socket) = socket {
                    ensure!(
                        socket.live()
                            && socket.profile().model() == target.model
                            && socket.profile().base_url() == target.endpoint,
                        STALE
                    );
                    store.commit_local_attachment(&review.switch, &route)?;
                    book.retire(chat);
                    if !current() {
                        socket.revoke();
                        anyhow::bail!(STALE)
                    }
                    book.active.insert(
                        chat.into(),
                        Arc::new(Server {
                            owner: owner.into(),
                            target: target.clone(),
                            socket,
                        }),
                    );
                } else {
                    ensure!(store.model_switch_current(&review.switch)?, STALE);
                    book.retire(chat);
                }
                Ok(json!({"available":true,"attached":!review.disconnect,"route":route}))
            },
        )
        .inspect_err(|_| self.servers.detach_chat(review.chat()))
    }

    pub(super) fn attached(
        &self,
        chat: &str,
        route: &Value,
        owner: Option<&str>,
    ) -> Result<Arc<Server>> {
        let server = self
            .servers
            .0
            .lock()
            .unwrap()
            .active
            .get(chat)
            .cloned()
            .context(STALE)?;
        ensure!(
            owner.is_none_or(|id| server.owner == id) && server.matches(route),
            STALE
        );
        if !self
            .inspect_runtime(|settings| Ok(Target::read(settings).as_ref() == Some(&server.target)))
            .unwrap_or(false)
        {
            server.socket.revoke();
            anyhow::bail!(STALE)
        }
        ensure!(server.socket.live(), STALE);
        Ok(server)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Value {
        json!({
            "mode": "local", "local": {},
            "inference":{"runtime":"mlx","runtimes":{"mlx":{
                "endpoint":"http://127.0.0.1:2345","model":"team/model","context_size":8192
            }}},
            "action_surface":{"support_matrix":[{"profile":"trusted-local.v1","provider":"local",
                "model":"team/model","adapter":"mlx.openai_chat_completions","status":"developer"}]}
        })
    }

    #[test]
    fn only_the_reviewed_literal_address_and_anonymous_request_are_eligible() {
        let source = settings();
        let target = Target::read(&source).unwrap();
        assert_eq!(target.endpoint, "http://127.0.0.1:2345/v1");
        for address in [
            "https://127.0.0.1:2345",
            "http://localhost:2345",
            "http://127.0.0.1:02345",
            "http://127.0.0.1:2345/v1/other",
            "http://127.0.0.1:2345/v1?query",
            "http://127.0.0.1:2345/#metadata",
            "http://other@127.0.0.1:2345",
            "http://127.0.0.1:0",
            "http://127.0.0.1:65536",
            "http://127.0.0.1:2345/v1//",
        ] {
            let mut doc = settings();
            doc["inference"]["runtimes"]["mlx"]["endpoint"] = address.into();
            assert!(Target::read(&doc).is_none(), "{address}");
        }
        for (key, value) in [
            ("model", json!("team/../model")),
            ("api_key_env", json!("OTHER")),
            ("api_key", json!("unexpected")),
            ("headers", json!({})),
            ("context_size", json!(2047)),
            ("context_size", json!(1_048_577)),
            ("context_size", json!("8192")),
        ] {
            let mut doc = settings();
            doc["inference"]["runtimes"]["mlx"][key] = value;
            assert!(Target::read(&doc).is_none(), "{key}");
        }
    }

    #[test]
    fn a_support_denial_or_changed_registration_prevents_review() {
        let mut doc = settings();
        let seal = local::digest(&doc).unwrap();
        doc["inference"]["runtimes"]["mlx"]["endpoint"] = "http://127.0.0.1:3456".into();
        assert_ne!(local::digest(&doc).unwrap(), seal);
        doc["action_surface"]["support_matrix"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "profile":"trusted-local.v1","provider":"local","model":"*","status":"disabled"
            }));
        assert!(Target::read(&doc).is_none());
        let mut doc = settings();
        doc["local"]["enabled"] = false.into();
        assert!(Target::read(&doc).is_none());
        let mut doc = settings();
        doc["mode"] = "cloud".into();
        assert!(Target::read(&doc).is_none());
    }
}
