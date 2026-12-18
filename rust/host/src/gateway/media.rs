use super::{text, MessageId, State};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::PathBuf,
};
use variant1_runtime::artifacts::files::{Directory, Stage};

pub(super) const LIMIT: usize = 8;
pub(super) const MAX_BYTES: usize = 40 * 1024 * 1024;

pub(super) struct Destination {
    root: PathBuf,
    adapter: String,
    folder: String,
}

fn same_path(expected: &std::path::Path, supplied: &str) -> bool {
    let Some(expected) = expected.to_str() else {
        return false;
    };
    #[cfg(windows)]
    if let Some(local) = expected.strip_prefix(r"\\?\") {
        if local == supplied
            && matches!(std::path::Path::new(local).components().next(),
                Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
            && std::path::Path::new(local)
                .canonicalize()
                .is_ok_and(|path| path.as_os_str() == expected)
        {
            return true;
        }
    }
    if expected == supplied {
        return true;
    }
    cfg!(target_os = "macos")
        && (supplied.starts_with("/var/") || supplied.starts_with("/tmp/"))
        && expected.strip_prefix("/private") == Some(supplied)
}

pub(super) fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut out = String::new();
    let mut invalid = false;
    for c in base.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            out.push(c);
            invalid = false;
        } else if !invalid {
            out.push('-');
            invalid = true;
        }
    }
    let name = out.trim_matches(['.', '-']);
    let name = name[..name.len().min(120)].trim_end_matches(['.', '-']);
    if name.is_empty() {
        "attachment".into()
    } else {
        name.into()
    }
}

fn kind(mime: &str, name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, s)| s)
        .unwrap_or("")
        .to_ascii_lowercase();
    if mime.starts_with("image/")
        || matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tiff"
        )
    {
        "image"
    } else if mime.starts_with("text/")
        || matches!(mime, "application/json" | "application/xml")
        || matches!(
            ext.as_str(),
            "txt" | "md" | "csv" | "json" | "xml" | "html" | "tsv" | "log" | "py" | "js" | "rs"
        )
    {
        "text"
    } else {
        "file"
    }
}

impl Destination {
    pub(super) fn new(state: &State, id: &MessageId) -> Result<Self> {
        ensure!(
            matches!(id.adapter.as_str(), "telegram" | "discord"),
            "attachment adapter unavailable"
        );
        let root = state
            .config
            .parent()
            .and_then(|p| p.parent())
            .context("missing profile")?
            .to_owned();
        let key = format!("{}\0{}\0{}", id.adapter, id.conversation_id, id.message_id);
        Ok(Self {
            root,
            adapter: id.adapter.clone(),
            folder: format!("{:x}", Sha256::digest(key))[..24].into(),
        })
    }

    fn directory(&self, create: bool) -> Result<Directory> {
        let mut dir = Directory::open(&self.root, false)?;
        for name in [
            "data",
            "attachments",
            "messaging",
            &self.adapter,
            &self.folder,
        ] {
            dir = dir.child(name, create)?;
        }
        Ok(dir)
    }

    pub(super) fn stage(
        &self,
        raw: &[u8],
        name: &str,
        mime: &str,
        source_id: &str,
    ) -> Result<Value> {
        ensure!(
            (1..=MAX_BYTES).contains(&raw.len()),
            "invalid attachment size"
        );
        let name = safe_name(name);
        let digest = format!("{:x}", Sha256::digest(raw));
        let file = format!("{digest}-{name}");
        let dir = self.directory(true)?;
        let path = dir.path.join(&file);
        if dir.read(&file).is_err() {
            let mut stage = Stage::new(&dir)?;
            stage.writer().write_all(raw)?;
            stage.publish(&dir, file.as_ref(), false)?;
        }
        let meta = json!({"name":name,"kind":kind(mime,&name),"mime":mime,"path":path,
            "size":raw.len(),"sha256":digest,"source_id":source_id});
        let saved = self.checked(&meta)?;
        ensure!(saved == raw, "invalid staged attachment");
        Ok(meta)
    }

    fn checked(&self, item: &Value) -> Result<Vec<u8>> {
        let name = text(item, "name");
        let digest = text(item, "sha256");
        let size = item["size"]
            .as_u64()
            .filter(|n| (1..=MAX_BYTES as u64).contains(n))
            .context("invalid attachment size")?;
        ensure!(
            safe_name(name) == name
                && digest.len() == 64
                && digest.bytes().all(|c| c.is_ascii_hexdigit())
                && matches!(text(item, "kind"), "text" | "image" | "file")
                && text(item, "mime").len() <= 255,
            "invalid attachment metadata"
        );
        let dir = self.directory(false)?;
        let filename = format!("{digest}-{name}");
        ensure!(
            same_path(&dir.path.join(&filename), text(item, "path")),
            "attachment scope changed"
        );
        let file = dir.read(filename)?;
        ensure!(file.metadata()?.len() == size, "attachment size changed");
        let mut bytes = Vec::with_capacity(size as usize);
        file.take(size + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == size && format!("{:x}", Sha256::digest(&bytes)) == digest,
            "attachment changed"
        );
        Ok(bytes)
    }
}

#[derive(Default)]
pub struct Attachments(Option<(Destination, Vec<Value>)>);

impl Attachments {
    pub(super) fn from_payload(state: &State, id: &MessageId, payload: &Value) -> Result<Self> {
        let rows = payload["attachments"]
            .as_array()
            .context("missing attachments")?;
        if rows.is_empty() {
            ensure!(
                payload["metadata"]
                    .get("attachment_count")
                    .is_none_or(|n| *n == 0),
                "attachment count changed"
            );
            return Ok(Self::default());
        }
        ensure!(
            rows.len() <= LIMIT && payload["metadata"]["attachment_count"] == rows.len(),
            "attachment count changed"
        );
        Ok(Self(Some((Destination::new(state, id)?, rows.clone()))))
    }

    pub(crate) fn labels(&self) -> Vec<Value> {
        let Some((_, items)) = &self.0 else {
            return vec![];
        };
        items
            .iter()
            .map(|item| json!({"name":item["name"],"kind":item["kind"]}))
            .collect()
    }

    pub(crate) fn visit(&self, mut f: impl FnMut(&Value, &[u8])) -> Result<()> {
        if let Some((dir, items)) = &self.0 {
            for item in items {
                f(item, &dir.checked(item)?);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_cannot_redirect_a_verified_attachment_to_another_ticket() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut dir = Destination {
            root: temp.path().canonicalize()?,
            adapter: "telegram".into(),
            folder: "first".into(),
        };
        let item = dir.stage(b"hello", "sample.txt", "text/plain", "fixture")?;
        let mut replacement = item.clone();
        replacement["path"] = json!(temp.path().join("outside.txt"));
        std::fs::write(temp.path().join("outside.txt"), b"hello")?;
        assert!(dir.checked(&replacement).is_err());
        dir.folder = "second".into();
        dir.stage(b"hello", "sample.txt", "text/plain", "fixture")?;
        assert!(dir.checked(&item).is_err());
        Ok(())
    }

    #[test]
    fn source_alias_is_limited_to_the_mac_system_prefix() {
        let expected = std::path::Path::new("/private/var/tmp/inbox/item");
        assert_eq!(
            same_path(expected, "/var/tmp/inbox/item"),
            cfg!(target_os = "macos")
        );
        assert!(!same_path(expected, "/var/tmp/inbox/../inbox/item"));
        assert!(!same_path(expected, "/var/tmp/other/item"));
        assert!(!same_path(
            std::path::Path::new("/private/profiles/file"),
            "/profiles/file"
        ));
    }
}
