use super::super::{Model, path};
use super::catalog::{File, gguf, repo, split};
use super::{Panel, Value, hex, json};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::Path;

#[cfg(test)]
mod tests;

pub(super) struct Target {
    pub(super) action: Value,
    primary: String,
    size: u64,
    paths: Vec<String>,
    projector: String,
    directory: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub files: Vec<File>,
    pub total_bytes: u64,
    pub metadata_file: String,
    pub metadata_bytes: u64,
}

fn group(name: &str) -> &str {
    split(name).map_or(name, |(stem, _, _)| stem)
}

fn complete(parts: &[&str]) -> bool {
    let Some(&first) = parts.first() else {
        return false;
    };
    parts.iter().enumerate().all(|(i, name)| match split(name) {
        Some((stem, index, total)) => {
            !stem.is_empty() && group(first) == stem && index == i + 1 && total == parts.len()
        }
        None => parts.len() == 1,
    })
}

impl Target {
    fn parse(row: &Value, runtime: &Value) -> Option<Self> {
        let model = Model::parse(row)?;
        if row["active"] != false || !model.downloaded || !model.verified() {
            return None;
        }
        let source = &row["source"];
        let projector = source["projector"].as_str()?;
        if source.as_object()?.len() != 4
            || !repo(source["repo"].as_str()?)
            || !hex(source["revision"].as_str()?, 40)
            || !(1..=256).contains(&source["paths"].as_array()?.len())
        {
            return None;
        }
        let mut paths = Vec::<String>::deserialize(&source["paths"]).ok()?;
        let mut names = BTreeSet::new();
        if !paths
            .iter()
            .all(|s| gguf(s) && names.insert(s.to_lowercase()))
        {
            return None;
        }
        paths.sort();
        let (vision, parts): (Vec<_>, Vec<_>) = paths
            .iter()
            .map(String::as_str)
            .partition(|name| !projector.is_empty() && group(name) == group(projector));
        if !complete(&parts)
            || (!projector.is_empty() && (vision.first() != Some(&projector) || !complete(&vision)))
        {
            return None;
        }
        let primary = parts[0].to_owned();
        let file = Path::new(&model.path);
        let directory = file.ancestors().nth(primary.split('/').count())?;
        if directory.join(&primary) != file
            || directory.as_os_str().is_empty()
            || !hex(directory.file_name()?.to_str()?, 24)
            || !directory.parent()?.ends_with("models/user/huggingface")
            || (projector.is_empty() && !model.projector.is_empty())
            || (!projector.is_empty() && directory.join(projector) != Path::new(&model.projector))
        {
            return None;
        }
        for key in ["model", "mmproj"] {
            let active = runtime[key].as_str()?;
            if !active.is_empty() && (!path(active) || Path::new(active).starts_with(directory)) {
                return None;
            }
        }
        Some(Self {
            action: json!({"operation":"delete","model_id":model.id,"file_identity":model.identity,"source":source}),
            primary,
            size: model.bytes,
            paths,
            projector: projector.into(),
            directory: directory.to_str()?.into(),
        })
    }

    pub(super) fn verify(&self, value: &Value) -> Option<Manifest> {
        if value["files"].as_array()?.len() != self.paths.len() {
            return None;
        }
        let manifest = Manifest::deserialize(value).ok()?;
        if manifest.metadata_file != "variant1-download.json" || manifest.metadata_bytes == 0 {
            return None;
        }
        let mut total = 0u64;
        for (file, expected) in manifest.files.iter().zip(&self.paths) {
            let vision = !self.projector.is_empty() && group(expected) == group(&self.projector);
            if file.path != *expected
                || file.bytes < 4
                || !file.sha256.is_empty()
                || file.projector != vision
                || (file.path == self.primary && file.bytes != self.size)
            {
                return None;
            }
            total = total.checked_add(file.bytes)?;
        }
        total.checked_add(manifest.metadata_bytes)?;
        (total == manifest.total_bytes).then_some(manifest)
    }
}

pub(super) fn eligible(data: &Value) -> Option<Vec<Target>> {
    if data["removal_review"] != "variant1.model-removal.v1"
        || data["guarded_controls"] != true
        || data["runtime"]["switching"] != false
        || !data["supported_actions"]
            .as_array()?
            .iter()
            .any(|v| v == "delete")
    {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut targets = vec![];
    for row in data["installed"].as_array()? {
        if !seen.insert(row["id"].as_str()?) {
            return None;
        }
        if row["removal_available"] == true
            && let Some(target) = Target::parse(row, &data["runtime"])
        {
            targets.push(target);
        }
    }
    Some(targets)
}

impl Panel {
    pub fn removable(&self, model: &Model) -> Option<usize> {
        self.removals.iter().position(|t| {
            t.action["model_id"] == model.id
                && model
                    .identity
                    .as_ref()
                    .is_some_and(|s| t.action["file_identity"] == *s)
        })
    }

    pub fn removal(&self, index: usize) -> Option<(&str, &Manifest)> {
        Some((
            &self.removals.get(index)?.directory,
            self.review.as_ref()?.removal.as_ref()?,
        ))
    }
}
