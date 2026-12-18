mod parts;

use super::super::catalog::{qualified, rules, Rule};
use anyhow::{ensure, Context, Result};
pub(super) use parts::{file_set_id, split, staging_id};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Selection {
    pub path: String,
    pub projector: String,
    files: Vec<(PathBuf, Stamp)>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Stamp {
    modified: SystemTime,
    length: u64,
    #[cfg(any(unix, windows))]
    identity: (u64, u64),
    links: u64,
}

impl Stamp {
    pub(super) fn bytes(&self) -> u64 {
        self.length
    }

    pub fn file(path: &Path) -> Result<Self> {
        let file = path.symlink_metadata()?;
        ensure!(file.is_file() && canonical(path), "local file changed");
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        let (identity, links) = parts::windows_id(path)?;
        Ok(Self {
            modified: file.modified()?,
            length: file.len(),
            #[cfg(unix)]
            identity: (file.dev(), file.ino()),
            #[cfg(unix)]
            links: file.nlink(),
            #[cfg(windows)]
            identity,
            #[cfg(windows)]
            links,
            #[cfg(not(any(unix, windows)))]
            links: 1,
        })
    }
}

impl Selection {
    pub fn visible(&self) -> Self {
        if !self.path.is_empty() && self.stamps().is_ok() {
            self.clone()
        } else {
            Self::default()
        }
    }

    pub fn stamps(&self) -> Result<Vec<Stamp>> {
        ensure!(!self.files.is_empty(), "local model unavailable");
        self.files
            .iter()
            .map(|(path, expected)| {
                let current = Stamp::file(path)?;
                ensure!(current == *expected, "local model file changed");
                Ok(current)
            })
            .collect()
    }

    pub fn name(&self) -> &str {
        Path::new(&self.path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
    }
}

pub(super) fn key(path: &str) -> String {
    #[cfg(windows)]
    {
        path.trim_start_matches(r"\\?\")
            .replace('/', "\\")
            .to_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_owned()
    }
}

fn canonical(path: &Path) -> bool {
    match (
        path.to_str(),
        path.canonicalize().ok().as_deref().and_then(Path::to_str),
    ) {
        (Some(raw), Some(real)) => key(raw) == key(real),
        _ => false,
    }
}

fn tokens(name: &str) -> Vec<&str> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|v| !v.is_empty())
        .collect()
}

fn related<'a>(model: &str, projectors: &'a [String]) -> Option<&'a String> {
    let stem = model.strip_suffix(".gguf")?;
    let wanted = tokens(stem);
    let mut best = None;
    let mut highest = 0;
    for file in projectors {
        let lower = file.to_ascii_lowercase();
        let stem = lower.strip_suffix(".gguf")?;
        let candidate = stem
            .strip_prefix("mmproj")
            .or_else(|| stem.strip_prefix("mproj"))
            .unwrap_or(stem);
        let count = wanted
            .iter()
            .copied()
            .zip(tokens(candidate))
            .take_while(|(a, b)| a == b)
            .count();
        if count > highest && count >= 2 && count >= wanted.len().min(3) {
            best = Some(file);
            highest = count;
        }
    }
    best
}

fn quoted(text: &str) -> String {
    let mut escaped = String::new();
    for unit in serde_json::to_string(text).unwrap().encode_utf16() {
        if unit < 127 {
            escaped.push(unit as u8 as char)
        } else {
            escaped.push_str(&format!("\\u{unit:04x}"))
        }
    }
    escaped
}

pub(super) fn download_id(repo: &str, revision: &str, paths: &[String]) -> String {
    let names = paths.iter().map(|s| quoted(s)).collect::<Vec<_>>();
    let encoded = format!(
        "[{}, {}, [{}]]",
        quoted(repo),
        quoted(revision),
        names.join(", ")
    );
    let digest = format!("{:x}", Sha256::digest(encoded));
    digest[..24].to_owned()
}

pub(super) fn download(directory: &Path, identity: &str) -> Option<Value> {
    let path = directory.join("variant1-download.json");
    let before = Stamp::file(&path).ok()?;
    if before.length > 1024 * 1024 {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut buf = Vec::new();
    options
        .open(&path)
        .ok()?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > 1024 * 1024 || Stamp::file(&path).ok()? != before {
        return None;
    }
    let data = variant1_kernel_supervisor::bridge::parse_payload(&buf).ok()?;
    let repo = data["repo"].as_str()?;
    let revision = data["revision"].as_str()?;
    let paths = data["paths"].as_array()?;
    let projector = match data.get("projector") {
        Some(value) => value.as_str()?,
        None => "",
    };
    if paths.is_empty()
        || paths.len() > 256
        || (!projector.is_empty() && !paths.iter().any(|p| p == projector))
    {
        return None;
    }
    let mut names = Vec::new();
    for path in paths {
        let name = path.as_str()?;
        if name.contains(['\\', ':', '\0'])
            || !name.to_ascii_lowercase().ends_with(".gguf")
            || name.split('/').any(|c| matches!(c, "" | "." | ".."))
        {
            return None;
        }
        names.push(name.to_owned());
    }
    if identity != download_id(repo, revision, &names) {
        return None;
    }
    if let Some(stamp) = data.get("native_file_set") {
        if stamp.as_str()? != file_set_id(directory, &data).ok()? {
            return None;
        }
    }
    Some(json!({"repo":repo,"revision":revision,"paths":paths,"projector":projector}))
}

pub(super) struct Library {
    pub root: PathBuf,
    rules: Vec<Rule>,
}

pub(super) struct Entry {
    pub selection: Selection,
    pub size: u64,
    name: String,
    source: Option<Value>,
}

impl Entry {
    pub fn row(&self) -> Value {
        let mut row = json!({"path":self.selection.path,"name":self.name,"size_bytes":self.size,
            "vision":!self.selection.projector.is_empty(),"mmproj":self.selection.projector});
        if let Some(source) = &self.source {
            row["source"] = source.clone()
        }
        row
    }

    pub fn installed(&self, active: &str) -> Value {
        let mut row = self.row();
        let digest = format!("{:x}", Sha256::digest(key(&self.selection.path)));
        row["id"] = format!("local_{}", &digest[..24]).into();
        row["active"] = (key(active) == key(&self.selection.path)).into();
        row["managed_download"] = self.source.is_some().into();
        if self.source.is_none() {
            row["source"] = json!({})
        }
        row
    }
}

impl Library {
    pub fn new(settings: &Value, data_dir: &Path) -> Result<Self> {
        let root = data_dir.canonicalize()?;
        #[cfg(windows)]
        let root = match root.to_str().and_then(|path| path.strip_prefix(r"\\?\")) {
            Some(local)
                if matches!(Path::new(local).components().next(),
                    Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_)))
                    && Path::new(local)
                        .canonicalize()
                        .is_ok_and(|full| full == root) =>
            {
                PathBuf::from(local)
            }
            _ => root,
        };
        Ok(Self {
            root: root.join("models").join("user"),
            rules: rules(settings)?,
        })
    }

    pub fn allowed(&self, selection: &Selection) -> bool {
        !selection.path.is_empty()
            && qualified(
                &self.rules,
                "local",
                selection.name(),
                "llama_cpp.chat_completions",
            )
    }

    pub fn scan(&self) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        let mut folders = vec![self.root.clone()];
        let mut cache = HashMap::new();
        while let Some(folder) = folders.pop() {
            match folder.symlink_metadata() {
                Ok(meta) if meta.is_dir() && canonical(&folder) => (),
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            }
            let mut nested = Vec::new();
            let mut projectors = Vec::new();
            let mut models = Vec::new();
            for item in fs::read_dir(&folder)? {
                let item = item?;
                let Ok(kind) = item.file_type() else { continue };
                if kind.is_dir() {
                    nested.push(item.path());
                    continue;
                }
                if !kind.is_file() {
                    continue;
                }
                let Ok(name) = item.file_name().into_string() else {
                    continue;
                };
                if name.trim() != name || name.chars().any(char::is_control) {
                    continue;
                }
                let lower = name.to_ascii_lowercase();
                if !lower.ends_with(".gguf") || split(&name).is_some_and(|(_, i, _)| i != 1) {
                    continue;
                }
                if lower.contains("mproj") {
                    projectors.push(name);
                } else {
                    models.push(name);
                }
            }
            nested.sort();
            folders.extend(nested.into_iter().rev());
            models.sort();
            projectors.sort();
            for name in models {
                let file = folder.join(&name);
                let Ok(stamp) = Stamp::file(&file) else {
                    continue;
                };
                let relative = file
                    .strip_prefix(&self.root)?
                    .to_str()
                    .context("invalid model path")?
                    .replace(std::path::MAIN_SEPARATOR, "/");
                let path = file.to_str().context("invalid model path")?.to_owned();
                let managed = relative
                    .strip_prefix("huggingface/")
                    .and_then(|s| s.split_once('/'));
                let manifest = managed.and_then(|(id, sub)| {
                    let dir = self.root.join("huggingface").join(id);
                    let source = cache
                        .entry(id.to_owned())
                        .or_insert_with(|| download(&dir, id))
                        .as_ref()?;
                    source["paths"]
                        .as_array()?
                        .iter()
                        .any(|p| p == sub)
                        .then_some((dir, source))
                });
                if manifest.is_none()
                    && managed.is_some_and(|(id, _)| {
                        (id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                            || self
                                .root
                                .join("huggingface")
                                .join(id)
                                .join("variant1-download.json")
                                .symlink_metadata()
                                .is_ok()
                    })
                {
                    continue;
                }
                let candidate = match &manifest {
                    Some((dir, src)) => src["projector"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .map(|v| dir.join(v)),
                    None => {
                        related(&name.to_ascii_lowercase(), &projectors).map(|p| folder.join(p))
                    }
                };
                let projector = candidate
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let Ok(selection) = Selection::pin(path, projector, manifest.as_ref()) else {
                    continue;
                };
                if selection.files[0].1 != stamp {
                    continue;
                }
                entries.push(Entry {
                    selection,
                    size: stamp.length,
                    name: relative,
                    source: manifest.map(|(_, src)| src.clone()),
                });
            }
        }
        Ok(entries)
    }

    pub fn resolve(&self, raw: &str) -> Option<String> {
        let path = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            let normalized = raw.replace('\\', "/");
            let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
            let lower = normalized.to_ascii_lowercase();
            let relative = if lower.starts_with("models/user/") {
                &normalized[12..]
            } else if lower.starts_with("models/") {
                &normalized[7..]
            } else {
                normalized
            };
            if relative.contains(':') || relative.split('/').any(|s| matches!(s, "" | ".." | ".")) {
                return None;
            }
            self.root.join(relative)
        };
        let root = key(self.root.to_str()?);
        let candidate = key(path.to_str()?);
        if !Path::new(&candidate).starts_with(root)
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            || !canonical(&path)
        {
            return None;
        }
        path.to_str().map(str::to_owned)
    }

    pub fn find(&self, path: &str) -> Result<Entry> {
        let wanted = key(path);
        self.scan()?
            .into_iter()
            .find(|e| key(&e.selection.path) == wanted && self.allowed(&e.selection))
            .context("local model unavailable")
    }

    pub fn configured(&self, path: &str, projector: &str) -> Option<Selection> {
        let exact = self.resolve(path)?;
        let entry = self.find(&exact).ok()?;
        let mut selection = entry.selection;
        if !projector.is_empty() {
            let pinned = self.resolve(projector)?;
            let name = Path::new(&pinned)
                .file_name()?
                .to_str()?
                .to_ascii_lowercase();
            if !name.ends_with(".gguf")
                || key(&selection.path) == key(&pinned)
                || (!name.contains("mproj") && key(&selection.projector) != key(&pinned))
                || Stamp::file(Path::new(&pinned)).is_err()
            {
                return None;
            }
            if key(&selection.projector) != key(&pinned) {
                if entry.source.is_some() {
                    return None;
                }
                selection = Selection::pin(selection.path, pinned, None).ok()?;
            }
        }
        Some(selection)
    }

    pub fn matches(&self, selected: &Selection, path: &str) -> bool {
        if selected.path.is_empty() || selected.stamps().is_err() {
            return false;
        }
        if path.is_empty() || key(path) == key(&selected.path) {
            return true;
        }
        if !path.contains(['/', '\\']) {
            return key(selected.name()) == key(path)
                && self.scan().is_ok_and(|rows| {
                    rows.into_iter()
                        .filter(|e| key(e.selection.name()) == key(path))
                        .count()
                        == 1
                });
        }
        self.resolve(path)
            .is_some_and(|resolved| key(&resolved) == key(&selected.path))
    }
}
