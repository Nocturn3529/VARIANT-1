use rustix::fs::{Mode, OFlags, open, openat};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fmt::Write,
    fs::File,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

pub(crate) struct Recording {
    pub(crate) name: String,
    pub(crate) bytes: u64,
    pub(crate) complete: bool,
    proof: Option<Proof>,
}

struct Proof {
    session: String,
    path_hash: [u8; 32],
    modified: f64,
}

fn owner(chat: &str) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(chat.as_bytes()) {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}

impl Proof {
    fn read(item: &Value) -> Option<Self> {
        let session = item["session_id"].as_str()?;
        let suffix = session.strip_prefix("session_")?;
        if suffix.len() != 32 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self {
            session: session.into(),
            path_hash: Sha256::digest(item["path"].as_str()?.as_bytes()).into(),
            modified: item["modified_at"].as_f64()?,
        })
    }
}

impl Recording {
    pub(super) fn read(item: &Value) -> Option<Self> {
        let name = item["name"].as_str()?;
        if !name.ends_with(".webm")
            || name.starts_with('.')
            || name.len() > 255
            || name.contains(['/', '\\', ':'])
            || name.chars().any(|c| {
                c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
        {
            return None;
        }
        let complete = item["complete"].as_bool()?;
        Some(Self {
            name: name.into(),
            bytes: item["bytes"].as_u64()?,
            complete,
            proof: if complete { Proof::read(item) } else { None },
        })
    }

    pub(crate) fn playable(&self) -> bool {
        self.proof.is_some()
    }

    fn verified(&self, profile: &Path, chat: &str) -> Option<PathBuf> {
        let proof = self.proof.as_ref()?;
        if chat.is_empty()
            || !self.complete
            || !profile.is_absolute()
            || !profile.symlink_metadata().ok()?.is_dir()
        {
            return None;
        }
        let folder = profile
            .canonicalize()
            .ok()?
            .join("data/browser/profiles/native")
            .join(owner(chat))
            .join("recordings")
            .join(&proof.session);
        let path = folder.join(&self.name);
        if <[u8; 32]>::from(Sha256::digest(path.to_str()?.as_bytes())) != proof.path_hash {
            return None;
        }
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let dirs = flags | OFlags::DIRECTORY;
        let mut fd = open("/", dirs, Mode::empty()).ok()?;
        for component in folder.components().skip(1) {
            let Component::Normal(name) = component else {
                return None;
            };
            fd = openat(&fd, name, dirs, Mode::empty()).ok()?;
        }
        let regular = |name: &str| {
            let file = File::from(openat(&fd, name, flags, Mode::empty()).ok()?);
            let meta = file.metadata().ok()?;
            (meta.is_file()
                && meta.nlink() == 1
                && meta.mode() & 0o111 == 0
                && meta.uid() == rustix::process::getuid().as_raw())
            .then_some((file, meta))
        };
        regular("complete")?;
        let (mut file, meta) = regular(&self.name)?;
        let mut header = [0; 4];
        file.read_exact(&mut header).ok()?;
        let current = path.symlink_metadata().ok()?;
        (header == [0x1a, 0x45, 0xdf, 0xa3]
            && meta.len() == self.bytes
            && meta
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_secs_f64()
                == proof.modified
            && current.dev() == meta.dev()
            && current.ino() == meta.ino()
            && path.canonicalize().ok()? == path)
            .then_some(path)
    }

    pub(crate) fn open(&self, profile: &Path, chat: &str) -> bool {
        self.verified(profile, chat)
            .and_then(objc2_foundation::NSURL::from_file_path)
            .is_some_and(|url| objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn playback_is_bound_to_completed_native_video_and_owning_chat() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let session = format!("session_{}", "a".repeat(32));
        let dir = root
            .join("data/browser/profiles/native")
            .join(owner("a"))
            .join("recordings")
            .join(&session);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("recording.webm");
        fs::write(&path, [0x1a, 0x45, 0xdf, 0xa3]).unwrap();
        let time = path
            .metadata()
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let mut item = json!({"name":"recording.webm","complete":true,"bytes":4,"path":path,
            "session_id":session,"modified_at":time});
        let video = Recording::read(&item).unwrap();
        assert!(video.verified(&root, "a").is_none());
        fs::write(dir.join("complete"), []).unwrap();
        assert_eq!(video.verified(&root, "a"), Some(path.clone()));
        assert!(video.verified(&root, "b").is_none());
        item["complete"] = false.into();
        assert!(!Recording::read(&item).unwrap().playable());
        item["complete"] = true.into();
        item["path"] = "/other/recording.webm".into();
        assert!(
            Recording::read(&item)
                .unwrap()
                .verified(&root, "a")
                .is_none()
        );
        let alias = dir.join("other");
        fs::hard_link(&path, &alias).unwrap();
        assert!(video.verified(&root, "a").is_none());
        fs::remove_file(&path).unwrap();
        symlink(&alias, &path).unwrap();
        assert!(video.verified(&root, "a").is_none());
    }
}
