mod proxies;
mod schema;

pub use proxies::{
    build_proxy_contracts, capability_ref, hidden_dispatch, merge_observed_dependencies,
    overlay_ref, worker_proxy_contracts, MUTATION_HANDLER, REMOTE_PROXY,
};
pub use schema::{
    atomic_schema_from_params, declared_parameter_order, normalize_arguments, parameter_order,
    public_schema, slot_parameter_order, valid_name,
};

use crate::{
    artifacts::canonical,
    bridge::Cancellation,
    execution_store::new_execution_id,
    mutation_worker::{self, MutationWorkerClient, ProxyHandler},
};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

const ANALYZE: &str = r#"
import ast

def run(arguments):
    try:
        tree=ast.parse(arguments["source"], filename="<session-mutation>", mode="exec")
    except SyntaxError:
        return {"order": [], "calls": []}
    functions={n.name:n for n in tree.body if isinstance(n,ast.FunctionDef)}
    calls=sorted({
        node.func.value.id+"."+node.func.attr
        for node in ast.walk(tree)
        if isinstance(node,ast.Call) and isinstance(node.func,ast.Attribute)
        and isinstance(node.func.value,ast.Name)
    })
    order=[]
    main=functions.get("run")
    if main and len(main.body)==1 and isinstance(main.body[0],ast.Return):
        call=main.body[0].value
        if (isinstance(call,ast.Call) and isinstance(call.func,ast.Name)
                and not call.args and len(call.keywords)==1
                and call.keywords[0].arg is None
                and isinstance(call.keywords[0].value,ast.Name)
                and call.keywords[0].value.id=="arguments"):
            helper=functions.get(call.func.id)
            if helper and helper is not main:
                args=helper.args
                order=[p.arg for p in args.posonlyargs+args.args+args.kwonlyargs]
    return {"order":order,"calls":calls}
"#;

#[derive(Debug)]
struct Failure(&'static str, String);
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for Failure {}

fn error(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    Failure(code, message.into()).into()
}

pub fn error_code(error: &anyhow::Error) -> &'static str {
    error
        .downcast_ref::<Failure>()
        .map_or_else(|| mutation_worker::error_code(error), |e| e.0)
}

fn get<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn digest(value: Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(canonical(value)?)))
}

fn no_proxies() -> ProxyHandler {
    Arc::new(|_, _| {
        Box::pin(async {
            Err(error(
                "unknown_proxy",
                "source inspection cannot dispatch a proxy",
            ))
        })
    })
}

fn examples(cases: &Value) -> Result<&[Value]> {
    let cases = cases
        .as_array()
        .ok_or_else(|| error("invalid_test", "mutation examples must be an array"))?;
    if cases.len() > 20 || canonical(json!(cases))?.len() > 64 * 1024 {
        return Err(error(
            "test_quota",
            "examples are limited to 20 cases and 65536 bytes per registration",
        ));
    }
    Ok(cases)
}

pub async fn prepare(
    worker: &MutationWorkerClient,
    proposal: &Value,
    contracts: &Value,
    cancel: &Cancellation,
) -> Result<Value> {
    let source = get(proposal, "source");
    if source.trim().is_empty() || source.len() > 64 * 1024 {
        return Err(error(
            "source_quota",
            "mutation source must be 1..65536 bytes",
        ));
    }
    let purpose = get(proposal, "purpose").trim();
    if purpose.is_empty() || purpose.chars().count() > 2000 {
        return Err(error(
            "invalid_purpose",
            "mutation purpose must be 1..2000 characters",
        ));
    }
    let kind = proposal["declared_kind"]
        .as_str()
        .unwrap_or_else(|| get(proposal, "kind"))
        .trim()
        .to_ascii_lowercase();
    if !matches!(kind.as_str(), "create" | "mutate" | "method" | "revise") {
        return Err(error("invalid_kind", "invalid mutation kind"));
    }
    let (schema, params) = public_schema(&proposal["schema"])?;
    let tests = proposal
        .get("tests")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| json!([]));
    examples(&tests)?;
    let analysis = worker
        .run(
            json!({"mode":"execute","source":ANALYZE,"arguments":{"source":source}}),
            no_proxies(),
            cancel,
        )
        .await?;
    let metadata = &analysis["result"];
    let dependencies = proxies::source_dependencies(&metadata["calls"], contracts)?;
    let mut declared = metadata["order"]
        .as_array()
        .context("missing candidate parameter information")?;
    if declared.is_empty() && kind != "create" {
        declared = proposal["parameter_order"].as_array().unwrap_or(declared);
    }
    let order = if declared.is_empty() {
        Vec::new()
    } else {
        parameter_order(
            &params,
            &declared
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        )
    };
    let hash = format!("{:x}", Sha256::digest(source.as_bytes()));
    let fingerprint = digest(json!({
        "catalog_release_id":proposal["catalog_release_id"],"slot_id":proposal["slot_id"],
        "kind":kind,"source_sha256":hash,"schema":schema,"dependencies":dependencies
    }))?;
    let mut draft = proposal.clone();
    draft["declared_kind"] = json!(kind);
    draft["source_sha256"] = json!(hash);
    draft["purpose"] = json!(purpose);
    draft["schema"] = schema;
    draft["params"] = params;
    draft["parameter_order"] = json!(order);
    draft["dependencies"] = dependencies;
    draft["proposal_fingerprint"] = json!(fingerprint);
    draft["tests"] = tests;
    Ok(draft)
}

pub async fn validate(
    worker: &MutationWorkerClient,
    source: &str,
    cancel: &Cancellation,
) -> Result<Value> {
    let start = Instant::now();
    let mut report = match worker
        .run(
            json!({"mode":"validate","source":source}),
            no_proxies(),
            cancel,
        )
        .await
    {
        Ok(data) => {
            json!({"ok":true,"source_sha256":data["source_sha256"],"language_policy":data["language_policy"]})
        }
        Err(error) if error_code(&error) == "cancelled" => return Err(error),
        Err(error) => {
            json!({"ok":false,"error":{"code":error_code(&error),"message":error.to_string()}})
        }
    };
    report.as_object_mut().unwrap().extend(
        MutationWorkerClient::execution_status()
            .as_object()
            .unwrap()
            .clone(),
    );
    report["duration_ms"] = json!((start.elapsed().as_secs_f64() * 1e6).round() / 1e3);
    Ok(report)
}

fn mock_call(mocks: &Value, name: &str, cursors: &mut HashMap<String, usize>) -> Result<Value> {
    let fail =
        |code: &str, message: String| json!({"ok":false,"error":{"code":code,"message":message}});
    let fallback = name.split_once('.').map_or(name, |(_, method)| method);
    let Some(mut result) = mocks.get(name).or_else(|| mocks.get(fallback)) else {
        return Ok(fail(
            "unmocked_proxy",
            format!("example calls {name} without a mocked result"),
        ));
    };
    if result
        .as_object()
        .is_some_and(|m| m.len() == 1 && m.contains_key("$sequence"))
    {
        let Some(sequence) = result["$sequence"].as_array().filter(|s| !s.is_empty()) else {
            return Ok(fail(
                "invalid_mock_sequence",
                format!("mock sequence for {name:?} must be a non-empty array"),
            ));
        };
        let index = cursors.entry(name.to_owned()).or_default();
        let Some(next) = sequence.get(*index) else {
            return Ok(fail(
                "mock_sequence_exhausted",
                format!(
                    "mock sequence for {name:?} has no result for call {}",
                    *index + 1
                ),
            ));
        };
        *index += 1;
        result = next;
    }
    Ok(json!({"ok":true,"result":result,"receipt_id":new_execution_id("mock")?}))
}

fn mock_handler(mocks: Value) -> ProxyHandler {
    let cursors = Mutex::new(HashMap::new());
    Arc::new(move |call, _| {
        let answer = cursors
            .lock()
            .map_err(|_| error("invalid_test", "mock state unavailable"))
            .and_then(|mut state| mock_call(&mocks, &call.proxy, &mut state));
        Box::pin(async move { answer })
    })
}

pub async fn test(
    worker: &MutationWorkerClient,
    draft: &Value,
    contracts: &Value,
    cases: Option<&Value>,
    workspace_roots: &[String],
    cancel: &Cancellation,
) -> Result<Value> {
    let source = draft["source"]
        .as_str()
        .context("missing mutation source")?;
    let empty = json!([]);
    let selected = examples(cases.or_else(|| draft.get("tests")).unwrap_or(&empty))?;
    let surface = worker_proxy_contracts(contracts);
    let mut results = Vec::new();
    let mut observed = Vec::new();
    let mut ok = true;
    for (index, case) in selected.iter().enumerate() {
        if !case.is_object()
            || case.get("arguments").is_some_and(|args| !args.is_object())
            || case
                .get("mocks")
                .is_some_and(|v| !v.is_null() && !v.is_object())
        {
            return Err(error(
                "invalid_test",
                format!("test case {index} is invalid"),
            ));
        }
        let arguments = normalize_arguments(
            &draft["schema"],
            case.get("arguments").unwrap_or(&json!({})),
        )
        .map_err(|e| error("invalid_test", format!("cases[{index}].{e}")))?;
        let request = json!({"mode":"execute","source":source,"arguments":arguments,"proxy_contracts":surface,"workspace_roots":workspace_roots});
        let report = worker
            .run(request, mock_handler(case["mocks"].clone()), cancel)
            .await;
        match report {
            Ok(report) => {
                let passed = case
                    .get("expected")
                    .is_none_or(|expected| schema::equivalent(&report["result"], expected));
                let calls = report["observed_calls"]
                    .as_array()
                    .context("missing mutation observations")?;
                observed.extend(calls.iter().cloned());
                results.push(json!({"index":index,"ok":passed,"result_sha256":digest(report["result"].clone())?,"observed_calls":calls}));
                ok &= passed;
            }
            Err(error) if error_code(&error) == "cancelled" => return Err(error),
            Err(error) => {
                ok = false;
                results.push(json!({"index":index,"ok":false,"error":{"code":error_code(&error),"message":error.to_string()}}))
            }
        }
    }
    let dependencies =
        merge_observed_dependencies(&draft["dependencies"], contracts, &Value::Array(observed));
    Ok(
        json!({"draft_id":draft["draft_id"],"ok":ok,"authority":"host","case_count":selected.len(),"cases_sha256":digest(json!(selected))?,"results":results,"dependencies":dependencies}),
    )
}
