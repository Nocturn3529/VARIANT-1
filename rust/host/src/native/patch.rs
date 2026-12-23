use super::review::{Channel, Policy};
use anyhow::{ensure, Result};
use serde_json::json;
use variant1_runtime::broker::ToolRegistry;

pub(super) fn register(registry: &mut ToolRegistry, policy: Policy) -> Result<()> {
    registry.review_patch(move |call, preview, cancel| {
        let policy = policy.clone();
        Box::pin(async move {
            ensure!(
                preview["schema"] == "variant1.patch-review.v1"
                    && preview["complete"] == true
                    && preview["chat_id"] == call.chat_id
                    && preview["run_id"] == call.run_id
                    && preview["kernel_generation"] == call.generation
                    && preview["workspace_revision"] == call.workspace_revision
                    && preview["workspace_root_ids"] == call.workspace_root_ids
                    && preview["origin"] == call.origin
                    && preview["scope"] == call.owner["scope"]
                    && preview["cwd"].as_str().map(std::path::Path::new)
                        == Some(call.cwd.as_path())
                    && preview["files"]
                        .as_array()
                        .is_some_and(|files| (1..=50).contains(&files.len())),
                "incomplete patch review"
            );
            let approval = preview["approval_id"].clone();
            let digest = preview["preview_digest"].clone();
            if policy
                .review(Channel::Patch, &call, preview, &cancel)
                .await?
                .is_none()
            {
                return Ok(json!({"approved":false}));
            }
            Ok(json!({"approved":true,"approval_id":approval,"preview_digest":digest}))
        })
    })
}
