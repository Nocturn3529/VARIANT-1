use super::{artifact, digest, Cell, Receipt, Report, MAX_ITEMS};
use crate::{
    broker::ToolCall,
    files::{committed_receipt, output_identity, verify_output},
};
use serde_json::{json, Value};
use std::path::Path;

pub(in crate::broker) fn saved_artifact(call: &ToolCall, result: &Value) -> Value {
    let mut record = json!({"schema":"variant1.saved-artifact.v1","ref":result["ref"]});
    if let Some(path) = result["destination"].as_str().map(Path::new) {
        if let Ok(proof) = output_identity(&call.cwd, path) {
            record["project_identity"] = proof["project_identity"].clone();
            record["file"] =
                json!({"path":path,"after_sha256":result["sha256"],"parent":proof["parent"]});
        }
    }
    record
}

fn action(file: &Value) -> Option<&'static str> {
    let before = file["before_sha256"].as_str()?;
    if !before.is_empty() && !digest(before) {
        return None;
    }
    let after = file.get("after_sha256")?;
    if after.is_null() {
        return (!before.is_empty()).then_some("delete");
    }
    if !digest(after.as_str()?) || after == before {
        return None;
    }
    Some(if before.is_empty() { "add" } else { "update" })
}

impl Report<'_> {
    fn output(&mut self, row: &mut Value, cell: &Cell, metadata: &Value, file: &Value) {
        let earlier = self.earlier(cell);
        row["verification"] = if earlier { "earlier" } else { "unverified" }.into();
        if self.scope.project.is_none() || earlier {
            return;
        }
        let latest = file["path"]
            .as_str()
            .is_some_and(|path| self.paths.insert(path.to_owned()));
        if let Some((path, status)) = verify_output(
            &cell.root,
            &metadata["project_identity"],
            file,
            latest,
            &mut self.bytes,
        ) {
            row["path"] = path.into();
            row["verification"] = status.into();
        }
    }

    pub(super) fn patch(&mut self, receipt: &Receipt, cell: &Cell) -> bool {
        let meta = &receipt.metadata;
        let op = &meta["broker_operation"];
        let Some(batch) = meta["files"]
            .as_array()
            .filter(|items| (1..=50).contains(&items.len()))
        else {
            return false;
        };
        if op["chat_id"] != self.scope.chat
            || op["run_id"] != self.scope.run
            || op["outer_tool_call_id"] != receipt.call
            || (op["nested_call_id"] != receipt.nested
                && op["idempotency_key"].as_str().is_none_or(str::is_empty))
            || !meta["preview_digest"].as_str().is_some_and(digest)
            || !meta["approval_id"]
                .as_str()
                .and_then(|s| s.strip_prefix("patch_"))
                .is_some_and(|s| s.len() == 48 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            || !committed_receipt(self.journal, &cell.root, meta).unwrap_or(false)
            || !batch.iter().all(|file| action(file).is_some())
        {
            return false;
        }
        let Some(id) = meta["transaction_id"].as_str() else {
            return false;
        };
        if op["nested_call_id"] != receipt.nested || !self.patches.insert(id.into()) {
            return true;
        }
        for (index, file) in batch.iter().enumerate() {
            if self.items.len() >= MAX_ITEMS {
                self.truncated = true;
                break;
            }
            let action = action(file).unwrap();
            let mut row = self.row(
                &format!("{id}:{index}"),
                "patch",
                "ok",
                "Approved file patch",
            );
            row["action"] = action.into();
            self.output(&mut row, cell, meta, file);
            self.items.push(row);
        }
        true
    }

    fn verified_blob(&mut self, reference: &str) -> bool {
        let Ok(item) = self.artifacts.stat(reference, Some(self.scope.chat), false) else {
            return false;
        };
        if item.bytes > self.blobs {
            return false;
        }
        self.blobs -= item.bytes;
        self.artifacts
            .copy_verified(
                reference,
                self.scope.chat,
                item.bytes,
                std::io::sink(),
                &|| Ok(()),
            )
            .is_ok()
    }

    pub(super) fn export(&mut self, receipt: &Receipt, cell: &Cell) {
        let data = &receipt.metadata;
        let Some(reference) = data["ref"].as_str().filter(|s| artifact(s)) else {
            return;
        };
        let mut row = self.row(&receipt.id, "artifact", "ok", "Saved artifact");
        if self.verified_blob(reference) {
            row["artifact_ref"] = reference.into()
        }
        if reference.strip_prefix("artifact://sha256/") == data["file"]["after_sha256"].as_str() {
            self.output(&mut row, cell, data, &data["file"]);
        } else {
            row["verification"] = "unverified".into();
        }
        self.items.push(row);
    }

    pub(super) fn blob(&mut self, key: &str, reference: &str, earlier: bool) {
        let mut row = self.row(key, "artifact", "ok", "Cell output");
        let verified = self.verified_blob(reference);
        if verified {
            row["artifact_ref"] = reference.into()
        }
        row["verification"] = if earlier {
            "earlier"
        } else if verified {
            "current"
        } else {
            "unverified"
        }
        .into();
        self.items.push(row);
    }
}
