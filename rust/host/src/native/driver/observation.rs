use serde_json::{json, Value};

const SELECTION: &str = "variant1.astb.mount-selection.v1";

pub(super) fn mounted(doc: &Value) -> Value {
    let (chat, category) = if doc["schema"] == SELECTION {
        (&doc["chat_id"], &doc["category_id"])
    } else {
        (&doc["session"]["chat_id"], &doc["selected_category_id"])
    };
    let unchanged = doc["unchanged"] == true;
    let mut result = json!({
        "schema":SELECTION, "chat_id":chat, "category_id":category,
        "catalog_release_id":doc["catalog_release_id"], "mount_revision":doc["mount_revision"],
        "unchanged":unchanged,
    });
    if unchanged {
        result["guidance"] =
            "This category is already mounted. Execute Python code now or choose another category."
                .into();
        return result;
    }
    let enabled = doc["mutation"]["authority"]["effective_write_enabled"] == true;
    result["mount_card"] = doc["mount_card"].clone();
    result["mutation"] = json!({"authority":{"effective_write_enabled":enabled}});
    result["guidance"] = if enabled {
        "Mutation is on. Correct ordinary argument errors directly. Adapt a failed callable with `toolbelt.mutate(toolbelt.last_failure(), using=helper, invoke={...})` or retain a helper with `toolbelt.synthesize(helper, invoke={...})`."
    } else {
        "Mutation is off."
    }.into();
    result
}

pub(super) fn for_model(mut result: Value) -> Value {
    if result["schema"] == SELECTION {
        return mounted(&result);
    }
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
    let mount = result
        .get("mount")
        .filter(|selection| {
            selection["schema"] == SELECTION
                && selection["unchanged"] == false
                && selection["mount_card"].is_string()
                && selection["chat_id"].is_string()
                && selection["chat_id"] == result["chat_id"]
                && result["terminate"] != true
        })
        .map(mounted);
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
        if let Some(mount) = mount {
            fields.insert("mount".into(), mount);
        }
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
        assert_eq!(for_model(mount)["category_id"], "build");
    }

    #[test]
    fn only_changed_authorized_cards_accompany_cell_replies() {
        let mut value = json!({
            "schema":"variant1.kernel-execution.v1","chat_id":"c","status":"error",
            "mount":{"schema":SELECTION,"chat_id":"c","category_id":"build",
                "mount_card":"Build mounted","unchanged":false,
                "mutation":{"authority":{"effective_write_enabled":true,"revision":"private"},
                            "drafts":"private"},"other":"private"}
        });
        let reply = for_model(value.clone());
        assert_eq!(reply["mount"]["mount_card"], "Build mounted");
        assert_eq!(
            reply["mount"]["mutation"]["authority"]["effective_write_enabled"],
            true
        );
        assert!(!reply.to_string().contains("private"));
        for (field, invalid) in [
            ("chat_id", json!("other")),
            ("schema", json!("other")),
            ("unchanged", json!(true)),
            ("mount_card", json!({"path":"private"})),
        ] {
            let mut bad = value.clone();
            bad["mount"][field] = invalid;
            assert!(for_model(bad).get("mount").is_none());
        }
        value["terminate"] = true.into();
        assert!(for_model(value.clone()).get("mount").is_none());
        value["mount"]["unchanged"] = true.into();
        let repeat = for_model(value["mount"].take());
        assert!(repeat["guidance"]
            .as_str()
            .unwrap()
            .contains("already mounted"));
        assert!(repeat.get("mount_card").is_none() && repeat.get("mutation").is_none());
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
