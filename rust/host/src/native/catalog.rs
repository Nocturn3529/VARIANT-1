pub(super) use variant1_host::models::ModelCatalog as Catalog;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    #[test]
    fn requires_explicit_qualification_and_honors_denials() {
        let mut cfg = json!({"mode":"cloud","cloud":{"provider":"custom-local","model":"demo-a","custom_endpoints":[
            {"id":"custom-local","base_url":"http://127.0.0.1:5000/v1","model":"demo-a","models":["demo-b"]},
            {"id":"custom-remote","base_url":"https://example.invalid/v1","model":"demo-a"}]}});
        assert!(Catalog::from_settings(&cfg).unwrap().is_empty());
        cfg["action_surface"] = json!({"support_matrix":[
            {"profile":"trusted-local.v1","model":"demo-*","adapter":"openai.*","status":"developer"},
            {"profile":"trusted-local.v1","model":"demo-b","status":"revoked"}]});
        let selected = Catalog::from_settings(&cfg).unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected.default["model"], "demo-a");
        cfg["cloud"]["model"] = json!("demo-b");
        assert_eq!(Catalog::from_settings(&cfg).unwrap().default, Value::Null);
    }
}
