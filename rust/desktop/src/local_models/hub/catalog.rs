use super::super::{hex, text};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

pub(super) fn repo(id: &str) -> bool {
    let part = |s: &str| {
        s.len() <= 256
            && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
    };
    id.split_once('/').is_some_and(|(a, b)| part(a) && part(b))
}

pub(super) fn gguf(path: &str) -> bool {
    text(path, 1024)
        && path.to_ascii_lowercase().ends_with(".gguf")
        && !path.contains(['\\', ':', '*', '?', '"', '<', '>', '|', '\u{00ad}'])
        && path.split('/').count() <= 16
        && path.split('/').all(|s| {
            let stem = s
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_ascii_uppercase();
            !s.is_empty()
                && s.len() <= 255
                && s.trim() == s
                && !s.ends_with('.')
                && !matches!(
                    stem.as_str(),
                    "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
                )
                && !(stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.as_bytes()[3].is_ascii_digit())
        })
}

pub(super) fn split(path: &str) -> Option<(&str, usize, usize)> {
    let stem = path.get(..path.len().checked_sub(5)?)?;
    let mut parts = stem.rsplitn(4, '-');
    let (total, of, index, label) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let digits = |s: &str| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit());
    (of.eq_ignore_ascii_case("of") && digits(index) && digits(total)).then_some((
        label,
        index.parse().ok()?,
        total.parse().ok()?,
    ))
}

#[derive(Deserialize)]
pub(crate) struct Repository {
    pub repo: String,
    pub gated: bool,
    pub downloads: u64,
}

pub(super) fn search(value: &Value) -> Option<Vec<Repository>> {
    let rows = value["items"].as_array()?;
    let mut seen = BTreeSet::new();
    (rows.len() <= 20).then_some(())?;
    rows.iter()
        .map(|row| {
            let item = Repository::deserialize(row).ok()?;
            (repo(&item.repo) && seen.insert(item.repo.to_ascii_lowercase())).then_some(item)
        })
        .collect()
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct File {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    pub projector: bool,
}

#[derive(Deserialize)]
pub(crate) struct Variant {
    pub label: String,
    pub paths: Vec<String>,
    pub bytes: u64,
    pub complete: bool,
    pub projector: bool,
}

pub(crate) struct Catalog {
    pub repo: String,
    pub revision: String,
    pub variants: Vec<Variant>,
    pub id: String,
    pub until: Instant,
    pub model: Option<usize>,
    pub projector: Option<usize>,
    files: BTreeMap<String, File>,
}

impl Catalog {
    pub(super) fn parse(output: &Value, expected: &str, sent: Instant) -> Option<Self> {
        let revision = output["revision"].as_str()?;
        let id = output["catalog_id"].as_str()?;
        let ttl = output["remaining_ms"].as_u64()?;
        let rows = output["files"].as_array()?;
        if output["repo"] != expected
            || !hex(revision, 40)
            || !hex(id, 64)
            || !(1..=300_000).contains(&ttl)
            || rows.len() > 8192
            || output["variants"].as_array()?.len() > rows.len()
        {
            return None;
        }
        let mut files = BTreeMap::new();
        let mut names = BTreeSet::new();
        for row in rows {
            let file = File::deserialize(row).ok()?;
            if !gguf(&file.path)
                || !names.insert(file.path.to_lowercase())
                || (!file.sha256.is_empty() && !hex(&file.sha256, 64))
                || file.projector
                    != file
                        .path
                        .rsplit('/')
                        .next()?
                        .to_ascii_lowercase()
                        .contains("mmproj")
            {
                return None;
            }
            files.insert(file.path.clone(), file);
        }
        let mut variants = Vec::<Variant>::deserialize(&output["variants"]).ok()?;
        let mut seen = BTreeSet::new();
        let mut labels = BTreeSet::new();
        for v in &mut variants {
            if v.paths.is_empty() || !text(&v.label, 1024) || !labels.insert(v.label.clone()) {
                return None;
            }
            let mut size = 0u64;
            for (n, name) in v.paths.iter().enumerate() {
                let f = files.get(name)?;
                if !seen.insert(name.clone()) || f.projector != v.projector {
                    return None;
                }
                size = size.checked_add(f.bytes)?;
                let matches = match split(name) {
                    Some((stem, i, total)) => {
                        stem == v.label && i == n + 1 && total == v.paths.len()
                    }
                    None => name == &v.label && v.paths.len() == 1,
                };
                v.complete &= matches && f.bytes >= 4 && v.paths.len() <= 256;
            }
            if size != v.bytes {
                return None;
            }
        }
        if seen.len() != files.len() {
            return None;
        }
        Some(Self {
            repo: expected.into(),
            revision: revision.into(),
            files,
            variants,
            id: id.into(),
            until: sent + Duration::from_millis(ttl),
            model: None,
            projector: None,
        })
    }

    pub fn selected(&self) -> Option<Selection<'_>> {
        let model = self.variants.get(self.model?)?;
        let projector = self.projector.and_then(|i| self.variants.get(i));
        if model.projector
            || !model.complete
            || self.projector.is_some() && projector.is_none_or(|p| !p.complete || !p.projector)
        {
            return None;
        }
        let mut files = vec![];
        let mut bytes = 0u64;
        for item in std::iter::once(model).chain(projector) {
            bytes = bytes.checked_add(item.bytes)?;
            for path in &item.paths {
                files.push(self.files.get(path)?);
            }
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        (files.len() <= 256).then_some(Selection { files, bytes })
    }
}

pub(crate) struct Selection<'a> {
    pub files: Vec<&'a File>,
    pub bytes: u64,
}

impl Selection<'_> {
    pub fn paths(&self) -> Vec<&str> {
        self.files.iter().map(|file| file.path.as_str()).collect()
    }

    pub(super) fn matches(&self, manifest: &Value) -> bool {
        if manifest["total_bytes"] != self.bytes
            || manifest["files"]
                .as_array()
                .is_none_or(|a| a.len() != self.files.len())
        {
            return false;
        }
        let Ok(mut files) = Vec::<File>::deserialize(&manifest["files"]) else {
            return false;
        };
        files.sort_by(|a, b| a.path.cmp(&b.path));
        files.iter().eq(self.files.iter().copied())
    }
}

#[derive(Deserialize)]
pub(crate) struct Job {
    pub id: String,
    pub repo: String,
    pub revision: String,
    pub status: String,
    pub paths: Vec<String>,
    pub done_bytes: u64,
    pub total_bytes: u64,
}

impl Job {
    pub(super) fn parse(row: &Value) -> Option<Self> {
        let j = Self::deserialize(row).ok()?;
        if !hex(j.id.strip_prefix("download_")?, 32)
            || !repo(&j.repo)
            || !hex(&j.revision, 40)
            || !matches!(
                j.status.as_str(),
                "running" | "done" | "failed" | "cancelled" | "interrupted"
            )
            || !(1..=256).contains(&j.paths.len())
            || !j.paths.iter().all(|p| gguf(p))
            || !j.paths.windows(2).all(|a| a[0] < a[1])
            || j.total_bytes == 0
            || j.done_bytes > j.total_bytes
        {
            return None;
        }
        Some(j)
    }
}
