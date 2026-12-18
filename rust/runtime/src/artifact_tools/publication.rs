use super::{ArtifactTools, ArtifactWork};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

pub const JOB_KIND: &str = "artifact.publish.v1";
const REQUEST: &str = "variant1.artifact-publish-request.v1";

pub(super) fn method() -> Value {
    json!({"name":"publish","description":"Render immutable source formats, validate them and optionally set a scoped alias.",
        "params":[{"name":"formats","type":"array","required":true},
            {"name":"revision","type":"integer","required":false},
            {"name":"validate","type":"boolean","required":false},
            {"name":"require_valid","type":"boolean","required":false},
            {"name":"alias","type":"string","required":false},
            {"name":"expected_alias_version","type":"integer","required":false},
            {"name":"priority","type":"integer","required":false},
            {"name":"idempotency_key","type":"string","required":false}],"returns":"job"})
}

pub fn job_handle(job: &Value, dispatch: &Value) -> Result<Value> {
    let id = job["job_id"]
        .as_str()
        .filter(|v| !v.is_empty())
        .context("missing work job")?;
    let revision = job["revision"]
        .as_u64()
        .filter(|v| *v > 0)
        .context("invalid job revision")?;
    let mut progress = json!({});
    for key in ["phase", "current", "total", "percent", "message"] {
        let value = &job["progress"][key];
        if value.is_string() {
            progress[key] = crate::display::text(value, 500, false).into();
        } else if value.is_boolean() || value.is_number() {
            progress[key] = value.clone();
        }
    }
    let terminal = matches!(
        job["status"].as_str(),
        Some("succeeded" | "failed" | "unknown_effect" | "cancelled")
    );
    Ok(
        json!({"$variant1_handle":{"service":"work","kind":"job","id":id,"generation":1,
        "revision":revision,"_dispatch":dispatch,
        "metadata":{"kind":job["kind"],"status":job["status"],"owner_kind":job["owner"]["kind"],
            "owner_id":job["owner"]["id"],"progress":progress,"updated_at":job["updated_at"],"terminal":terminal},
        "methods":{"schema":"variant1.remote-handle-methods.v1","items":[
            {"name":"refresh","description":"Return the current job state.","params":[],"returns":"job"},
            {"name":"cancel","description":"Request cancellation.","control":true,"params":[
                {"name":"reason","type":"str","required":false,"default":"cancelled_from_kernel"}],"returns":"job"},
            {"name":"wait","description":"Wait up to timeout_s for a terminal job state.","params":[
                {"name":"timeout_s","type":"float","required":false,"default":30.0}],"returns":"job"},
            {"name":"events","description":"Read a bounded page of durable events.","params":[
                {"name":"after_sequence","type":"int","required":false,"default":0},
                {"name":"limit","type":"int","required":false,"default":100}],"returns":"list"}
        ]}}}),
    )
}

fn formats(args: &Value) -> Result<Vec<String>> {
    let entries = args["formats"]
        .as_array()
        .filter(|v| (1..=20).contains(&v.len()))
        .context("expected 1–20 artifact formats")?;
    let mut result = Vec::new();
    for entry in entries {
        let mut name = entry
            .as_str()
            .context("expected format name")?
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if name == "markdown" {
            name = "md".into();
        }
        ensure!(
            matches!(
                name.as_str(),
                "md" | "html" | "json" | "csv" | "tsv" | "latex" | "docx" | "pptx" | "xlsx" | "pdf"
            ),
            "unsupported artifact format"
        );
        if !result.contains(&name) {
            result.push(name);
        }
    }
    Ok(result)
}

pub(super) fn submit(
    tools: &ArtifactTools,
    snapshot: &Value,
    args: &Value,
    enqueue: &ArtifactWork,
) -> Result<Value> {
    let artifact = &snapshot["artifact"];
    let revision = &snapshot["revision"];
    let id = artifact["artifact_id"]
        .as_str()
        .context("missing artifact identifier")?;
    ensure!(
        artifact["tombstoned_at"].is_null(),
        "artifact is tombstoned"
    );
    ensure!(
        artifact["scope"]["chat_id"] == tools.scope,
        "publication requires matching chat scope"
    );
    let validate = args["validate"] != false;
    let require = args["require_valid"] != false;
    ensure!(!require || validate, "require_valid needs validate=true");
    let alias = args["alias"].as_str().unwrap_or_default().trim();
    ensure!(
        alias.chars().count() <= 240 && !alias.contains('\0'),
        "invalid publication alias"
    );
    let reference = revision["source_ref"]
        .as_str()
        .or_else(|| revision["content_ref"].as_str())
        .context("missing immutable artifact source")?;
    let key = args["idempotency_key"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or_else(|| tools.origin["nested_call_id"].as_str())
        .unwrap_or_default();
    let request = json!({"kind":JOB_KIND,"owner_kind":"artifact","owner_id":id,"scope":artifact["scope"],
        "artifact_refs":[reference],"max_attempts":1,"priority":args["priority"].as_i64().unwrap_or_default(),
        "idempotency_key":key,"input_manifest":{"schema":REQUEST,"artifact_id":id,"revision":revision["revision"],
            "formats":formats(args)?,"validate":validate,"require_valid":require,"alias":alias,
            "expected_alias_version":args["expected_alias_version"].as_u64().unwrap_or_default()}});
    let job = enqueue(&request)?;
    ensure!(
        job["kind"] == JOB_KIND
            && job["owner"]["kind"] == "artifact"
            && job["owner"]["id"] == id
            && normalize_scope(&job["scope"])? == normalize_scope(&artifact["scope"])?
            && job["artifact_refs"] == request["artifact_refs"]
            && job["input_manifest"] == request["input_manifest"],
        "publication job identity mismatch"
    );
    job_handle(&job, &tools.dispatch)
}

mod fonts;
mod office;
mod pdf;
mod preview;
mod text;
use crate::artifacts::{canonical, ArtifactStore};
use crate::execution_store::normalize_scope;
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::sync::LazyLock;
use variant1_kernel_supervisor::bridge::parse_payload;

const VERSION: &str = "variant1-rust-artifact-builders.1";
const VALIDATOR: &str = "variant1-rust-artifact-structural.2";
const SPEC: &str = "application/vnd.variant1.artifact-spec+json";

fn media(format: &str) -> Result<&'static str> {
    Ok(match format {
        "md" => "text/markdown; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "json" => "application/json",
        "csv" => "text/csv; charset=utf-8",
        "tsv" => "text/tab-separated-values; charset=utf-8",
        "latex" => "text/x-tex; charset=utf-8",
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        _ => anyhow::bail!("unknown publication format"),
    })
}

fn findings(spec: &Value) -> Result<Vec<Value>> {
    static CITE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\{\{cite:([^}]+)\}\}").unwrap());
    let input = serde_json::to_string(spec)?;
    let mut issues = BTreeSet::new();
    for found in CITE.captures_iter(&input) {
        let citation = found.get(1).unwrap().as_str();
        ensure!(citation.len() <= 1024, "unresolved citation is too long");
        issues.insert(citation);
        ensure!(issues.len() <= 512, "too many unresolved citations");
    }
    Ok(issues
        .into_iter()
        .map(|citation| {
            json!({"severity":"error","code":"unresolved_citation_placeholder",
        "message":format!("Unresolved citation {citation}"),"location":{"citation":citation}})
        })
        .collect())
}

fn hash(value: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(canonical(value.clone())?)))
}

fn identity(job: &Value) -> Result<(&str, &str, &str)> {
    let request = &job["input_manifest"];
    ensure!(
        job["kind"] == JOB_KIND
            && request["schema"] == REQUEST
            && job["owner"]["kind"] == "artifact"
            && job["owner"]["id"] == request["artifact_id"]
            && request["revision"].as_u64().is_some_and(|v| v > 0)
            && job["cancel_requested"] != true,
        "invalid publication identity"
    );
    ensure!(
        request["validate"] != false || request["require_valid"] == false,
        "require_valid needs validate=true"
    );
    let chat = job["scope"]["chat_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("publication requires chat scope")?;
    let id = job["job_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing job id")?;
    let source = job["artifact_refs"]
        .as_array()
        .filter(|a| a.len() == 1)
        .and_then(|a| a[0].as_str())
        .context("one immutable source required")?;
    Ok((chat, id, source))
}

fn binding(job: &Value) -> Result<String> {
    hash(
        &json!({"job":job["job_id"],"scope":normalize_scope(&job["scope"])?,
        "input":job["input_manifest"],"refs":job["artifact_refs"]}),
    )
}

fn validation_status(findings: &[Value]) -> &'static str {
    if findings.iter().any(|v| v["severity"] == "error") {
        "failed"
    } else if findings.is_empty() {
        "passed"
    } else {
        "warning"
    }
}

pub fn render(
    store: &ArtifactStore,
    job: &Value,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(&Value) -> Result<()>,
) -> Result<Value> {
    let (chat, job_id, reference) = identity(job)?;
    ensure!(!cancelled(), "publication cancelled");
    let request = &job["input_manifest"];
    let names = formats(request)?;
    let validate = request["validate"] != false;
    store.stat_semantic(reference, chat, SPEC, "artifact_specification")?;
    let raw = store.read_bytes_bounded(reference, chat, 16 * 1024 * 1024)?;
    let spec = parse_payload(&raw)?;
    ensure!(spec.is_object(), "expected an artifact specification");
    let issues = if validate { findings(&spec)? } else { vec![] };
    let mut staged = Vec::new();
    let mut previews = preview::Previews::default();
    let mut digests = json!({});
    for (index, format) in names.iter().enumerate() {
        ensure!(!cancelled(), "publication cancelled");
        progress(
            &json!({"phase":"render","current":index,"total":names.len(),"message":format!("Rendering {format}")}),
        )?;
        ensure!(
            spec["slides"].is_null() || format == "pptx",
            "slides require PPTX"
        );
        let office = matches!(format.as_str(), "docx" | "pptx" | "xlsx");
        let mut metrics = json!({"format":format,"specification_present":true});
        let (payload, extra) = if office {
            (office::build(&spec, format, cancelled)?, Vec::new())
        } else if format == "pdf" {
            pdf::build(&spec, cancelled, &mut metrics)?
        } else {
            (text::build(&spec, format, cancelled)?, Vec::new())
        };
        ensure!(!cancelled(), "publication cancelled");
        let id = hash(&json!([job_id, format, VERSION]))?;
        let render_id = format!("render_{}", &id[..32]);
        let output = store.put_bytes(
            &payload,
            media(format)?,
            &format!("artifact_render_{format}"),
            chat,
        )?;
        let digest = output
            .strip_prefix("artifact://sha256/")
            .context("invalid output reference")?;
        digests[format] = digest.into();
        let normalized = if office {
            office::normalized_sha256(&payload)?
        } else {
            digest.to_owned()
        };
        let preview_refs = previews.render(store, chat, &spec, format, cancelled)?;
        let diagnostics = if office || format == "pdf" {
            Some(store.put_json(&json!({"schema":"variant1.artifact-render-diagnostics.v1",
                "findings":[{"severity":"info","code":"preview_is_spec_render",
                    "message":"The PNG preview illustrates the specification. The exported document may have a different layout."}]}),
                "artifact_render_diagnostics",chat)?)
        } else {
            None
        };
        let mut render = json!({"schema":"variant1.artifact-render.v1","render_id":render_id,
            "artifact_id":request["artifact_id"],"revision":request["revision"],"format":format,
            "renderer":format!("variant1-rust-{format}"),"renderer_version":VERSION,
            "output_ref":output,"status":"succeeded","normalized_sha256":normalized,
            "preview_refs":preview_refs,"diagnostics_ref":diagnostics});
        if validate {
            let mut errors = issues.clone();
            errors.extend(extra);
            metrics["bytes"] = payload.len().into();
            if office {
                errors.extend(office::analyze(&payload, format, &mut metrics)?);
            }
            if payload.is_empty() {
                errors.push(json!({"severity":"error","code":"empty_payload","message":"The artifact is empty.","location":{}}));
            }
            match format.as_str() {
                "json" => {
                    ensure!(
                        parse_payload(&payload)? == spec,
                        "JSON export changed its source"
                    );
                    metrics["root_type"] = "dict".into();
                }
                "csv" | "tsv" => {
                    let rows = text::list(&spec["rows"])?;
                    metrics["rows"] = rows.len().into();
                    metrics["columns"] = rows
                        .iter()
                        .map(|v| v.as_array().map_or(1, Vec::len))
                        .max()
                        .unwrap_or(0)
                        .into();
                    if rows.is_empty() {
                        errors.push(json!({"severity":"warning","code":"tabular_no_rows","message":"No rows to export.","location":{}}));
                    }
                }
                "md" | "latex" => {
                    let body = std::str::from_utf8(&payload)?;
                    metrics["characters"] = body.chars().count().into();
                    if body.trim().is_empty() {
                        errors.push(json!({"severity":"warning","code":"text_no_content","message":"The document is blank.","location":{}}));
                    }
                }
                "html" => {
                    metrics["elements"] = payload
                        .windows(2)
                        .filter(|v| v[0] == b'<' && v[1].is_ascii_alphabetic())
                        .count()
                        .into();
                }
                _ => {}
            }
            let status = validation_status(&errors);
            let mut validation = json!({"schema":"variant1.artifact-validation-report.v1",
                "artifact_id":request["artifact_id"],"revision":request["revision"],"render_id":render_id,
                "format":format,"validator":format!("structural:{format}"),"validator_version":VALIDATOR,
                "findings":errors,"status":status,"metrics":metrics});
            if format == "pdf" {
                validation["source_ref"] = reference.into();
                validation["output_ref"] = render["output_ref"].clone();
            }
            let report = store.put_json(&validation, "artifact_validation_report", chat)?;
            validation.as_object_mut().unwrap().remove("source_ref");
            validation.as_object_mut().unwrap().remove("output_ref");
            validation.as_object_mut().unwrap().remove("metrics");
            validation.as_object_mut().unwrap().remove("format");
            validation["schema"] = "variant1.artifact-validation.v1".into();
            validation["validation_id"] = format!("validation_{}", &id[..32]).into();
            validation["report_ref"] = report.into();
            render["validation"] = validation;
        }
        staged.push(render);
    }
    ensure!(!cancelled(), "publication cancelled");
    let evidence = json!({"schema":"variant1.artifact-render-evidence.v1","binding":binding(job)?,"renders":staged,"digests":digests});
    let reference = store.put_json(&evidence, "artifact_render_evidence", chat)?;
    Ok(json!({"evidence_ref":reference}))
}

pub fn complete(
    db: &Connection,
    store: &ArtifactStore,
    job: &Value,
    evidence: &Value,
    append: &dyn Fn(&Value) -> Result<Value>,
) -> Result<Value> {
    ensure!(
        !db.is_autocommit(),
        "publication requires a work transaction"
    );
    let (chat, job_id, source) = identity(job)?;
    store.stat_semantic(source, chat, SPEC, "artifact_specification")?;
    let reference = evidence["evidence_ref"]
        .as_str()
        .context("missing staged publication evidence")?;
    store.stat_semantic(
        reference,
        chat,
        "application/json",
        "artifact_render_evidence",
    )?;
    let staged = parse_payload(&store.read_bytes_bounded(reference, chat, 32 * 1024 * 1024)?)?;
    ensure!(
        staged["schema"] == "variant1.artifact-render-evidence.v1"
            && staged["binding"] == binding(job)?,
        "publication does not match the admitted job"
    );
    let request = &job["input_manifest"];
    let formats = formats(request)?;
    let renders = staged["renders"]
        .as_array()
        .filter(|v| v.len() == formats.len())
        .context("missing render evidence")?;
    let validate = request["validate"] != false;
    let mut valid = true;
    for (item, format) in renders.iter().zip(&formats) {
        let digest = hash(&json!([job_id, format, VERSION]))?;
        ensure!(
            item["schema"] == "variant1.artifact-render.v1"
                && item["format"] == format.as_str()
                && item["artifact_id"] == request["artifact_id"]
                && item["revision"] == request["revision"]
                && item["status"] == "succeeded"
                && item["renderer"] == format!("variant1-rust-{format}")
                && item["renderer_version"] == VERSION
                && item["render_id"] == format!("render_{}", &digest[..32]),
            "invalid render identity"
        );
        let output = item["output_ref"]
            .as_str()
            .context("missing render output")?;
        let verified = store.stat_semantic(
            output,
            chat,
            media(format)?,
            &format!("artifact_render_{format}"),
        )?;
        ensure!(
            staged["digests"][format] == verified.sha256
                && (matches!(format.as_str(), "docx" | "pptx" | "xlsx")
                    || item["normalized_sha256"] == verified.sha256)
                && item["normalized_sha256"]
                    .as_str()
                    .is_some_and(|d| d.len() == 64 && d.bytes().all(|c| c.is_ascii_hexdigit())),
            "render output digest changed"
        );
        if let Some(diagnostics) = item["diagnostics_ref"].as_str() {
            store.stat_semantic(
                diagnostics,
                chat,
                "application/json",
                "artifact_render_diagnostics",
            )?;
        }
        for preview in text::list(&item["preview_refs"])? {
            store.stat_semantic(
                preview.as_str().context("invalid preview reference")?,
                chat,
                "image/png",
                "artifact_preview",
            )?;
        }
        let check = &item["validation"];
        ensure!(
            validate == check.is_object(),
            "publication validation state mismatch"
        );
        if validate {
            ensure!(
                check["schema"] == "variant1.artifact-validation.v1"
                    && check["validation_id"] == format!("validation_{}", &digest[..32])
                    && check["artifact_id"] == item["artifact_id"]
                    && check["revision"] == item["revision"]
                    && check["render_id"] == item["render_id"]
                    && check["validator"] == format!("structural:{format}")
                    && check["validator_version"] == VALIDATOR,
                "validation does not match the selected render"
            );
            let report = check["report_ref"]
                .as_str()
                .context("missing validation report")?;
            store.stat_semantic(
                report,
                chat,
                "application/json",
                "artifact_validation_report",
            )?;
            let report =
                parse_payload(&store.read_bytes_bounded(report, chat, 32 * 1024 * 1024)?)?;
            let findings = check["findings"]
                .as_array()
                .context("missing validation findings")?;
            ensure!(
                report["schema"] == "variant1.artifact-validation-report.v1"
                    && report["format"] == format.as_str()
                    && report["metrics"]["format"] == format.as_str()
                    && report["metrics"]["bytes"] == verified.bytes
                    && report["metrics"]["specification_present"] == true
                    && check["status"] == validation_status(findings)
                    && [
                        "artifact_id",
                        "revision",
                        "render_id",
                        "validator",
                        "validator_version",
                        "status",
                        "findings"
                    ]
                    .iter()
                    .all(|key| report[*key] == check[*key]),
                "validation report does not match the selected render"
            );
            if format == "pdf" {
                pdf::check_report(&report, source, output)?;
            }
            valid &= matches!(check["status"].as_str(), Some("passed" | "warning"));
        }
    }
    let rejected = request["require_valid"] != false && !valid;
    let recorded =
        super::versioned::store_publication(db, job, renders, source, !rejected, append)?;
    let manifest = json!({"schema":"variant1.artifact-publication.v1","artifact_id":request["artifact_id"],
        "revision":request["revision"],"artifact_version":recorded["version"],
        "renders":recorded["renders"],"validations":recorded["validations"],
        "alias":recorded["alias"],"valid":validate.then_some(valid)});
    let result = store.put_json(&manifest, "artifact_publication_manifest", chat)?;
    let (status, error, message) = if rejected {
        (
            "failed",
            "artifact validation failed",
            "Publication failed validation",
        )
    } else {
        ("succeeded", "", "Artifact publication completed")
    };
    Ok(json!({"status":status,"result_ref":result,"error":error,
        "progress":{"phase":"complete","current":formats.len(),"total":formats.len(),"message":message,
        "valid":manifest["valid"],"job_id":job_id}}))
}
