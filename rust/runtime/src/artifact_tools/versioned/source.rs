use super::{canonical, ArtifactTools, SPEC_MEDIA};
use crate::artifacts::files::Directory;
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{ImageFormat, ImageReader, Limits};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use variant1_kernel_supervisor::bridge::parse_payload;

const SPEC_LIMIT: usize = 16 * 1024 * 1024;
const IMAGE_LIMIT: usize = 12 * 1024 * 1024;

pub(super) fn read(
    tools: &ArtifactTools,
    id: &str,
    expected: Option<i64>,
    record: &Value,
) -> Result<Value> {
    let revision = &record["revision"];
    ensure!(
        revision["artifact_id"] == id
            && revision["media_type"] == SPEC_MEDIA
            && revision["revision"]
                .as_i64()
                .is_some_and(|v| v > 0 && expected.is_none_or(|n| n == v)),
        "invalid artifact source identity"
    );
    let reference = revision["source_ref"]
        .as_str()
        .or_else(|| revision["content_ref"].as_str())
        .context("missing artifact source")?;
    let scope = &record["scope"];
    let work = tools.work.as_ref().context("artifact work unavailable")?;
    ensure!(
        scope.as_object().is_some_and(|fields| fields
            .iter()
            .all(|(key, value)| work.scope.get(key) == Some(value))),
        "artifact source scope mismatch"
    );
    let grant = super::scope_id(scope, id);
    let store = &tools.store;
    let item = store.stat_semantic(reference, &grant, SPEC_MEDIA, "artifact_specification")?;
    ensure!(
        item.bytes <= SPEC_LIMIT as u64,
        "artifact specification exceeds 16 MiB"
    );
    if let Some(manifest_ref) = revision["manifest_ref"].as_str() {
        store.stat_semantic(
            manifest_ref,
            &grant,
            "application/json",
            "artifact_source_manifest",
        )?;
        let manifest =
            parse_payload(&store.read_bytes_bounded(manifest_ref, &grant, SPEC_LIMIT as u64)?)?;
        ensure!(
            manifest["schema"] == "variant1.artifact-source-manifest.v1"
                && manifest["artifact_id"] == id
                && manifest["source_ref"] == reference
                && manifest["source_sha256"] == item.sha256
                && manifest["source_bytes"] == item.bytes
                && manifest["scope"] == *scope
                && manifest["producer"] == revision["producer"],
            "artifact source manifest mismatch"
        );
    }
    let spec = parse_payload(&store.read_bytes_bounded(reference, &grant, SPEC_LIMIT as u64)?)?;
    ensure!(spec.is_object(), "invalid artifact specification");
    Ok(spec)
}

fn embedded_image(cwd: &Path, block: &mut Value, remaining: &mut usize) -> Result<()> {
    let path = block
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty());
    let bytes = if let Some(path) = path {
        ensure!(
            block["data_base64"].as_str().unwrap_or_default().is_empty(),
            "supply one image source"
        );
        let file = if let Some(relative) = path.strip_prefix("~/") {
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .context("home directory unavailable")?;
            PathBuf::from(home).join(relative)
        } else {
            cwd.join(path)
        };
        let parent = Directory::open(
            file.parent().context("missing image parent directory")?,
            false,
        )?;
        let file = parent.read(file.file_name().context("missing image filename")?)?;
        let mut bytes = Vec::new();
        file.take(IMAGE_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
        bytes
    } else {
        let encoded = block["data_base64"]
            .as_str()
            .context("an image requires data_base64 or path")?;
        ensure!(
            encoded.len() <= SPEC_LIMIT,
            "image exceeds the 12 MiB limit"
        );
        STANDARD.decode(encoded)?
    };
    ensure!(
        !bytes.is_empty() && bytes.len() <= IMAGE_LIMIT,
        "image must contain 1 byte to 12 MiB"
    );
    *remaining = remaining
        .checked_sub(bytes.len().div_ceil(3) * 4)
        .context("artifact specification exceeds 16 MiB")?;
    let mut reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    let media = match reader.format() {
        Some(ImageFormat::Png) => "image/png",
        Some(ImageFormat::Jpeg) => "image/jpeg",
        _ => bail!("expected a PNG or JPEG image"),
    };
    if let Some(provided) = block["mime_type"].as_str() {
        ensure!(
            provided.eq_ignore_ascii_case(media),
            "artifact image media type mismatch"
        );
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().context("invalid artifact image")?;
    block.as_object_mut().unwrap().remove("path");
    block["data_base64"] = STANDARD.encode(bytes).into();
    block["mime_type"] = media.into();
    Ok(())
}

fn freeze(
    cwd: &Path,
    spec: &mut Value,
    remaining: &mut usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    if spec["type"] == "image" {
        check()?;
        embedded_image(cwd, spec, remaining)?;
    }
    match spec {
        Value::Object(object) => {
            for child in object.values_mut() {
                freeze(cwd, child, remaining, check)?;
            }
        }
        Value::Array(array) => {
            for child in array {
                freeze(cwd, child, remaining, check)?;
            }
        }
        _ => (),
    }
    Ok(())
}

pub(super) fn prepare(
    tools: &ArtifactTools,
    id: &str,
    scope: &Value,
    args: &mut Value,
    check: &dyn Fn() -> Result<()>,
) -> Result<Value> {
    let mut spec = args["specification"].take();
    ensure!(
        spec.as_object().is_some_and(|m| !m.is_empty()),
        "missing artifact specification"
    );
    let mut remaining = SPEC_LIMIT;
    freeze(&tools.cwd, &mut spec, &mut remaining, check)?;
    let schema = spec["schema"]
        .as_str()
        .unwrap_or("variant1.artifact-spec.v1");
    let mut metadata = json!({"specification_schema":schema});
    if let Some(extra) = args["metadata"].as_object() {
        metadata.as_object_mut().unwrap().extend(extra.clone());
    }
    let raw = canonical(spec)?;
    ensure!(
        raw.len() <= SPEC_LIMIT && canonical(metadata.clone())?.len() <= SPEC_LIMIT,
        "artifact specification exceeds 16 MiB"
    );
    let producer =
        json!({"source":"ipython","run_id":tools.origin["run_id"].as_str().unwrap_or_default()});
    let grant = super::scope_id(scope, id);
    check()?;
    let reference = tools
        .store
        .put_bytes(&raw, SPEC_MEDIA, "artifact_specification", &grant)?;
    let manifest = tools.store.put_json(
        &json!({
            "schema":"variant1.artifact-source-manifest.v1","artifact_id":id,"source_ref":reference,
            "source_sha256":format!("{:x}",Sha256::digest(&raw)),"source_bytes":raw.len(),
            "scope":scope,"producer":producer,
        }),
        "artifact_source_manifest",
        &grant,
    )?;
    args.as_object_mut().unwrap().remove("specification");
    args.as_object_mut().unwrap().remove("metadata");
    Ok(json!({"ref":reference,"manifest_ref":manifest,"metadata":metadata,"producer":producer}))
}
