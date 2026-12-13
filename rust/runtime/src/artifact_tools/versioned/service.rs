use super::{source, ArtifactTools};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

impl ArtifactTools {
    fn service_request(
        &self,
        action: &str,
        id: &str,
        expected_version: Option<i64>,
        args: Value,
    ) -> Result<Value> {
        let work = self.work.as_ref().context("artifact work unavailable")?;
        ensure!(
            expected_version.is_none_or(|v| v > 0),
            "invalid artifact version"
        );
        let request = work.request(self, action, id, expected_version, &args);
        (work.apply)(&request)
    }

    pub fn get_specification(&self, artifact_id: &str, revision: Option<i64>) -> Result<Value> {
        let record =
            self.service_request("source", artifact_id, None, json!({"revision":revision}))?;
        source::read(self, artifact_id, revision, &record)
    }

    pub fn resolve_alias(&self, alias: &str) -> Result<Value> {
        self.service_request("resolve_alias", "", None, json!({"alias":alias}))
    }

    pub fn link(
        &self,
        artifact_id: &str,
        expected_version: i64,
        revision: Option<i64>,
        owner_kind: &str,
        owner_id: &str,
        role: &str,
    ) -> Result<Value> {
        self.service_request(
            "link",
            artifact_id,
            Some(expected_version),
            json!({"revision":revision,"owner_kind":owner_kind,"owner_id":owner_id,"role":role}),
        )
    }

    pub fn tombstone(&self, artifact_id: &str, expected_version: i64) -> Result<Value> {
        self.service_request("tombstone", artifact_id, Some(expected_version), json!({}))
    }
}
