pub(super) mod keys;

use super::{field, legacy, nonce, settings, Config};
use crate::artifacts::files::{regular_or_missing, Directory};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

struct Lock(File);

impl Lock {
    fn take(dir: &Directory) -> Result<Self> {
        let path = dir.path.join("owner.lock");
        regular_or_missing(&path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x0020_0000);
        }
        let file = options.open(&path)?;
        ensure!(
            regular_or_missing(&path)? && file.metadata()?.is_file(),
            "Invalid browser lock"
        );
        file.try_lock().context("Browser profile already owned")?;
        Ok(Self(file))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn key(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn owner(root: &Path, chat: &str) -> PathBuf {
    root.join("native").join(key(chat.as_bytes()))
}

fn identity(chat: &str, selection: &Value) -> Result<String> {
    let mut fields = json!({"chat":chat});
    for name in [
        "mode",
        "browser_id",
        "profile_id",
        "executable_path",
        "cloud_provider",
        "project_id",
        "cdp_url",
    ] {
        if let Some(value) = selection.get(name) {
            fields[name] = value.clone();
        }
    }
    Ok(key(&serde_json::to_vec(&fields)?))
}

pub(super) struct Profile {
    pub data: PathBuf,
    pub pins: Value,
    pub home: PathBuf,
    pub recording: Option<Directory>,
    _chat: Lock,
    _endpoint: Option<Lock>,
}

impl Profile {
    pub fn acquire(config: &Config, chat: &str, session: &str, selection: &Value) -> Result<Self> {
        let mode = field(selection, "mode");
        let root = &config.profiles;
        let chat_dir = Directory::open(&owner(root, chat), true)?;
        let chat_lock = Lock::take(&chat_dir)?;
        let endpoint = if mode == "cdp" {
            let address = settings::cdp_authority(field(selection, "cdp_url"))?;
            let directory =
                Directory::open(&root.join("endpoints").join(key(address.as_bytes())), true)?;
            Some(Lock::take(&directory)?)
        } else {
            None
        };
        let prior = if mode == "cdp" {
            None
        } else {
            legacy::bound_profile(&config.db, root, chat, selection)?
        };
        let key = identity(chat, selection)?;
        if mode == "cloud" && prior.is_some() {
            let native = chat_dir.path.join("profiles").join(&key);
            if native.try_exists()? {
                let dir = Directory::open(&native, false)?;
                ensure!(
                    !super::cloud::pending(&dir.path, field(selection, "cloud_provider"))?,
                    "Ambiguous cloud browser ownership."
                );
            }
        }
        let pins = prior
            .as_ref()
            .map_or_else(|| json!({}), |(_, pins)| pins.clone());
        let data = match prior {
            Some((path, _)) => Directory::open(&path, false)?.path,
            None => {
                ensure!(
                    mode != "personal",
                    "Choose an existing isolated personal profile."
                );
                let scope = chat_dir.child("profiles", true)?.child(key, true)?;
                if mode == "cloud" {
                    scope.path
                } else {
                    scope.child("chromium", true)?.path
                }
            }
        };
        let recording = if selection["record_sessions"] == true {
            let recordings = chat_dir.child("recordings", true)?;
            ensure!(
                !recordings.path.join(session).try_exists()?,
                "Duplicate recording id"
            );
            Some(recordings.child(session, true)?)
        } else {
            None
        };
        Ok(Self {
            pins,
            data,
            home: chat_dir.child("runtime", true)?.path,
            recording,
            _chat: chat_lock,
            _endpoint: endpoint,
        })
    }

    pub fn complete_recording(&self) -> Result<()> {
        if let Some(dir) = &self.recording {
            let stage = crate::artifacts::files::Stage::new(dir)?;
            stage.publish(dir, "complete".as_ref(), false)?;
        }
        Ok(())
    }
}

pub(super) fn session_id() -> Result<String> {
    Ok(format!("session_{}", nonce()?))
}

pub(super) fn recordings(config: &Config, chat: &str) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    let mut sessions = legacy::recordings(&config.db, &config.profiles, chat)?;
    let native = owner(&config.profiles, chat).join("recordings");
    if native.try_exists()? {
        let root = Directory::open(&native, false)?;
        for entry in std::fs::read_dir(&root.path)? {
            let entry = entry?;
            let Some(session) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !session
                .strip_prefix("session_")
                .is_some_and(|v| v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                continue;
            }
            let dir = root.child(&session, false)?;
            let complete = regular_or_missing(&dir.path.join("complete"))?;
            sessions.push((dir.path, session, complete));
            ensure!(sessions.len() <= 4096, "Too many recording sessions");
        }
    }
    for (path, session, complete) in sessions {
        let dir = Directory::open(&path, false)?;
        for entry in std::fs::read_dir(&dir.path)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !name.ends_with(".webm")
                || name.chars().any(char::is_control)
                || !entry.file_type()?.is_file()
            {
                continue;
            }
            let file = dir.read(&name)?;
            let meta = file.metadata()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() != 1 {
                    continue;
                }
            }
            let time = meta.modified()?.duration_since(UNIX_EPOCH)?.as_secs_f64();
            result.push(
                json!({"name":name,"path":dir.path.join(&name),"bytes":meta.len(),
                "modified_at":time,"session_id":session,"complete":complete}),
            );
            ensure!(result.len() <= 8192, "Too many recordings");
        }
    }
    result.sort_by(|a, b| {
        b["modified_at"]
            .as_f64()
            .partial_cmp(&a["modified_at"].as_f64())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(result)
}
