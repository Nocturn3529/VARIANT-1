use super::{desktop::DesktopLease, Grant};
use crate::models::{
    attachment::SingleConnection, desktop::origin, lmstudio, ChatProfile, ResponseError,
};
use reqwest::Client;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::{Mutex, MutexGuard};

struct Connection {
    transport: SingleConnection,
    client: Client,
    base: String,
    source: Arc<DesktopLease>,
    models: Vec<Value>,
    permit: Mutex<()>,
}

#[derive(Clone)]
pub struct DesktopSession(Arc<Connection>);

impl DesktopSession {
    pub(in crate::models) fn verified(
        grant: &Grant,
        base: &str,
        models: &[Value],
        transport: SingleConnection,
        client: Client,
    ) -> Option<Self> {
        if models.is_empty()
            || origin(base, lmstudio::BASE).is_none()
            || !grant.current_desktop()
            || !transport.live()
        {
            return None;
        }
        Some(Self(Arc::new(Connection {
            transport,
            client,
            base: base.to_owned(),
            source: grant.desktop.clone()?,
            models: models.to_vec(),
            permit: Mutex::new(()),
        })))
    }

    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn revoke(&self) {
        self.0.transport.revoke();
    }

    pub(in crate::models) async fn revoked(&self) {
        self.0.transport.revoked().await;
    }

    pub fn live(&self) -> bool {
        self.0.transport.live()
    }

    pub fn authorize(&self, mut profile: ChatProfile) -> Result<ChatProfile, ResponseError> {
        if !self.live()
            || profile.builtin != Some(lmstudio::PROVIDER)
            || profile.base_url() != self.0.base
            || profile.url() != format!("{}/chat/completions", self.0.base)
            || !profile
                .contract
                .as_ref()
                .is_some_and(|contract| self.0.models.contains(&contract.row))
        {
            return Err(ResponseError::Configuration);
        }
        let grant = profile.grant.as_mut().ok_or(ResponseError::Configuration)?;
        if !grant.current_desktop()
            || grant.desktop_session.is_some()
            || !grant
                .desktop
                .as_ref()
                .is_some_and(|lease| self.0.source.matches(lease))
        {
            return Err(ResponseError::Configuration);
        }
        grant.desktop_session = Some(self.clone());
        Ok(profile)
    }

    pub(in crate::models) async fn acquire(
        &self,
        grant: &Grant,
    ) -> Result<Request<'_>, ResponseError> {
        let permit = self.0.permit.lock().await;
        if !self.live()
            || !grant.current_desktop()
            || !grant
                .desktop_session
                .as_ref()
                .is_some_and(|link| self.same(link))
        {
            return Err(ResponseError::Configuration);
        }
        Ok(Request {
            link: self,
            _permit: permit,
            complete: false,
        })
    }
}

pub(in crate::models) struct Request<'a> {
    link: &'a DesktopSession,
    _permit: MutexGuard<'a, ()>,
    complete: bool,
}

impl Request<'_> {
    pub(in crate::models) fn client(&self) -> Client {
        self.link.0.client.clone()
    }

    pub(in crate::models) fn finish(mut self, grant: &Grant) -> Result<(), ResponseError> {
        if !self.link.live() || !grant.current_desktop() {
            return Err(ResponseError::Configuration);
        }
        self.complete = true;
        Ok(())
    }
}

impl Drop for Request<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.link.revoke();
        }
    }
}
