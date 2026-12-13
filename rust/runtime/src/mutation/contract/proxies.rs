use super::{declared_parameter_order, error, get, parameter_order, valid_name};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const REMOTE_PROXY: &str = "__variant1_internal.remote_handle_dispatch";
pub const MUTATION_HANDLER: &str = "mutation_invoke";

pub fn capability_ref(
    release: &str,
    capability: &str,
    schema: &str,
    handler: &str,
    slot_id: &str,
    version: u64,
) -> Value {
    let basis = format!("{release}\0{capability}\0{schema}\0{handler}\0{slot_id}\0{version}");
    let digest = format!("{:x}", Sha256::digest(basis.as_bytes()));
    json!({
        "schema":"variant1.capability-ref.v1","ref_id":format!("cap_{}",&digest[..28]),
        "capability_id":capability,"schema_revision":schema,"handler_revision":handler,
        "catalog_release_id":release,"slot_id":(!slot_id.is_empty()).then_some(slot_id),"slot_version":version
    })
}

pub fn overlay_ref(release: &str, slot_id: &str, version: u64) -> Value {
    capability_ref(
        release,
        MUTATION_HANDLER,
        "variant1.astb.mutation-envelope.v2",
        crate::mutation_worker::WORKER_PROTOCOL,
        slot_id,
        version,
    )
}

pub fn hidden_dispatch() -> Value {
    json!({
        "capability_id":"remote_handle_dispatch",
        "schema_revision":"variant1.remote-handle-dispatch.v1",
        "handler_revision":"variant1.remote-handle-dispatch-handler.v3",
        "params":{"handle":{"type":"object","required":true},"method":{"type":"string","required":true},"arguments":{"type":"object","required":false}}
    })
}

fn param_specs(params: &Value) -> Value {
    let mut compact = json!({});
    if let Some(fields) = params.as_object() {
        for (name, spec) in fields {
            let mut item = json!({"type":get(spec,"type"),"required":spec["required"]==true});
            let element = get(&spec["items"], "type");
            if !element.is_empty() {
                item["items"] = json!({"type":element})
            }
            if matches!(
                spec["default"],
                Value::String(_) | Value::Number(_) | Value::Bool(_)
            ) {
                item["default"] = spec["default"].clone();
            }
            compact[name] = item;
        }
    }
    compact
}

fn alias(row: &Value) -> Result<&str> {
    row["alias"]
        .as_str()
        .or_else(|| row["name"].as_str())
        .filter(|s| valid_name(s))
        .ok_or_else(|| error("unknown_proxy", "invalid mutation proxy name"))
}

fn contract(
    name: &str,
    reference: &Value,
    row: &Value,
    effect: &str,
    fixed: Value,
    envelope: bool,
) -> Value {
    let params = &row["params"];
    let parameters = if let Some(declared) = row["parameter_order"]
        .as_array()
        .filter(|order| !order.is_empty())
    {
        let declared = declared
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut names = parameter_order(params, &declared);
        names.sort_by_key(|name| params[name]["required"] != true);
        names
    } else {
        declared_parameter_order(params, get(row, "signature"))
    };
    json!({"proxy":name,"ref":reference,"effect_class":effect,"parameters":parameters,"param_specs":param_specs(params),"fixed_arguments":fixed,"argument_envelope":envelope})
}

fn seed(release: &str, descriptor: &Value, out: &mut Value) -> Result<()> {
    let root = alias(descriptor)?;
    if matches!(
        root,
        "toolbelt" | "remote_handle_dispatch" | MUTATION_HANDLER
    ) {
        return Ok(());
    }
    let slot = match descriptor["slot_id"].as_str().filter(|id| !id.is_empty()) {
        Some(slot) => slot.to_owned(),
        None if descriptor["category_id"] == "base" => format!("{release}/base/api-{root}"),
        None => {
            let category = descriptor["category_id"]
                .as_str()
                .context("missing descriptor category")?;
            let position = descriptor["position"]
                .as_u64()
                .context("missing descriptor position")?;
            format!("{release}/{category}/{position}")
        }
    };
    let capability = descriptor["capability_id"].as_str().unwrap_or(root);
    let reference = capability_ref(
        release,
        capability,
        descriptor["schema_revision"]
            .as_str()
            .unwrap_or("unversioned"),
        descriptor["handler_revision"]
            .as_str()
            .unwrap_or("unversioned"),
        &slot,
        0,
    );
    let effect = descriptor["effect_class"]
        .as_str()
        .unwrap_or("external_side_effect");
    if let Some(methods) = descriptor["methods"].as_array().filter(|v| !v.is_empty()) {
        for method in methods {
            let label = alias(method)?;
            let name = format!("{root}.{label}");
            let operation = method["operation"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(label);
            let effect = method["effect_class"].as_str().unwrap_or(effect);
            out[&name] = contract(
                &name,
                &reference,
                method,
                effect,
                json!({"operation":operation}),
                false,
            );
        }
    } else {
        let name = format!("tools.{root}");
        out[&name] = contract(&name, &reference, descriptor, effect, json!({}), false);
    }
    Ok(())
}

pub fn build_proxy_contracts(
    release: &str,
    descriptors: &[Value],
    overlays: &[Value],
    exclude_slot_id: &str,
    exclude_proxy: &str,
    hidden_dispatch: Option<&Value>,
) -> Result<Value> {
    if release.trim().is_empty() {
        return Err(error("invalid_catalog", "missing catalog release"));
    }
    let mut out = json!({});
    for descriptor in descriptors {
        if descriptor["status"] != "vacant" {
            seed(release, descriptor, &mut out)?
        }
    }
    for overlay in overlays {
        if overlay["catalog_release_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s != release)
        {
            continue;
        }
        let slot = overlay["slot_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("missing mutation slot")?;
        let same = slot == exclude_slot_id;
        if same && exclude_proxy.is_empty() {
            continue;
        }
        let version = overlay["slot_version"]
            .as_u64()
            .or_else(|| overlay["version"].as_u64())
            .filter(|v| *v > 0)
            .context("invalid mutation version")?;
        let reference = overlay_ref(release, slot, version);
        let base = descriptors.iter().find(|d| {
            d["slot_id"] == slot && d["methods"].as_array().is_some_and(|m| !m.is_empty())
        });
        let mut add = |root: &str, row: &Value, method: bool| -> Result<()> {
            let label = alias(row)?;
            let name = format!("{root}.{label}");
            if same && exclude_proxy == name {
                return Ok(());
            }
            let fixed = if method {
                json!({"__mutation_method":label})
            } else {
                json!({})
            };
            out[&name] = contract(&name, &reference, row, "external_side_effect", fixed, true);
            Ok(())
        };
        match get(overlay, "declared_kind") {
            "method" => {
                let root = alias(base.context("missing mounted object for mutation method")?)?;
                let methods = overlay["methods"]
                    .as_object()
                    .context("missing active mutation methods")?;
                for method in methods.values() {
                    add(root, method, true)?
                }
            }
            "mutate" if base.is_some() => add(alias(base.unwrap())?, overlay, false)?,
            "mutate" | "create" | "revise" if !same => add("tools", overlay, false)?,
            _ => {}
        }
    }
    if let Some(dispatch) = hidden_dispatch {
        let reference = capability_ref(
            release,
            "remote_handle_dispatch",
            get(dispatch, "schema_revision"),
            get(dispatch, "handler_revision"),
            "",
            0,
        );
        out[REMOTE_PROXY] = contract(
            REMOTE_PROXY,
            &reference,
            dispatch,
            "external_side_effect",
            json!({}),
            false,
        );
        out[REMOTE_PROXY]["internal_role"] = json!("remote_handle_dispatch");
    }
    Ok(out)
}

pub fn worker_proxy_contracts(contracts: &Value) -> Value {
    let mut out = json!({});
    if let Some(rows) = contracts.as_object() {
        for (name, row) in rows {
            out[name] = json!({"parameters":row["parameters"],"param_specs":row["param_specs"]});
            if let Some(role) = row["internal_role"].as_str() {
                out[name]["internal_role"] = json!(role)
            }
        }
    }
    out
}

pub fn merge_observed_dependencies(
    dependencies: &Value,
    contracts: &Value,
    observed: &Value,
) -> Value {
    let mut merged = BTreeMap::new();
    for row in dependencies.as_array().into_iter().flatten() {
        if let Some(name) = row["proxy"].as_str().filter(|s| !s.is_empty()) {
            merged.insert(name, row);
        }
    }
    for row in observed.as_array().into_iter().flatten() {
        if let Some(name) = row["proxy"].as_str() {
            if let Some(contract) = contracts.get(name) {
                merged.insert(name, contract);
            }
        }
    }
    json!(merged.into_values().collect::<Vec<_>>())
}

pub(super) fn source_dependencies(calls: &Value, contracts: &Value) -> Result<Value> {
    let roots = contracts
        .as_object()
        .context("missing proxy contracts")?
        .keys()
        .filter_map(|s| s.split('.').next())
        .collect::<BTreeSet<_>>();
    let mut names = BTreeSet::new();
    for entry in calls.as_array().context("missing source references")? {
        let name = entry.as_str().context("invalid source dependency")?;
        if let Some((root, _)) = name.split_once('.') {
            if roots.contains(root) {
                if contracts.get(name).is_none() {
                    return Err(error(
                        "unknown_proxy",
                        format!("mutation source calls an unavailable proxy: {name}"),
                    ));
                }
                names.insert(name);
            }
        }
    }
    Ok(json!(names
        .into_iter()
        .map(|name| &contracts[name])
        .collect::<Vec<_>>()))
}
