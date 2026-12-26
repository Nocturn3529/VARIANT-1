use super::{document, field, local, Catalog, RoutePin, STALE};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use variant1_host::{
    models::{RequestKind, RequestPolicy},
    sessions::{ModelSwitch, SessionStore},
};

pub(in crate::native) struct SwitchTarget {
    pub(in crate::native) route: Value,
    pub(in crate::native) projection: Value,
    pub(in crate::native) limit: Option<u64>,
    pub(in crate::native) activation: Option<Value>,
    policy: RequestPolicy,
    cloud: Option<RoutePin>,
}

impl SwitchTarget {
    pub(in crate::native) fn admits(&self, history: &[Value]) -> bool {
        history.is_empty()
            || self
                .policy
                .preflight(
                    RequestKind::Chat,
                    self.cloud.is_none(),
                    self.limit,
                    history,
                    None,
                )
                .is_ok()
    }
}

impl Catalog {
    pub(in crate::native) fn switch_target(
        &self,
        store: &SessionStore,
        switch: &ModelSwitch,
        request: &Value,
        main: bool,
    ) -> Result<SwitchTarget> {
        let id = switch.head().session_id.as_str();
        if request["mode"] == "local" {
            self.inspect_runtime(|_| Ok(()))?;
            let target = self.requested_local(request).context(STALE)?;
            let model = field(&target, "path");
            let status = self.local.status();
            let activation = if self.normalized_route(request).is_none() {
                ensure!(main && status["switching"] == false, STALE);
                Some(json!({
                    "expected_current_model":field(&status,"model"),
                    "expected_instance":field(&status,"instance_id"),
                    "expected_file_identity":self.local.file_identity(model)?,
                    "mmproj":field(&target,"mmproj"),
                }))
            } else {
                None
            };
            let (projection, limit) = self.local.prospective_projection(model).context(STALE)?;
            let mut route = projection.clone();
            route
                .as_object_mut()
                .context(STALE)?
                .remove("wire_identity");
            ensure!(route["model"] == model, STALE);
            return Ok(SwitchTarget {
                route,
                projection,
                limit: Some(limit),
                activation,
                policy: self.snapshot().state.policy,
                cloud: None,
            });
        }
        ensure!(request["mode"] == "cloud", STALE);
        self.inspect_cloud(|_| Ok(()))?;
        let candidate = self.snapshot();
        let workspace = candidate.state.chat_scoped(field(request, "provider"));
        ensure!(!workspace || main, STALE);
        let view = match switch.previous() {
            Some(old)
                if !workspace
                    && old["mode"] == "cloud"
                    && request["provider"] == old["provider"]
                    && request["model"] == old["model"] =>
            {
                self.for_session(store, id, old)?
            }
            _ => candidate,
        };
        view.check_choice(id, request)?;
        let route = view.state.models.normalized_route(request).context(STALE)?;
        let pin = if workspace || store.requires_local_attachment(id)? {
            Self::pin_view(view, Some(id), &route)?
        } else {
            self.pin(Some((store, id)), &route)?
        };
        let checked = self.pinned(&pin, &route, id)?;
        ensure!(
            checked.state.models.normalized_route(request).as_ref() == Some(&route),
            STALE
        );
        let limit = checked.resolve(&route).context(STALE)?.limit;
        Ok(SwitchTarget {
            route,
            projection: pin.projection_route(),
            limit,
            activation: None,
            policy: checked.state.policy,
            cloud: Some(pin),
        })
    }

    pub(in crate::native) fn commit_switch(
        &self,
        store: &SessionStore,
        switch: &ModelSwitch,
        target: &SwitchTarget,
        history: &[Value],
        cursor: Option<&Value>,
        cancelled: impl Fn() -> bool,
    ) -> Result<()> {
        let route = &target.route;
        let id = &switch.head().session_id;
        let projection = |limit| cursor.map(|head| (history, head, limit));
        let view = target
            .cloud
            .as_ref()
            .map(|pin| self.pinned(pin, route, id))
            .transpose()?;
        let _writer = self.writer.lock().ok().context(STALE)?;
        document::inspect_then(
            &self.dir,
            |settings| {
                self.verify_cloud(settings)?;
                if let Some(view) = view {
                    ensure!(
                        Arc::ptr_eq(&view.listing, &self.snapshot().listing)
                            && view.state.models.normalized_route(route).as_ref() == Some(route),
                        STALE
                    );
                    let provider = field(route, "provider");
                    if view.state.chat_scoped(provider) {
                        view.provider_profile(provider).context(STALE)?;
                    }
                    let evidence = view.evidence(route).filter(|_| {
                        view.state.chat_scoped(provider)
                            || settings["cloud"]["provider_options"][provider]
                                .get("models")
                                .is_none()
                    });
                    Ok((evidence, target.limit.unwrap_or(32_768)))
                } else {
                    ensure!(
                        *self.local_settings.lock().ok().context(STALE)?
                            == local::digest(settings)?,
                        STALE
                    );
                    let (identity, actual) = self
                        .local
                        .prospective_projection(field(route, "model"))
                        .context(STALE)?;
                    ensure!(
                        identity == target.projection
                            && self.normalized_route(route).as_ref() == Some(route),
                        STALE
                    );
                    ensure!(
                        history.is_empty()
                            || target
                                .policy
                                .preflight(RequestKind::Chat, true, Some(actual), history, None)
                                .is_ok(),
                        STALE
                    );
                    Ok((None, actual))
                }
            },
            |(evidence, limit)| {
                ensure!(!cancelled(), STALE);
                store.commit_model_switch(switch, route, evidence.as_ref(), projection(limit))
            },
        )
    }

    pub(in crate::native) fn commit_activation(
        &self,
        store: &SessionStore,
        switch: &ModelSwitch,
        target: &SwitchTarget,
        projection: Option<(&[Value], &Value, u64)>,
        cancelled: impl Fn() -> bool,
    ) -> Result<()> {
        let review = target.activation.as_ref().context(STALE)?;
        let model = field(&target.route, "model");
        ensure!(
            target.cloud.is_none()
                && review["expected_file_identity"] == self.local.file_identity(model)?,
            STALE
        );
        let _writer = self.writer.lock().ok().context(STALE)?;
        let mut current = self.local_settings.lock().ok().context(STALE)?;
        *current = document::update_then(
            &self.dir,
            |settings| {
                self.verify_cloud(settings)?;
                ensure!(
                    *current == local::digest(settings)?
                        && !cancelled()
                        && store.model_switch_current(switch)?,
                    STALE
                );
                if settings.get("local").is_none() {
                    settings["local"] = json!({})
                }
                let config = settings["local"].as_object_mut().context(STALE)?;
                config.insert("model".into(), model.into());
                config.insert("mmproj".into(), review["mmproj"].clone());
                local::digest(settings)
            },
            || {
                ensure!(!cancelled(), STALE);
                store.commit_model_switch(switch, &target.route, None, projection)
            },
        )?;
        Ok(())
    }
}
