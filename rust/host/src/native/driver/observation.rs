use serde_json::Value;

pub(super) fn for_model(mut result: Value) -> Value {
    if result["schema"] != "variant1.kernel-execution.v1" {
        return result;
    }
    let shortened = ["truncation", "output_evidence"].iter().any(|section| {
        [
            "dropped_events",
            "dropped_bytes",
            "dropped_bodies",
            "worker_dropped_bytes",
        ]
        .iter()
        .any(|key| result[*section][*key].as_u64().is_some_and(|n| n > 0))
    });
    if !result["ledger"]["error"].is_null() {
        result["history_available"] = false.into();
    }
    if let Some(fields) = result.as_object_mut() {
        fields.retain(|key, value| match key.as_str() {
            "schema" | "status" | "execution_id" | "chat_id" | "kernel_generation" | "text"
            | "execution_count" | "history_available" => true,
            "error" => !value.is_null(),
            "artifacts" => value.as_array().is_some_and(|items| !items.is_empty()),
            "terminate" => value == true,
            "truncation" | "output_evidence" => shortened,
            _ => false,
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_receives_the_cell_output_without_private_runtime_details() {
        let result = json!({
            "schema":"variant1.kernel-execution.v1", "chat_id":"chat", "execution_id":"cell",
            "kernel_generation":4,"status":"ok","execution_count":9,"text":"Δ",
            "artifacts":[],"error":null,"terminate":false,"runtime_profile":{"path":"private"},
            "ledger":{"result_ref":"private"},"namespace_delta":{"added":["private"]},
            "truncation":{"admitted_bytes":2,"dropped_bytes":0},
            "output_evidence":{"events":1,"ref":"private"}, "internal_field":"private"
        });
        assert_eq!(
            for_model(result),
            json!({
                "schema":"variant1.kernel-execution.v1","chat_id":"chat","execution_id":"cell",
                "kernel_generation":4,"status":"ok","execution_count":9,"text":"Δ"
            })
        );
        let mount = json!({"schema":"variant1.astb.mount-selection.v1","category_id":"build"});
        assert_eq!(for_model(mount.clone()), mount);
    }

    #[test]
    fn shortened_output_keeps_evidence_and_errors_without_storage_paths() {
        for (section, field) in [
            ("truncation", "dropped_bytes"),
            ("truncation", "dropped_events"),
            ("output_evidence", "dropped_bodies"),
            ("output_evidence", "worker_dropped_bytes"),
        ] {
            let mut result = json!({
                "schema":"variant1.kernel-execution.v1","status":"error","text":"partial",
                "terminate":true,"error":{"message":"failed"},"artifacts":[{"ref":"chart"}],
                "ledger":{"error":"private storage path"},"truncation":{},
                "output_evidence":{"ref":"retained"}
            });
            result[section][field] = 1.into();
            let reply = for_model(result);
            assert_eq!(reply[section][field], 1);
            assert_eq!(reply["output_evidence"]["ref"], "retained");
            assert_eq!(reply["error"]["message"], "failed");
            assert_eq!(reply["artifacts"][0]["ref"], "chart");
            assert_eq!(reply["terminate"], true);
            assert_eq!(reply["history_available"], false);
            assert!(!reply.to_string().contains("private"));
        }
    }
}
