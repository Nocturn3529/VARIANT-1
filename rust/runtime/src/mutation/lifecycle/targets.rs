use super::{contract, fail, text, Authoring, Lease};
use anyhow::{ensure, Result};
use serde_json::{json, Value};

pub(super) fn validate_action(action: &str, args: &Value) -> Result<()> {
    let fields: &[&str] = match action {
        "propose" | "propose_activate" => &[
            "kind", "slot", "alias", "purpose", "schema", "source", "tests", "parent",
        ],
        "validate" => &["draft_id"],
        "test" => &["draft_id", "cases"],
        "activate" => &["draft_id", "expected_mount_revision"],
        "mutate" => &["slot", "source", "tests", "purpose"],
        "synthesize" => &["slot", "alias", "purpose", "schema", "source", "tests"],
        _ => return Err(fail("invalid_operation", "unsupported mutation operation")),
    };
    let valid = args.as_object().is_some_and(|m| {
        m.iter().all(|(key, value)| match key.as_str() {
            "operation" => value == action,
            "invoke" => {
                matches!(action, "propose_activate" | "synthesize" | "mutate")
                    && (value.is_object() || value.is_null())
            }
            field => fields.contains(&field),
        })
    });
    if !valid {
        return Err(fail(
            "invalid_arguments",
            "unexpected mutation operation arguments",
        ));
    }
    Ok(())
}

fn object(slot: &Value) -> bool {
    slot["methods"].as_array().is_some_and(|m| !m.is_empty())
}

fn slot_name(slot: &Value) -> Result<String> {
    match slot {
        Value::String(name) if !name.trim().is_empty() => Ok(name.trim().to_owned()),
        Value::Number(num) if num.as_u64().is_some_and(|n| n > 0) => Ok(num.to_string()),
        _ => Err(fail("invalid_slot", "missing mutation slot")),
    }
}

fn require_parent(
    owner: &Authoring,
    lease: &Lease,
    slot_id: &str,
    reference: &str,
    current: u64,
) -> Result<()> {
    if reference.is_empty() {
        return Err(fail(
            "parent_required",
            "mutation requires its owning slot as parent",
        ));
    }
    if let Some((parent, version)) = reference.rsplit_once('@') {
        if parent != slot_id
            || version.len() > 18
            || !version.bytes().all(|b| b.is_ascii_digit())
            || version.parse::<u64>().ok() != Some(current)
        {
            return Err(fail(
                "stale_mutation_target",
                "the saved target no longer matches its slot version",
            ));
        }
    } else if owner.resolve_slot(lease, reference)?["slot_id"] != slot_id {
        return Err(fail(
            "parent_mismatch",
            "mutation parent must equal the target slot",
        ));
    }
    Ok(())
}

impl Authoring {
    pub fn resolve_slot(&self, lease: &Lease, reference: &str) -> Result<Value> {
        let invalid = || fail("invalid_slot", "unknown or ambiguous mutation slot");
        let original = reference.trim();
        if original.is_empty() {
            return Err(invalid());
        }
        let prefix = format!("{}/", lease.catalog_release_id);
        let raw = original
            .strip_prefix(&prefix)
            .unwrap_or(original)
            .to_ascii_lowercase();
        let number =
            |s: &str| !s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit());
        let location = if number(&raw) {
            if lease.category_id.is_empty() {
                return Err(invalid());
            }
            Some((lease.category_id.as_str(), raw.as_str()))
        } else {
            raw.split_once(['/', ':', '.']).filter(|(_, s)| number(s))
        };
        let mut selected = None;
        for slot in self.descriptors.iter() {
            let category = text(slot, "category_id");
            let Some(position) = slot["position"].as_u64().filter(|p| *p > 0) else {
                continue;
            };
            if category.is_empty() || category == "base" {
                continue;
            }
            let matches = if let Some((name, id)) = location {
                category == name && id.parse::<u64>() == Ok(position)
            } else {
                [text(slot, "alias"), text(slot, "bundle")]
                    .iter()
                    .any(|name| !name.is_empty() && name.eq_ignore_ascii_case(&raw))
            };
            if !matches {
                continue;
            }
            ensure!(
                slot["slot_id"] == format!("{prefix}{category}/{position}"),
                "stale_catalog_release"
            );
            if selected.replace(slot).is_some() {
                return Err(invalid());
            }
        }
        selected.cloned().ok_or_else(invalid)
    }

    pub(super) fn target(
        &self,
        lease: &Lease,
        action: &str,
        args: &Value,
        overlays: &[Value],
    ) -> Result<Value> {
        let slot = self.resolve_slot(lease, &slot_name(&args["slot"])?)?;
        let id = text(&slot, "slot_id");
        let active = overlays.iter().find(|row| row["slot_id"] == id);
        let current = active
            .and_then(|row| row["slot_version"].as_u64())
            .unwrap_or(0);
        let synthesized =
            active.filter(|row| matches!(text(row, "declared_kind"), "create" | "revise"));
        let occupied = slot["status"] == "seed";
        let vacant = slot["status"] == "vacant";
        let mut purpose = text(args, "purpose").to_owned();
        let mut schema = args["schema"].clone();
        let mut alias = text(args, "alias").trim().to_owned();
        let mut parent = text(args, "parent").trim();
        let kind = match action {
            "synthesize" => "create".into(),
            "mutate" => {
                let (base, kind) = if occupied && !object(&slot) {
                    (&slot, "mutate")
                } else if let Some(active) = synthesized.filter(|_| vacant) {
                    (active, "revise")
                } else {
                    return Err(fail(
                        "atomic_contract_unavailable",
                        "mutate requires a direct seed or active synthesized tool",
                    ));
                };
                alias = text(base, "alias").to_owned();
                if purpose.is_empty() {
                    let field = if kind == "mutate" {
                        "description"
                    } else {
                        "purpose"
                    };
                    purpose = text(base, field).to_owned();
                    if purpose.is_empty() {
                        purpose = format!(
                            "{} {alias}",
                            if kind == "mutate" { "Mutate" } else { "Revise" }
                        )
                    }
                }
                schema = if kind == "mutate" {
                    contract::atomic_schema_from_params(&base["params"])
                } else {
                    base["schema"].clone()
                };
                parent = id;
                kind.into()
            }
            _ => text(args, "kind").trim().to_ascii_lowercase(),
        };
        if !contract::valid_name(&alias)
            || (matches!(kind.as_str(), "create" | "revise")
                && matches!(
                    alias.as_str(),
                    "aliases" | "methods" | "describe" | "documentation"
                ))
        {
            return Err(fail("invalid_alias", "invalid or reserved mutation alias"));
        }
        let order = match kind.as_str() {
            "mutate" | "method" => {
                if !occupied || kind == "method" && !object(&slot) {
                    return Err(fail(
                        "shape_mismatch",
                        "mutation requires an occupied seed with the requested shape",
                    ));
                }
                require_parent(self, lease, id, parent, current)?;
                if kind == "method"
                    && !slot["methods"].as_array().is_some_and(|rows| {
                        rows.iter()
                            .any(|m| m["alias"] == alias || m["name"] == alias)
                    })
                {
                    return Err(fail(
                        "unknown_method",
                        "method is not mounted on this object",
                    ));
                }
                json!(contract::slot_parameter_order(&slot, &alias, &kind))
            }
            "revise" => {
                let prior = synthesized.filter(|_| vacant).ok_or_else(|| {
                    fail(
                        "shape_mismatch",
                        "revise requires an active synthesized slot",
                    )
                })?;
                require_parent(self, lease, id, parent, current)?;
                if prior["alias"] != alias {
                    return Err(fail(
                        "alias_mismatch",
                        "revision must retain the synthesized tool alias",
                    ));
                }
                prior["parameter_order"].clone()
            }
            "create" => {
                if !vacant {
                    return Err(fail("shape_mismatch", "create requires a vacant slot"));
                }
                if active.is_some() {
                    return Err(fail(
                        "slot_already_active",
                        "revise the active tool instead",
                    ));
                }
                if !parent.is_empty() {
                    return Err(fail("parent_forbidden", "create cannot declare a parent"));
                }
                json!([])
            }
            _ => {
                return Err(fail(
                    "invalid_kind",
                    "mutation kind must be mutate, method, create, or revise",
                ))
            }
        };
        Ok(json!({
            "chat_id":lease.chat_id,"catalog_release_id":lease.catalog_release_id,"category_id":slot["category_id"],
            "position":slot["position"],"slot_id":id,"declared_kind":kind,"alias":alias,"purpose":purpose,
            "source":args["source"],"schema":schema,"tests":args["tests"],"parameter_order":order,
            "parent_slot_id":id,"parent_slot_version":current
        }))
    }
}
