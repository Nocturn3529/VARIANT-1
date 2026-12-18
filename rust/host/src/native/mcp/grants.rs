use super::{ensure, field, spec_digest, Context, Result, Value};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};
use variant1_runtime::mcp_registry::{validate_spec, CredentialRequest};
use zeroize::Zeroizing;

const UNAVAILABLE: &str = "MCP credential grant unavailable";

struct Grant {
    owner: String,
    generation: u64,
    digest: String,
    destination: String,
    transport: String,
    target: &'static str,
    fields: BTreeMap<String, String>,
    values: BTreeMap<String, Zeroizing<String>>,
}

impl Grant {
    fn prepare(owner: &str, server: &str, msg: &Value) -> Result<Self> {
        let spec = validate_spec(server, &msg["spec"])?;
        let digest = spec_digest(server, &spec)?;
        ensure!(msg["approved_spec_digest"] == digest, UNAVAILABLE);
        let transport = field(&spec, "transport");
        let (target, destination) = if transport == "stdio" {
            let path = spec["command"][0].as_str().context(UNAVAILABLE)?;
            ensure!(Path::new(path).is_absolute(), UNAVAILABLE);
            ("env", path)
        } else {
            ("headers", spec["url"].as_str().context(UNAVAILABLE)?)
        };
        let references = spec["credential_refs"][target]
            .as_object()
            .context(UNAVAILABLE)?;
        let supplied = msg["credential_values"].as_object().context(UNAVAILABLE)?;
        ensure!(
            (1..=32).contains(&references.len()) && supplied.len() <= references.len(),
            UNAVAILABLE
        );
        let mut values = BTreeMap::new();
        let mut fields = BTreeMap::new();
        for (name, binding) in references {
            let reference = binding
                .as_str()
                .or_else(|| binding["reference"].as_str())
                .context(UNAVAILABLE)?;
            let value = supplied
                .get(reference)
                .and_then(Value::as_str)
                .context(UNAVAILABLE)?;
            ensure!(
                !value.trim().is_empty()
                    && value.len() <= 8192
                    && !value.chars().any(char::is_control),
                UNAVAILABLE
            );
            fields.insert(name.clone(), reference.to_owned());
            values.insert(reference.to_owned(), Zeroizing::new(value.to_owned()));
        }
        ensure!(values.len() == supplied.len(), UNAVAILABLE);
        Ok(Self {
            owner: owner.into(),
            generation: 0,
            digest,
            destination: destination.into(),
            transport: transport.into(),
            target,
            fields,
            values,
        })
    }

    fn allows(&self, request: &CredentialRequest) -> bool {
        self.owner == request.chat_id
            && self.generation == request.generation
            && request.generation > 0
            && request.package_id.is_empty()
            && request.package_digest.is_empty()
            && self.digest == request.descriptor_digest
            && self.destination == request.destination
            && self.transport == request.transport
            && self.target == request.target
            && self.fields.get(&request.name) == Some(&request.reference)
    }
}

#[derive(Clone, Default)]
pub(in crate::native) struct Grants(Arc<Mutex<BTreeMap<String, Grant>>>);

impl Grants {
    pub(in crate::native) fn resolve(&self, request: &CredentialRequest) -> Result<Option<String>> {
        let state = self.0.lock().ok().context(UNAVAILABLE)?;
        Ok(state
            .get(&request.server_id)
            .filter(|g| g.allows(request))
            .and_then(|g| g.values.get(&request.reference))
            .map(|value| value.to_string()))
    }

    pub(in crate::native) fn revoke(&self, chat: &str, server: Option<&str>) {
        if let Ok(mut state) = self.0.lock() {
            state.retain(|id, grant| {
                grant.owner != chat || server.is_some_and(|selected| selected != id)
            });
        }
    }

    pub(in crate::native) fn clear(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.clear();
        }
    }

    pub(super) fn pending<'a>(
        &'a self,
        owner: &str,
        server: &'a str,
        msg: &Value,
    ) -> Result<Pending<'a>> {
        Ok(Pending {
            grants: self,
            server,
            staged: Some(Grant::prepare(owner, server, msg)?),
            armed: None,
        })
    }
}

pub(super) struct Pending<'a> {
    grants: &'a Grants,
    server: &'a str,
    staged: Option<Grant>,
    armed: Option<u64>,
}

impl Pending<'_> {
    pub(super) fn register(&mut self, row: &Value) -> Result<()> {
        let mut grant = self.staged.take().context(UNAVAILABLE)?;
        ensure!(
            row["id"] == self.server
                && row["descriptor_digest"] == grant.digest
                && row["transport"] == grant.transport,
            UNAVAILABLE
        );
        grant.generation = row["registry_generation"]
            .as_u64()
            .filter(|n| *n > 0)
            .context(UNAVAILABLE)?;
        let mut state = self.grants.0.lock().ok().context(UNAVAILABLE)?;
        ensure!(
            state.len() < 64 || state.contains_key(self.server),
            UNAVAILABLE
        );
        self.armed = Some(grant.generation);
        state.insert(self.server.to_owned(), grant);
        Ok(())
    }

    pub(super) fn commit(mut self, result: &Value) -> Result<()> {
        ensure!(
            self.armed.is_some()
                && result["server_id"] == self.server
                && result["status"] == "connected",
            UNAVAILABLE
        );
        self.armed = None;
        Ok(())
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some(generation) = self.armed {
            if let Ok(mut state) = self.grants.0.lock() {
                if state
                    .get(self.server)
                    .is_some_and(|grant| grant.generation == generation)
                {
                    state.remove(self.server);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const URL: &str = "https://fixture.invalid/mcp";

    fn input() -> (Value, Value) {
        let spec = json!({"transport":"http","url":URL,
            "credential_refs":{"headers":{"Authorization":{"reference":"demo","prefix":"Bearer "}}}});
        let digest = spec_digest("fixture", &spec).unwrap();
        (
            json!({"spec":spec,"approved_spec_digest":digest,"credential_values":{"demo":"fake-value"}}),
            json!({"id":"fixture","descriptor_digest":digest,"registry_generation":5,"transport":"streamable_http"}),
        )
    }

    fn request(row: &Value) -> CredentialRequest {
        CredentialRequest {
            server_id: "fixture".into(),
            chat_id: "chat".into(),
            generation: 5,
            package_id: "".into(),
            package_digest: "".into(),
            descriptor_digest: row["descriptor_digest"].as_str().unwrap().into(),
            destination: URL.into(),
            transport: "streamable_http".into(),
            target: "headers".into(),
            name: "Authorization".into(),
            reference: "demo".into(),
        }
    }

    #[test]
    fn every_part_of_the_authority_must_match() {
        let grants = Grants::default();
        let (msg, row) = input();
        let mut pending = grants.pending("chat", "fixture", &msg).unwrap();
        assert!(grants.resolve(&request(&row)).unwrap().is_none());
        pending.register(&row).unwrap();
        pending
            .commit(&json!({"status":"connected","server_id":"fixture"}))
            .unwrap();
        assert_eq!(
            grants.resolve(&request(&row)).unwrap().as_deref(),
            Some("fake-value")
        );
        for i in 0..11 {
            let mut req = request(&row);
            match i {
                0 => req.chat_id.push('X'),
                1 => req.server_id.push('X'),
                2 => req.generation += 1,
                3 => req.package_id.push('X'),
                4 => req.package_digest.push('X'),
                5 => req.descriptor_digest.push('X'),
                6 => req.destination.push('X'),
                7 => req.target = "env".to_string(),
                8 => req.name.push('X'),
                9 => req.reference.push('X'),
                _ => req.transport.push('X'),
            }
            assert!(grants.resolve(&req).unwrap().is_none());
        }
        grants.revoke("other", None);
        assert!(grants.resolve(&request(&row)).unwrap().is_some());
        grants.revoke("chat", None);
        assert!(grants.resolve(&request(&row)).unwrap().is_none());
    }

    #[test]
    fn drop_retires_only_its_own_reservation() {
        let grants = Grants::default();
        let (msg, mut row) = input();
        let mut old = grants.pending("chat", "fixture", &msg).unwrap();
        old.register(&row).unwrap();
        let mut replacement = grants.pending("chat", "fixture", &msg).unwrap();
        row["registry_generation"] = 6.into();
        replacement.register(&row).unwrap();
        drop(old);
        let mut req = request(&row);
        assert!(grants.resolve(&req).unwrap().is_none());
        req.generation = 6;
        assert!(grants.resolve(&req).unwrap().is_some());
        drop(replacement);
        assert!(grants.resolve(&req).unwrap().is_none());
    }
}
