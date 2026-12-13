use anyhow::Result;
use serde_json::{json, Value};
use std::path::Path;
use variant1_runtime::{
    bridge::Cancellation,
    mutation::contract::{self, error_code},
    mutation_worker::MutationWorkerClient,
};

fn worker(root: &Path) -> Result<Option<MutationWorkerClient>> {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let python = app.join(if cfg!(windows) {
        "backend/.venv/Scripts/python.exe"
    } else {
        "backend/.venv/bin/python"
    });
    if !python.is_file() {
        eprintln!(
            "Skipping mutation contract worker tests without the checkout Python environment"
        );
        return Ok(None);
    }
    Ok(Some(MutationWorkerClient::source(app, root)?))
}

fn seeds() -> Vec<Value> {
    vec![
        json!({"alias":"read_file","category_id":"build","position":1,"slot_id":"r/build/1","schema_revision":"s","handler_revision":"h","effect_class":"read",
            "signature":"read_file(path, limit=None)","params":{"limit":{"type":"integer","default":5,"maximum":50},"path":{"type":"string","required":true}}}),
        json!({"alias":"docs","category_id":"operate","position":2,"slot_id":"r/operate/2","schema_revision":"s","handler_revision":"h","effect_class":"write",
        "methods":[
            {"name":"inspect","operation":"lookup","params":{"id":{"type":"string","required":true}},"effect_class":"read"},
            {"alias":"change","signature":"change(zeta, alpha, limit=None)","params":{"zeta":{"type":"string","required":true},"alpha":{"type":"string","required":true},"limit":{"type":"integer"}}}
        ]}),
        json!({"alias":"toolbelt","methods":[{"alias":"search"}]}),
    ]
}

fn contracts() -> Result<Value> {
    contract::build_proxy_contracts(
        "r",
        &seeds(),
        &[],
        "",
        "",
        Some(&contract::hidden_dispatch()),
    )
}

#[test]
fn public_schema_and_runtime_validation_preserve_bounds_order_and_types() -> Result<()> {
    let raw = contract::atomic_schema_from_params(&json!({
        "labels":{"type":"list","required":true,"items":{"type":"str","minLength":2,"pattern":"^[A-Z]"}},
        "config":{"type":"dict","properties":{"flag":{"type":"bool"}},"additionalProperties":false},
        "count":{"type":"int","minimum":9007199254740993u64,"required":true},
        "ratio":{"type":"float","exclusiveMinimum":0.0,"maximum":1.0}
    }));
    let (schema, params) = contract::public_schema(&raw)?;
    assert_eq!(schema["required"], json!(["count", "labels"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(params["count"]["required"], true);
    assert_eq!(params["config"]["required"], false);
    let arguments =
        json!({"labels":["Aé"],"count":9007199254740993u64,"config":{"flag":false},"ratio":1});
    assert_eq!(
        contract::normalize_arguments(&schema, &arguments)?,
        arguments
    );
    for (field, value) in [
        ("labels", json!(["a"])),
        ("count", json!(9007199254740992u64)),
        ("config", json!({"flag":1})),
        ("ratio", json!(0)),
        ("extra", json!(1)),
        ("count", json!(true)),
        ("config", Value::Null),
    ] {
        let mut invalid = arguments.clone();
        invalid[field] = value;
        assert!(contract::normalize_arguments(&schema, &invalid).is_err());
    }
    for name in ["yield", "class", "_deadline_ms", "a-b", "表"] {
        let invalid = json!({"type":"object","properties":{(name):{"type":"string"}}});
        assert_eq!(
            error_code(&contract::public_schema(&invalid).unwrap_err()),
            "invalid_schema"
        );
    }
    let too_large = json!({"type":"object","properties":{},"description":"x".repeat(16*1024)});
    assert_eq!(
        error_code(&contract::public_schema(&too_large).unwrap_err()),
        "schema_quota"
    );
    Ok(())
}

#[test]
fn overlay_refs_keep_seed_target_and_scope_sibling_methods_and_private_dispatch() -> Result<()> {
    let overlays = vec![
        json!({"declared_kind":"method","catalog_release_id":"r","slot_id":"r/operate/2","slot_version":7,
            "methods":{"inspect":{"alias":"inspect","params":{}},"change":{"alias":"change","params":{"path":{"type":"string","required":true}}}}}),
        json!({"declared_kind":"create","catalog_release_id":"r","slot_id":"r/build/7","slot_version":2,"alias":"local",
            "params":{"alpha":{"required":true},"zeta":{"required":true}},"parameter_order":["zeta","alpha"]}),
    ];
    let rows = contract::build_proxy_contracts(
        "r",
        &seeds(),
        &overlays,
        "r/operate/2",
        "docs.inspect",
        Some(&contract::hidden_dispatch()),
    )?;
    assert_eq!(
        rows["tools.read_file"]["parameters"],
        json!(["path", "limit"])
    );
    assert_eq!(
        rows["tools.read_file"]["ref"]["ref_id"],
        "cap_33cbdf9a57a5ac1eafbd72c30482"
    );
    assert_eq!(
        rows["docs.inspect"]["fixed_arguments"]["operation"],
        "lookup"
    );
    assert_eq!(rows["docs.inspect"]["ref"]["slot_version"], 0);
    assert_eq!(
        rows["docs.change"]["ref"]["ref_id"],
        "cap_2ec5f0e82e953a54e8fff6b2605c"
    );
    assert_eq!(
        rows["docs.change"]["fixed_arguments"]["__mutation_method"],
        "change"
    );
    assert_eq!(rows["docs.change"]["argument_envelope"], true);
    assert_eq!(rows["tools.local"]["parameters"], json!(["zeta", "alpha"]));
    assert_eq!(rows[contract::REMOTE_PROXY]["ref"]["slot_id"], Value::Null);
    assert!(rows.get("toolbelt.search").is_none());
    let projected = contract::worker_proxy_contracts(&rows);
    assert_eq!(
        projected[contract::REMOTE_PROXY]["internal_role"],
        "remote_handle_dispatch"
    );
    assert_eq!(
        projected["tools.read_file"]["param_specs"]["limit"],
        json!({"type":"integer","required":false,"default":5})
    );
    for row in projected.as_object().unwrap().values() {
        for private in ["ref", "fixed_arguments", "argument_envelope", "slot_id"] {
            assert!(row.get(private).is_none())
        }
    }
    let base = contract::build_proxy_contracts("r", &seeds(), &overlays, "r/build/7", "", None)?;
    assert!(base.get("tools.local").is_none());
    assert!(base.get(contract::REMOTE_PROXY).is_none());
    assert_eq!(
        contract::slot_parameter_order(&seeds()[1], "change", "method"),
        ["zeta", "alpha", "limit"]
    );
    Ok(())
}

fn proposal(source: &str) -> Value {
    json!({
        "kind":"create","purpose":"   inspect entries  ","source":source,"alias":"inspect_entries",
        "catalog_release_id":"r","slot_id":"r/build/7","category_id":"build","position":7,
        "schema":{"type":"object","properties":{"zeta":{"type":"string"},"alpha":{"type":"string"},"count":{"type":"integer"}},"required":["zeta","alpha"]}
    })
}

#[tokio::test]
async fn prepare_and_validate_use_cpython_ast_without_executing_candidate_code() -> Result<()> {
    let root = tempfile::tempdir()?;
    let Some(worker) = worker(root.path())? else {
        return Ok(());
    };
    let token = Cancellation::default();
    let contracts = contracts()?;
    let source = r#"
raise RuntimeError("inspection ran user code")
def helper(zeta,alpha,*,count=1):
    text="tools.not_a_proxy()"
    return tools.read_file(zeta,count),docs.inspect(alpha)
def run(arguments):
    return helper(**arguments)
"#;
    let draft = contract::prepare(&worker, &proposal(source), &contracts, &token).await?;
    assert_eq!(draft["parameter_order"], json!(["zeta", "alpha", "count"]));
    assert_eq!(draft["purpose"], "inspect entries");
    assert_eq!(
        draft["dependencies"],
        json!([contracts["docs.inspect"], contracts["tools.read_file"]])
    );
    let report = contract::validate(&worker, source, &token).await?;
    assert_eq!(report["ok"], true);
    assert_eq!(report["source_sha256"], draft["source_sha256"]);
    assert_eq!(report["language_policy"], "full-python.same-user.v1");
    let unknown = proposal("def run(arguments): return tools.missing()");
    assert_eq!(
        error_code(
            &contract::prepare(&worker, &unknown, &contracts, &token)
                .await
                .unwrap_err()
        ),
        "unknown_proxy"
    );
    let malformed = "def run(arguments: return";
    let draft = contract::prepare(&worker, &proposal(malformed), &contracts, &token).await?;
    assert_eq!(draft["dependencies"], json!([]));
    let report = contract::validate(&worker, malformed, &token).await?;
    assert_eq!(report["ok"], false);
    assert_eq!(report["error"]["code"], "candidate_contract_error");
    assert_eq!(report["execution_mode"], "same_user");
    Ok(())
}

#[tokio::test]
async fn mocked_examples_collect_dynamic_dependencies_and_reject_unmocked_or_exhausted_calls(
) -> Result<()> {
    let root = tempfile::tempdir()?;
    let Some(worker) = worker(root.path())? else {
        return Ok(());
    };
    let token = Cancellation::default();
    let contracts = contracts()?;
    let source = r#"
def run(arguments):
    read=getattr(tools, "read_file")
    return [read(arguments["zeta"]),read(arguments["alpha"])]
"#;
    let mut draft = contract::prepare(&worker, &proposal(source), &contracts, &token).await?;
    assert_eq!(draft["dependencies"], json!([]));
    draft["draft_id"] = json!("draft-id");
    let args = json!({"zeta":"first","alpha":"second"});
    let pass = json!({"arguments":args,"expected":[1,2],"mocks":{"read_file":{"$sequence":[1,2]}}});
    draft["tests"] = json!([pass, pass]);
    let report = contract::test(&worker, &draft, &contracts, None, &[], &token).await?;
    assert_eq!(report["authority"], "host");
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(
        report["dependencies"],
        json!([contracts["tools.read_file"]])
    );
    assert_eq!(report["case_count"], 2);
    let calls = report["results"][0]["observed_calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0]["receipt_id"]
        .as_str()
        .unwrap()
        .starts_with("mock_"));
    assert_ne!(calls[0]["receipt_id"], calls[1]["receipt_id"]);
    let cases = json!([
        {"arguments":args},
        {"arguments":args,"mocks":{"tools.read_file":{"$sequence":["one"]}}},
        {"arguments":args,"mocks":{"read_file":{"$sequence":[]}}},
        {"arguments":args,"expected":[2,1],"mocks":{"read_file":{"$sequence":[1,2]}}}
    ]);
    let report = contract::test(&worker, &draft, &contracts, Some(&cases), &[], &token).await?;
    assert_eq!(report["ok"], false);
    for (i, code) in [
        "unmocked_proxy",
        "mock_sequence_exhausted",
        "invalid_mock_sequence",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            report["results"][i]["error"]["message"]
                .as_str()
                .unwrap()
                .contains(code),
            "{report}"
        )
    }
    assert_eq!(report["results"][3]["ok"], false);
    assert_eq!(
        report["results"][3]["result_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    token.cancel();
    let error = contract::test(&worker, &draft, &contracts, None, &[], &token)
        .await
        .unwrap_err();
    assert_eq!(error_code(&error), "cancelled");
    Ok(())
}
