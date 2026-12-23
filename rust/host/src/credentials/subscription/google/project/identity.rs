use super::{
    catalog::Object, decode, operation_name, valid_project, Check, EnrollmentUnconfirmed, Identity,
    Route, INVALID,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{de::IgnoredAny, Deserialize};
use serde_json::Value;
use std::time::Duration;
use tokio::time::{sleep, timeout};

const FREE: &str = "free-tier";
const DENIED: &str = "Google AI subscription access is unavailable.";

#[derive(Deserialize)]
struct Tier {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    cloudaicompanion_project: Option<String>,
    paid_tier: Option<Object<Tier>>,
    current_tier: Option<Object<Tier>>,
    #[serde(default)]
    allowed_tiers: Vec<Object<Tier>>,
    #[serde(default)]
    ineligible_tiers: Vec<Value>,
    error: Option<IgnoredAny>,
}

impl Status {
    fn tier(&self) -> Option<&str> {
        self.paid_tier
            .as_ref()
            .or(self.current_tier.as_ref())
            .map(|Object(tier)| tier.id.as_str())
    }

    fn free_allowed(&self) -> bool {
        self.tier().is_none()
            && self
                .allowed_tiers
                .iter()
                .filter(|Object(t)| t.id == FREE)
                .count()
                == 1
            && !self.ineligible_tiers.iter().any(|v| v["id"] == FREE)
    }

    fn verify(&self, bound: &mut Option<String>, access: &str) -> Result<()> {
        ensure!(
            self.error.is_none()
                && self.allowed_tiers.len() <= 128
                && self.ineligible_tiers.len() <= 128
                && self.ineligible_tiers.iter().all(Value::is_object),
            INVALID
        );
        for Object(tier) in self.paid_tier.iter().chain(&self.current_tier) {
            let id = &tier.id;
            ensure!(
                (1..=96).contains(&id.len())
                    && id.as_bytes()[0].is_ascii_alphanumeric()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    && !id.contains(access),
                INVALID
            );
        }
        if let Some(project) = &self.cloudaicompanion_project {
            bind(bound, project, access)?;
        } else {
            ensure!(bound.is_none() && self.tier().is_none(), INVALID);
        }
        Ok(())
    }
}

fn bind(bound: &mut Option<String>, id: &str, access: &str) -> Result<()> {
    ensure!(
        valid_project(id)
            && !id.contains(access)
            && bound.as_deref().is_none_or(|owner| owner == id),
        INVALID
    );
    if bound.is_none() {
        *bound = Some(id.to_owned());
    }
    Ok(())
}

#[derive(Deserialize)]
struct Operation {
    #[serde(default)]
    done: bool,
    name: Option<String>,
    error: Option<Object<Failure>>,
    response: Option<Object<Completion>>,
}

#[derive(Deserialize)]
struct Failure {
    code: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Completion {
    cloudaicompanion_project: Option<Value>,
    tier_id: Option<String>,
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct User {
    id: Option<String>,
    email: Option<String>,
    verified_email: Option<bool>,
    error: Option<IgnoredAny>,
}

impl User {
    fn subject(self, access: &str) -> Result<String> {
        ensure!(
            self.error.is_none() && self.verified_email != Some(false),
            INVALID
        );
        if let Some(id) = self.id {
            ensure!(
                (1..=256).contains(&id.len())
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
                    && !id.contains(access),
                INVALID
            );
            return Ok(format!("id:{id}"));
        }
        let email = self.email.context(INVALID)?;
        let (local, host) = email.split_once('@').context(INVALID)?;
        ensure!(
            self.verified_email == Some(true)
                && !local.is_empty()
                && !host.is_empty()
                && !host.contains('@')
                && email.len() <= 254
                && email.bytes().all(|b| b.is_ascii_graphic())
                && !email.contains(access),
            INVALID
        );
        Ok(format!("email:{email}"))
    }
}

impl<F: Fn() -> bool + Send> Check<'_, F> {
    async fn load(&mut self, bound: &mut Option<String>) -> Result<Status> {
        let status: Status = decode(&self.request(Route::Load(None)).await?)?;
        status.verify(bound, self.access)?;
        if status.paid_tier.is_none() && status.cloudaicompanion_project.is_some() {
            let scoped: Status = decode(&self.request(Route::Load(bound.as_deref())).await?)?;
            scoped.verify(bound, self.access)?;
            ensure!(status.tier().is_none() || scoped.tier().is_some(), INVALID);
            return Ok(scoped);
        }
        Ok(status)
    }

    async fn finish(&mut self, mut operation: Operation, bound: &mut Option<String>) -> Result<()> {
        let mut pinned = None;
        loop {
            if let Some(name) = operation.name {
                ensure!(
                    operation_name(&name)
                        && !name.contains(self.access)
                        && pinned.as_ref().is_none_or(|id| id == &name),
                    INVALID
                );
                pinned = Some(name);
            } else {
                ensure!(operation.done, INVALID);
            }
            if operation.done {
                if let Some(Object(error)) = operation.error {
                    if operation.response.is_none() && error.code > 0 {
                        self.enrolling = false;
                    }
                    bail!(DENIED);
                }
                if let Some(Object(reply)) = operation.response {
                    ensure!(reply.error.is_none(), INVALID);
                    if let Some(project) = reply.cloudaicompanion_project {
                        let id = project
                            .as_str()
                            .or_else(|| project["id"].as_str())
                            .context(INVALID)?;
                        bind(bound, id, self.access)?;
                    }
                    ensure!(reply.tier_id.is_none_or(|id| id == FREE), INVALID);
                }
                return Ok(());
            }
            ensure!(
                operation.error.is_none() && operation.response.is_none(),
                INVALID
            );
            let name = pinned.as_deref().context(INVALID)?;
            sleep(Duration::from_secs(1)).await;
            operation = decode(&self.request(Route::Poll(name)).await?)?;
        }
    }

    async fn resolve(
        &mut self,
        expected: Option<&str>,
        allow_free_enrollment: bool,
    ) -> Result<Identity> {
        ensure!(expected.is_none_or(valid_project), INVALID);
        let mut bound = expected.map(str::to_owned);
        let mut status = self.load(&mut bound).await?;
        if status.tier().is_none() {
            ensure!(
                expected.is_none() && allow_free_enrollment && status.free_allowed(),
                DENIED
            );
            let operation = decode(&self.request(Route::Enroll).await?)?;
            timeout(Duration::from_secs(60), self.finish(operation, &mut bound))
                .await
                .map_err(|_| anyhow!(INVALID))??;
            status = self.load(&mut bound).await?;
            ensure!(
                status.paid_tier.is_none() && status.tier() == Some(FREE),
                INVALID
            );
        }
        let tier = status.tier().context(DENIED)?.to_owned();
        let project_id = status.cloudaicompanion_project.context(INVALID)?;
        let user: User = decode(&self.request(Route::User).await?)?;
        let account_id = user.subject(self.access)?;
        self.current()?;
        Ok(Identity {
            project_id,
            tier,
            account_id,
        })
    }

    pub(super) async fn identify(
        mut self,
        expected: Option<&str>,
        allow_free_enrollment: impl Into<super::super::Enrollment>,
    ) -> Result<Identity> {
        self.approval = allow_free_enrollment.into();
        match self.resolve(expected, self.approval.approved()).await {
            Err(_) if self.enrolling => Err(EnrollmentUnconfirmed.into()),
            result => result,
        }
    }
}
