mod database;
#[cfg(test)]
mod tests;

use crate::artifacts::{
    canonical,
    files::{regular_or_missing, Directory},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OptionalExtension, Row};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const INVALID: &str = "Cannot verify the previous browser profile and its owning chat.";
const AMBIGUOUS: &str = "Multiple browser profiles match this selection. Resolve the previous browser sessions before reconnecting.";
const SNAPSHOT: &str = ".variant1-profile-snapshot.json";
const MAX_ROWS: usize = 4096;
const QUERY: &str =
    "SELECT p.profile_id,p.user_data_dir,p.scope_json,p.scope_key,s.session_id,s.state,
        s.scope_json,s.metadata_json,p.name,p.metadata_json,
        p.kind='managed' AND p.state='active' AND p.persistent=1 AND p.revision>0
        AND s.kind='managed' AND s.generation>0 AND s.revision>0
     FROM browser_profile p LEFT JOIN browser_session s ON s.profile_id=p.profile_id";

pub(super) fn optional<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        result => result.map(Some),
    }
}

fn check_chat(chat: &str) -> Result<()> {
    ensure!(
        !chat.is_empty() && chat == chat.trim() && chat != "@default" && !chat.contains('\0'),
        INVALID
    );
    Ok(())
}

pub(super) fn valid_id(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix)
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f')))
}

fn checked_scope(raw: &str, chat: &str) -> Result<Value> {
    let input: Value = parse(raw)?;
    let clean = crate::execution_store::normalize_scope(&input)?;
    ensure!(
        clean["chat_id"] == chat
            && input
                .as_object()
                .is_some_and(|obj| obj.iter().all(|(k, v)| clean.get(k) == Some(v))),
        INVALID
    );
    Ok(clean)
}

pub(super) fn permits(pins: &Value, current: &Value) -> bool {
    pins.as_object().is_some_and(|object| {
        object
            .iter()
            .all(|(k, v)| v == "" || v == 0 || current.get(k) == Some(v))
    })
}

fn merge(pins: &mut Value, next: &Value) -> Result<()> {
    for (key, value) in next.as_object().context(INVALID)? {
        if value == "" || value == 0 {
            continue;
        }
        ensure!(pins.get(key).is_none_or(|v| v == value), INVALID);
        pins[key] = value.clone();
    }
    Ok(())
}

#[derive(Deserialize)]
struct Owner {
    browser_id: String,
    profile_id: String,
}

impl Owner {
    fn matches(&self, selection: &Value) -> bool {
        !self.browser_id.is_empty()
            && !self.profile_id.is_empty()
            && selection["browser_id"] == self.browser_id
            && selection["profile_id"] == self.profile_id
    }
}

#[derive(Deserialize)]
struct Profile {
    personal_source: Option<Owner>,
}

#[derive(Deserialize)]
struct Metadata {
    owner_kind: Option<String>,
    owner_id: Option<String>,
    selection_key: Option<String>,
    browser_settings: Option<Value>,
}

fn text<'a>(row: &'a Row<'_>, index: usize) -> Result<&'a str> {
    let raw = row.get_ref(index)?.as_str().ok().context(INVALID)?;
    ensure!(raw.len() <= 64 * 1024, INVALID);
    Ok(raw)
}

fn parse<'a, T: Deserialize<'a>>(raw: &'a str) -> Result<T> {
    serde_json::from_str(raw).ok().context(INVALID)
}

struct Session<'a> {
    pins: Value,
    profile: &'a str,
    session: &'a str,
    stored: &'a str,
    meta: Metadata,
}

impl<'a> Session<'a> {
    fn read(row: &'a Row<'_>, chat: &str) -> Result<Self> {
        ensure!(row.get::<_, bool>(10)?, INVALID);
        let profile = text(row, 0)?;
        let session = text(row, 4)?;
        ensure!(
            valid_id(profile, "profile_") && valid_id(session, "browser_"),
            INVALID
        );
        let profile_scope = checked_scope(text(row, 2)?, chat)?;
        let session_scope = checked_scope(text(row, 6)?, chat)?;
        let key = checked_scope(text(row, 3)?, chat)?;
        ensure!(
            permits(&profile_scope, &session_scope) && permits(&key, &profile_scope),
            INVALID
        );
        for field in [
            "chat_id",
            "conversation_id",
            "branch_id",
            "workspace_id",
            "goal_id",
            "goal_run_id",
            "step_id",
            "worktree_id",
        ] {
            ensure!(profile_scope[field] == key[field], INVALID);
        }
        let meta: Metadata = parse(text(row, 7)?)?;
        ensure!(
            meta.owner_kind.as_deref().is_none_or(|id| id == "chat")
                && meta.owner_id.as_deref().is_none_or(|id| id == chat),
            INVALID
        );
        let state = text(row, 5)?;
        ensure!(
            matches!(
                state,
                "opening" | "active" | "closed" | "recovering" | "unavailable" | "orphaned"
            ),
            INVALID
        );
        Ok(Self {
            pins: session_scope,
            profile,
            session,
            stored: text(row, 1)?,
            meta,
        })
    }

    fn directory(&self, profiles: &Path) -> Result<Directory> {
        ensure!(profiles.is_absolute(), INVALID);
        let parent = Directory::open(profiles, false)?;
        #[cfg(windows)]
        let normalized = self.stored.replace('/', "\\");
        #[cfg(windows)]
        let stored = OsStr::new(&normalized);
        #[cfg(not(windows))]
        let stored = OsStr::new(self.stored);
        ensure!(
            parent.path.join(self.profile).as_os_str() == stored,
            INVALID
        );
        parent.child(self.profile, false)
    }
}

fn adopted(db: &Connection, chat: &str, selection: &Value) -> Result<Option<String>> {
    if selection != &json!({"mode":"managed"}) || !database::table(db, "browser_preference")? {
        return Ok(None);
    }
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT selection_json,json_extract(state_json,'$.adopted_profile_id')
         FROM browser_preference WHERE owner_id=?
         AND json_type(state_json,'$.adopted_profile_id')='text'
         AND length(selection_json)<=65536",
            [chat],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((prior, id)) = row else {
        return Ok(None);
    };
    if parse::<Value>(&prior)? != *selection {
        return Ok(None);
    }
    ensure!(valid_id(&id, "profile_"), INVALID);
    Ok(Some(id))
}

fn snapshot(dir: &Directory, selection: &Value) -> Result<()> {
    let marker = dir.read(SNAPSHOT)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(marker.metadata()?.nlink() == 1, INVALID);
    }
    let mut bytes = Vec::new();
    marker.take(4097).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 4096, INVALID);
    let proof: Owner = serde_json::from_slice(&bytes).ok().context(INVALID)?;
    ensure!(proof.matches(selection), INVALID);
    dir.child("Default", false)?;
    Ok(())
}

fn confirmed(dir: &Directory, selection: &Value, profile: &Profile) -> Result<bool> {
    if selection["mode"] == "personal" {
        ensure!(
            profile
                .personal_source
                .as_ref()
                .is_some_and(|p| p.matches(selection)),
            INVALID
        );
        snapshot(dir, selection)?;
    } else {
        ensure!(
            profile.personal_source.is_none() && !regular_or_missing(&dir.path.join(SNAPSHOT))?,
            INVALID
        );
    }
    if selection["mode"] == "cloud" {
        return super::cloud::pending(
            &dir.path,
            selection["cloud_provider"].as_str().context(INVALID)?,
        );
    }
    ensure!(
        !regular_or_missing(&dir.path.join("cloud-lease.json"))?,
        INVALID
    );
    if selection["mode"] == "managed" {
        optional(dir.child("Default", false))?;
    }
    regular_or_missing(&dir.path.join("Local State"))?;
    Ok(true)
}

fn selection_key(selection: &Value) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(canonical(selection.clone())?)
    ))
}

pub(super) fn copies(db: &Path, profiles: &Path, chat: &str, scope: &Value) -> Result<Vec<Value>> {
    check_chat(chat)?;
    ensure!(scope["chat_id"] == chat, INVALID);
    let candidates = database::inspect(db, |db| {
        let mut query = db.prepare(&format!(
            "{QUERY}
             WHERE json_extract(s.scope_json,'$.chat_id')=?1
             AND json_extract(s.metadata_json,'$.browser_settings.mode')='personal'
             ORDER BY s.session_id LIMIT {}",
            MAX_ROWS + 1
        ))?;
        let mut rows = query.query([chat])?;
        let mut candidates = Vec::new();
        let mut count = 0;
        while let Some(row) = rows.next()? {
            count += 1;
            ensure!(count <= MAX_ROWS, INVALID);
            let owner = Session::read(row, chat)?;
            let selection = owner.meta.browser_settings.context(INVALID)?;
            ensure!(selection["mode"] == "personal", INVALID);
            if super::settings::normalize(&selection).is_ok() && !candidates.contains(&selection) {
                ensure!(candidates.len() < 32, INVALID);
                candidates.push(selection);
            }
        }
        Ok(candidates)
    })?;
    Ok(candidates
        .into_iter()
        .filter(|selection| {
            bound_profile(db, profiles, chat, selection)
                .is_ok_and(|v| v.is_some_and(|(_, pins)| permits(&pins, scope)))
        })
        .collect())
}

pub(super) fn profile(
    db: &Path,
    profiles: &Path,
    chat: &str,
    selection: &Value,
) -> Result<Option<PathBuf>> {
    Ok(bound_profile(db, profiles, chat, selection)?.map(|(path, _)| path))
}

pub(super) fn bound_profile(
    db: &Path,
    profiles: &Path,
    chat: &str,
    selection: &Value,
) -> Result<Option<(PathBuf, Value)>> {
    check_chat(chat)?;
    if !matches!(
        selection["mode"].as_str(),
        Some("managed" | "personal" | "cloud")
    ) {
        return Ok(None);
    }
    let key = selection_key(selection)?;
    let expected = format!("selected-{}", &key[..16]);
    let provider = selection["cloud_provider"].as_str();
    let project = selection["project_id"].as_str().unwrap_or_default();
    database::inspect(db, |db| {
        let pin = adopted(db, chat, selection)?;
        let mut query = db.prepare(&format!(
            "{QUERY}
            WHERE (json_extract(p.scope_json,'$.chat_id')=?1 OR json_extract(s.scope_json,'$.chat_id')=?1)
            AND (p.name=?2 OR p.profile_id=?3 OR json_extract(s.metadata_json,'$.selection_key')=?4
                OR (json_extract(s.metadata_json,'$.browser_settings.mode')='cloud'
                AND json_extract(s.metadata_json,'$.browser_settings.cloud_provider')=?5
                AND COALESCE(json_extract(s.metadata_json,'$.browser_settings.project_id'),'')=?6))
            LIMIT {}",
            MAX_ROWS+1
        ))?;
        let mut rows = query.query(rusqlite::params![
            chat, expected, pin, key, provider, project
        ])?;
        let mut chosen = None;
        let mut constraints = json!({});
        let mut count = 0;
        let mut pinned = false;
        while let Some(row) = rows.next()? {
            count += 1;
            ensure!(count <= MAX_ROWS, INVALID);
            let owner = Session::read(row, chat)?;
            let explicit = pin.as_deref() == Some(owner.profile);
            pinned |= explicit;
            let exact = match &owner.meta.browser_settings {
                None => {
                    ensure!(explicit && owner.meta.selection_key.is_none(), INVALID);
                    true
                }
                Some(settings) => {
                    let prior = selection_key(settings)?;
                    ensure!(
                        owner.meta.selection_key.as_deref() == Some(prior.as_str())
                            && text(row, 8)? == format!("selected-{}", &prior[..16]),
                        INVALID
                    );
                    ensure!(
                        settings == selection
                            || (selection["mode"] == "cloud"
                                && settings["mode"] == "cloud"
                                && settings["cloud_provider"] == selection["cloud_provider"]
                                && settings["project_id"] == selection["project_id"]),
                        INVALID
                    );
                    settings == selection
                }
            };
            let dir = owner.directory(profiles)?;
            let metadata: Profile = parse(text(row, 9)?)?;
            if confirmed(&dir, selection, &metadata)? {
                ensure!(
                    exact && chosen.as_ref().is_none_or(|path| path == &dir.path),
                    AMBIGUOUS
                );
                merge(&mut constraints, &owner.pins)?;
                chosen = Some(dir.path);
            }
        }
        ensure!(pin.is_none() || pinned, INVALID);
        Ok(chosen.map(|path| (path, constraints)))
    })
}

pub(super) fn recordings(
    db: &Path,
    profiles: &Path,
    chat: &str,
) -> Result<Vec<(PathBuf, String, bool)>> {
    check_chat(chat)?;
    database::inspect(db, |db| {
        let mut query = db.prepare(&format!(
            "{QUERY}
            WHERE s.kind='managed' AND json_extract(s.scope_json,'$.chat_id')=?1
            ORDER BY s.session_id LIMIT {}",
            MAX_ROWS + 1
        ))?;
        let mut rows = query.query([chat])?;
        let mut result = Vec::new();
        let mut count = 0;
        while let Some(row) = rows.next()? {
            count += 1;
            ensure!(count <= MAX_ROWS, INVALID);
            let owner = Session::read(row, chat)?;
            if !owner
                .meta
                .browser_settings
                .as_ref()
                .is_none_or(|s| matches!(s["mode"].as_str(), Some("personal" | "managed")))
            {
                continue;
            }
            let directory = owner
                .directory(profiles)
                .and_then(|p| p.child("recordings", false))
                .and_then(|p| p.child(owner.session, false));
            if let Some(dir) = optional(directory)? {
                result.push((dir.path, owner.session.to_owned(), true));
            }
        }
        Ok(result)
    })
}
