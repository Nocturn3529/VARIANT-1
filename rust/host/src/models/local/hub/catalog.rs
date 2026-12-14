use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn repo_id(id: &str) -> Result<(&str, &str)> {
    let (owner, name) = id.split_once('/').context("missing repository owner")?;
    for part in [owner, name] {
        ensure!(
            part.len() <= 256
                && part.starts_with(|c: char| c.is_ascii_alphanumeric())
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
            "invalid repository name"
        );
    }
    Ok((owner, name))
}

pub(super) fn revision(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 256
            && !id.chars().any(|c| c.is_control() || c == '\\')
            && !id.split('/').any(|s| matches!(s, "" | "." | "..")),
        "invalid revision"
    );
    Ok(())
}

pub(super) fn gguf(path: &str) -> Result<()> {
    ensure!(
        path.len() <= 1024
            && path.to_ascii_lowercase().ends_with(".gguf")
            && !path
                .chars()
                .any(|c| c.is_control() || "\\:*?\"<>|".contains(c))
            && path.split('/').count() <= 16,
        "invalid GGUF path"
    );
    for part in path.split('/') {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        ensure!(
            !part.is_empty()
                && part.len() <= 255
                && !part.ends_with([' ', '.'])
                && !matches!(
                    stem.as_str(),
                    "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
                )
                && !(stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.as_bytes()[3].is_ascii_digit()),
            "invalid GGUF component"
        );
    }
    Ok(())
}

pub(super) fn selection(input: &Value) -> Result<Vec<String>> {
    let items = input.as_array().context("missing file selection")?;
    ensure!(
        !items.is_empty() && items.len() <= 256,
        "invalid file count"
    );
    let mut chosen = BTreeSet::new();
    for value in items {
        let name = value.as_str().context("invalid selection")?;
        gguf(name)?;
        chosen.insert(name.to_owned());
    }
    Ok(chosen.into_iter().collect())
}

pub(super) fn search(data: &Value, limit: usize) -> Result<Value> {
    let rows = data.as_array().context("invalid repository list")?;
    let items: Vec<_> = rows.iter().filter_map(|row| {
        let name = row["id"].as_str()?;
        repo_id(name).ok()?;
        let gated = row["gated"] == true || row["gated"].as_str().is_some_and(|s| !s.is_empty());
        Some(json!({"repo":name, "gated":gated, "downloads":row["downloads"].as_u64().unwrap_or(0),
            "likes":row["likes"].as_u64().unwrap_or(0),"updated":row["lastModified"].as_str().unwrap_or_default()}))
    }).take(limit).collect();
    Ok(json!({"items":items}))
}

fn split(name: &str) -> Option<(&str, usize, usize)> {
    let base = name.get(..name.len().checked_sub(5)?)?;
    let (prefix, total) = base
        .rsplit_once("-of-")
        .or_else(|| base.rsplit_once("-OF-"))
        .or_else(|| base.rsplit_once("-Of-"))
        .or_else(|| base.rsplit_once("-oF-"))?;
    let (stem, index) = prefix.rsplit_once('-')?;
    let digits = |s: &str| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(index) || !digits(total) {
        return None;
    }
    Some((stem, index.parse().ok()?, total.parse().ok()?))
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Part {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    pub projector: bool,
}

#[derive(Debug, Serialize)]
struct Variant {
    label: String,
    paths: Vec<String>,
    bytes: u64,
    complete: bool,
    projector: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct Catalog {
    pub repo: String,
    pub revision: String,
    files: Vec<Part>,
    variants: Vec<Variant>,
}

pub(super) struct Plan {
    pub parts: Vec<Part>,
    pub projector: String,
    pub bytes: u64,
}

impl Catalog {
    pub(super) fn parse(repo: &str, requested: &str, data: &Value) -> Result<Self> {
        let sha = data["sha"].as_str().context("missing immutable revision")?;
        ensure!(
            sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid revision"
        );
        if requested.len() == 40 && requested.bytes().all(|b| b.is_ascii_hexdigit()) {
            ensure!(
                requested.eq_ignore_ascii_case(sha),
                "changed requested revision"
            );
        }
        if let Some(id) = data.get("id") {
            ensure!(
                id.as_str().is_some_and(|v| v.eq_ignore_ascii_case(repo)),
                "changed repository"
            );
        }
        let mut files = Vec::new();
        let mut groups = BTreeMap::<String, Vec<usize>>::new();
        let mut names = BTreeSet::new();
        for row in data["siblings"].as_array().context("missing file list")? {
            let Some(name) = row["rfilename"].as_str() else {
                continue;
            };
            if !name.to_ascii_lowercase().ends_with(".gguf") {
                continue;
            }
            gguf(name)?;
            ensure!(names.insert(name) && files.len() < 8192, "invalid catalog");
            let lfs = &row["lfs"];
            let bytes = row["size"]
                .as_u64()
                .filter(|n| *n != 0)
                .or_else(|| lfs["size"].as_u64())
                .unwrap_or_default();
            if let Some(size) = lfs["size"].as_u64() {
                ensure!(size == bytes, "catalog size mismatch");
            }
            let hash = lfs["sha256"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            ensure!(
                !lfs.as_object()
                    .is_some_and(|map| map.contains_key("sha256"))
                    || hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid checksum"
            );
            let label = split(name).map_or(name, |s| s.0);
            groups
                .entry(label.to_owned())
                .or_default()
                .push(files.len());
            files.push(Part {
                path: name.to_owned(),
                bytes,
                sha256: hash,
                projector: name
                    .rsplit('/')
                    .next()
                    .unwrap()
                    .to_ascii_lowercase()
                    .contains("mmproj"),
            });
        }
        let mut variants = Vec::new();
        for (label, mut indices) in groups {
            indices.sort_by_key(|idx| &files[*idx].path);
            let mut bytes = 0u64;
            let mut complete = true;
            let mut paths = Vec::new();
            let projector = files[indices[0]].projector;
            for (i, id) in indices.iter().enumerate() {
                let file = &files[*id];
                bytes = bytes
                    .checked_add(file.bytes)
                    .context("model size overflow")?;
                complete &= projector == file.projector
                    && match split(&file.path) {
                        Some((_, index, total)) => index == i + 1 && total == indices.len(),
                        None => indices.len() == 1,
                    };
                paths.push(file.path.clone());
            }
            variants.push(Variant {
                label,
                paths,
                bytes,
                complete,
                projector,
            });
        }
        Ok(Self {
            repo: repo.to_owned(),
            revision: sha.to_owned(),
            files,
            variants,
        })
    }

    pub(super) fn plan(&self, paths: &[String]) -> Result<Plan> {
        let contains = |name: &String| paths.binary_search(name).is_ok();
        let mut primary = 0;
        let mut projector = String::new();
        for variant in &self.variants {
            if !variant.paths.iter().any(contains) {
                continue;
            }
            ensure!(
                variant.complete && variant.paths.iter().all(contains),
                "incomplete split model"
            );
            if variant.projector {
                ensure!(projector.is_empty(), "multiple projectors");
                projector = variant.paths[0].clone();
            } else {
                primary += 1;
            }
        }
        ensure!(primary == 1, "select one primary model");
        let mut parts = Vec::new();
        let mut bytes = 0u64;
        for file in self.files.iter().filter(|p| contains(&p.path)) {
            ensure!(file.bytes >= 4, "missing file size");
            bytes = bytes
                .checked_add(file.bytes)
                .context("download size overflow")?;
            parts.push(file.clone());
        }
        ensure!(parts.len() == paths.len(), "unknown file");
        Ok(Plan {
            parts,
            projector,
            bytes,
        })
    }
}
