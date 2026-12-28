mod switch;
pub(in crate::native) use switch::SwitchTarget;

use super::{
    cloud::Generation, document, field, local, Catalog, ChatProfile, ModelCatalog, Snapshot,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};
use variant1_host::{credentials::subscription, models::DesktopProvider, sessions::SessionStore};

const STALE: &str = "The selected model changed. Refresh the model list and try again.";

pub(super) fn stamps(settings: &Value) -> Result<BTreeMap<String, String>> {
    let cloud = &settings["cloud"];
    let mut base = Sha256::new();
    base.update(b"variant1.selection.v1\0");
    serde_json::to_writer(
        &mut base,
        &[
            &settings["action_surface"]["support_matrix"],
            &settings["astb"]["support_matrix"],
            &cloud["context_windows"],
        ],
    )?;
    let mut result = BTreeMap::new();
    let custom = cloud["custom_endpoints"]
        .as_array()
        .into_iter()
        .flatten()
        .take(64);
    for (id, endpoint) in ChatProfile::builtin_providers()
        .chain(ChatProfile::subscription_providers())
        .chain(DesktopProvider::all().map(DesktopProvider::id))
        .chain([super::foundry::ID])
        .map(|id| (id, &Value::Null))
        .chain(
            custom
                .filter(|v| field(v, "id").starts_with("custom-"))
                .map(|v| (field(v, "id"), v)),
        )
    {
        let mut h = base.clone();
        let fixed = ChatProfile::builtin_base(id)
            .or_else(|| ChatProfile::subscription_base(id))
            .or_else(|| DesktopProvider::named(id).map(DesktopProvider::base));
        serde_json::to_writer(&mut h, &(id, fixed, endpoint))?;
        for group in [
            "credential_pools",
            "keys",
            "credential_revisions",
            "pool_cursors",
            "pool_strategies",
            "provider_options",
        ] {
            serde_json::to_writer(&mut h, &cloud[group].get(id))?;
            h.update([0]);
        }
        let account = &cloud["oauth"][id];
        if let Some(principal) =
            subscription::principal(id, account).filter(|_| subscription::available(cloud, id))
        {
            serde_json::to_writer(&mut h, &principal)?;
        } else {
            serde_json::to_writer(&mut h, account)?;
        }
        if id == super::foundry::ID {
            serde_json::to_writer(&mut h, &cloud[super::foundry::MODEL])?;
        }
        if id == subscription::google::PROVIDER {
            serde_json::to_writer(&mut h, &cloud["provider_options"].get("google-antigravity"))?;
        }
        if id == "xai" {
            serde_json::to_writer(&mut h, &cloud["xai_credential_policy"])?;
        }
        result.insert(id.to_owned(), format!("{:x}", h.finalize()));
    }
    Ok(result)
}

#[derive(Clone)]
pub(in crate::native) struct RoutePin {
    chat: Option<String>,
    route: Value,
    projection: Value,
    stamp: Option<String>,
    controls: Value,
    selected: Arc<Generation>,
    listing: Arc<ModelCatalog>,
    receipt: Option<Value>,
    server: Option<Arc<super::attachment::Server>>,
}

impl RoutePin {
    pub(in crate::native) fn connection(&self) -> Option<&variant1_host::models::LocalAttachment> {
        self.server.as_ref().map(|s| &s.socket)
    }

    pub(in crate::native) fn projection_route(&self) -> Value {
        self.projection.clone()
    }
}

impl Snapshot<'_> {
    pub(in crate::native) fn projection_route(&self, route: &Value) -> Option<Value> {
        if route["mode"] == "local" {
            if self.attachment_required {
                return self
                    .server
                    .as_ref()
                    .filter(|s| s.matches(route))
                    .map(|s| s.socket.profile().projection_route("local", ""));
            }
            return self
                .catalog
                .local
                .projection_route(local::requested(route)?);
        }
        Some(
            self.state
                .models
                .profile_for(route)?
                .projection_route(field(route, "provider"), ""),
        )
    }

    fn checked_controls(&self, route: &Value) -> Result<Value> {
        if route["mode"] == "local" {
            return Ok(Value::Null);
        }
        let item = self.resolve(route).context(STALE)?;
        Ok(json!([
            item.limit,
            item.reasoning_options(),
            self.state.models.normalized_route(route)
        ]))
    }

    pub(super) fn binding(&self, chat: &str, provider: &str) -> Option<String> {
        if chat.is_empty() || !self.state.chat_scoped(provider) {
            return None;
        }
        let stamp = self.state.stamps.get(provider)?;
        let group = self.provider_profile(provider)?;
        let mut hash = Sha256::new();
        hash.update(b"variant1.account-choice.v1\0");
        serde_json::to_writer(&mut hash, &(chat, provider, stamp, &group["models"])).ok()?;
        Some(format!("{:x}", hash.finalize()))
    }

    pub(in crate::native) fn check_choice(&self, chat: &str, request: &Value) -> Result<()> {
        let provider = field(request, "provider");
        if self.state.chat_scoped(provider) {
            let expected = self.binding(chat, provider).context(STALE)?;
            ensure!(request["expected_account_binding"] == expected, STALE);
        } else {
            ensure!(request.get("expected_account_binding").is_none(), STALE);
        }
        Ok(())
    }

    fn evidence(&self, route: &Value) -> Option<Value> {
        let provider = field(route, "provider");
        if route["mode"] != "cloud" || provider.starts_with("custom-") {
            return None;
        }
        let stamp = self.state.stamps.get(provider)?;
        if self.state.chat_scoped(provider) {
            self.provider_profile(provider)?;
            let projection = self.projection_route(route)?;
            return Some(
                json!({"provider_stamp":stamp,"detail":{"id":route["model"],"wire_identity":projection["wire_identity"]}}),
            );
        }
        let row = self
            .state
            .reported
            .get(provider)?
            .iter()
            .find(|row| row["id"] == route["model"])?;
        Some(json!({"provider_stamp":stamp,"detail":row}))
    }

    fn restore(
        &mut self,
        settings: &Value,
        id: &str,
        route: &Value,
        receipt: &Value,
    ) -> Result<()> {
        let provider = field(route, "provider");
        let detail = &receipt["detail"];
        let options = &settings["cloud"]["provider_options"][provider];
        ensure!(
            route["mode"] == "cloud"
                && !self.state.chat_scoped(provider)
                && !provider.starts_with("custom-")
                && (options.get("models").is_none() || DesktopProvider::named(provider).is_some())
                && self
                    .state
                    .stamps
                    .get(provider)
                    .is_some_and(|s| receipt["provider_stamp"] == *s)
                && (provider != DesktopProvider::LmStudio.id()
                    || !DesktopProvider::LmStudio.uses_key(&settings["cloud"]))
                && !self.state.connections.contains_key(provider)
                && !self.state.reported.contains_key(provider)
                && detail["id"] == route["model"]
                && detail["id"].is_string(),
            STALE
        );
        let mut scoped = (*self.state).clone();
        Arc::make_mut(&mut scoped.reported).insert(provider.into(), vec![detail.clone()]);
        let restored = scoped.effective(settings)?;
        ensure!(restored.profile_for(route).is_some(), STALE);
        scoped.models = Arc::new(restored);
        self.owner = Some(id.to_owned());
        self.state = Arc::new(scoped);
        Ok(())
    }
}

impl Catalog {
    pub(in crate::native) fn for_session(
        &self,
        s: &SessionStore,
        id: &str,
        route: &Value,
    ) -> Result<Snapshot<'_>> {
        let mut view = self.snapshot();
        if s.requires_local_attachment(id)? {
            ensure!(route["mode"] == "local", "local_attachment_required");
            view.attachment_required = true;
            view.server = self.attached(id, route, None).ok();
        } else if route["mode"] == "cloud" && view.state.chat_scoped(field(route, "provider")) {
            let evidence = view.evidence(route).context(STALE)?;
            ensure!(
                s.model_receipt(id, route)?.as_ref() == Some(&evidence),
                STALE
            );
            view.owner = Some(id.into());
            view.reviewed_route = Some(route.clone());
        } else if route["mode"] == "cloud" && view.resolve(route).is_none() {
            if let Some(receipt) = s.model_receipt(id, route)? {
                self.inspect_cloud(|settings| {
                    ensure!(Arc::ptr_eq(&view.listing, &self.snapshot().listing), STALE);
                    view.restore(settings, id, route, &receipt)
                })?;
            }
        }
        Ok(view)
    }

    pub(in crate::native) fn pin_for_turn(
        &self,
        s: &SessionStore,
        id: &str,
        route: &Value,
        owner: Option<&str>,
    ) -> Result<RoutePin> {
        let view = self.for_session(s, id, route)?;
        if view.attachment_required {
            ensure!(
                view.server
                    .as_ref()
                    .is_some_and(|server| Some(server.owner.as_str()) == owner),
                "local_attachment_required"
            );
        }
        Self::pin_view(view, Some(id), route)
    }

    pub(in crate::native) fn delegable(route: &Value) -> bool {
        route.is_object()
            && !subscription::chat_scoped(field(route, "provider"))
            && route.get("_local_attachment_v1").is_none()
            && route.get("expected_account_binding").is_none()
            && route.get("account_binding").is_none()
    }

    pub(in crate::native) fn pin(
        &self,
        session: Option<(&SessionStore, &str)>,
        route: &Value,
    ) -> Result<RoutePin> {
        let view = match session {
            Some((s, id)) => self.for_session(s, id, route)?,
            None => {
                let view = self.snapshot();
                ensure!(
                    Self::delegable(route) && !view.state.chat_scoped(field(route, "provider")),
                    STALE
                );
                view
            }
        };
        ensure!(!view.attachment_required, "local_attachment_required");
        Self::pin_view(view, session.map(|(_, id)| id), route)
    }

    fn pin_view(view: Snapshot<'_>, chat: Option<&str>, route: &Value) -> Result<RoutePin> {
        let projection = view.projection_route(route).context(STALE)?;
        let controls = view.checked_controls(route)?;
        let stamp = view.state.stamps.get(field(route, "provider")).cloned();
        let receipt = view.evidence(route);
        Ok(RoutePin {
            chat: chat.map(str::to_owned),
            route: route.clone(),
            projection,
            stamp,
            controls,
            selected: view.state,
            listing: view.listing,
            receipt,
            server: view.server,
        })
    }

    pub(in crate::native) fn pinned(
        &self,
        pin: &RoutePin,
        route: &Value,
        chat_id: &str,
    ) -> Result<Snapshot<'_>> {
        ensure!(
            pin.route == *route && pin.chat.as_ref().is_none_or(|id| id == chat_id),
            STALE
        );
        let mut view = self.snapshot();
        if let Some(expected) = &pin.server {
            let current = self.attached(chat_id, route, Some(&expected.owner))?;
            ensure!(Arc::ptr_eq(&current, expected), STALE);
            view.attachment_required = true;
            view.server = Some(current);
        }
        let provider = field(route, "provider");
        ensure!(
            provider != subscription::google::PROVIDER || self.google().is_some(),
            STALE
        );
        ensure!(pin.stamp.as_ref() == view.state.stamps.get(provider), STALE);
        if provider == DesktopProvider::LmStudio.id() {
            ensure!(
                match (&pin.selected.lmstudio, &view.state.lmstudio) {
                    (Some(earlier), Some(current)) => earlier.same(current) && current.live(),
                    (None, None) => true,
                    _ => false,
                },
                STALE
            );
        }
        if Arc::ptr_eq(&view.listing, &pin.listing) {
            if !Arc::ptr_eq(&pin.selected.models, &view.listing) {
                view.owner = Some(pin.chat.clone().context(STALE)?);
                view.state = pin.selected.clone();
            }
        } else if route["mode"] == "cloud" && view.resolve(route).is_none() {
            let receipt = pin.receipt.as_ref().context(STALE)?;
            ensure!(pin.chat.is_some(), STALE);
            self.inspect_cloud(|settings| {
                ensure!(Arc::ptr_eq(&view.listing, &self.snapshot().listing), STALE);
                view.restore(settings, chat_id, route, receipt)
            })?;
        }
        ensure!(
            view.projection_route(route).as_ref() == Some(&pin.projection)
                && view.checked_controls(route)? == pin.controls
                && ((DesktopProvider::named(provider).is_none()
                    && !view.state.chat_scoped(provider))
                    || view.evidence(route) == pin.receipt),
            STALE
        );
        if view.state.chat_scoped(provider) {
            view.owner = Some(pin.chat.clone().context(STALE)?);
            view.reviewed_route = Some(route.clone());
        }
        Ok(view)
    }

    pub(in crate::native) fn save_session(
        &self,
        s: &SessionStore,
        id: &str,
        request: &Value,
    ) -> Result<Value> {
        let old = s.model_route(id)?.unwrap_or(Value::Null);
        let candidate = self.snapshot();
        let view = if request["mode"] == "cloud"
            && !candidate.state.chat_scoped(field(request, "provider"))
            && request["provider"] == old["provider"]
            && request["model"] == old["model"]
        {
            self.for_session(s, id, &old)?
        } else {
            candidate
        };
        let _writer = self.writer.lock().ok().context(STALE)?;
        ensure!(Arc::ptr_eq(&view.listing, &self.snapshot().listing), STALE);
        if request["mode"] == "local" {
            let route = self.normalized_route(request).context(STALE)?;
            s.set_model_route(id, &route)?;
            return Ok(route);
        }
        let (route, evidence) = document::inspect(&self.dir, |settings| {
            self.verify_cloud(settings)?;
            view.check_choice(id, request)?;
            let route = view.state.models.normalized_route(request).context(STALE)?;
            if request.get("type").is_none() {
                let mut choice = request.clone();
                choice
                    .as_object_mut()
                    .context(STALE)?
                    .remove("expected_account_binding");
                ensure!(route == choice, "model pin changed");
            }
            let provider = field(&route, "provider");
            let evidence = view.evidence(&route).filter(|_| {
                DesktopProvider::named(provider).is_some()
                    || view.state.chat_scoped(provider)
                    || settings["cloud"]["provider_options"][provider]
                        .get("models")
                        .is_none()
            });
            Ok((route, evidence))
        })?;
        s.set_model_route_checked(id, &route, evidence.as_ref())?;
        Ok(route)
    }
}
