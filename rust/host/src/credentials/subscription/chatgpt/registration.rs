//! Sign-out retains only client registrations. Selecting a registration never
//! transfers its tokens or ID-token hints to the desktop or to another profile.
use super::{
    super::{sealed, valid_login},
    CredentialStore, CHATGPT, INVALID,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Write},
    path::Path,
};
use tempfile::NamedTempFile;

const LIMIT: usize = 32;

fn uuid(id: &str) -> bool {
    id.len() == 45
        && id.starts_with("urn:uuid:")
        && id.as_bytes()[23] == b'4'
        && b"89ab".contains(&id.as_bytes()[28])
        && id.bytes().skip(9).enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit() && !b.is_ascii_uppercase(),
        })
}

/// One opaque host ID per local installation profile, even when registration
/// is cancelled. Never derive this ID from a username, email or hardware.
pub(super) fn host_id(dir: &Path) -> Result<String> {
    ensure!(
        dir.is_absolute() && dir.symlink_metadata()?.is_dir(),
        INVALID
    );
    let path = dir.join("chatgpt-host-id");
    if matches!(path.symlink_metadata(), Err(err) if err.kind() == ErrorKind::NotFound) {
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).ok().context(INVALID)?;
        bytes[6] = bytes[6] & 0x0f | 0x40;
        bytes[8] = bytes[8] & 0x3f | 0x80;
        let hex = format!("{:032x}", u128::from_be_bytes(bytes));
        let mut file = NamedTempFile::new_in(dir)?;
        write!(
            file,
            "urn:uuid:{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )?;
        file.as_file().sync_all()?;
        if let Err(error) = file.persist_noclobber(&path) {
            ensure!(error.error.kind() == ErrorKind::AlreadyExists, INVALID);
        }
    }
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() == 45, INVALID);
    let mut value = String::new();
    use std::io::Read;
    fs::File::open(path)?.take(46).read_to_string(&mut value)?;
    ensure!(uuid(&value), INVALID);
    Ok(value)
}

pub(super) fn client_id(id: &str) -> bool {
    (1..=256).contains(&id.len())
        && id != super::DYNAMIC
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

fn fingerprint(client: &str, subject: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"variant1.chatgpt.registration.v1\0");
    h.update(client.as_bytes());
    h.update([0]);
    h.update(subject.as_bytes());
    format!("{:x}", h.finalize())
}

pub(super) fn records(row: &Value) -> Option<&[Value]> {
    if row.is_null() || row.as_object().is_some_and(|map| map.is_empty()) {
        return Some(&[]);
    }
    let list = row["registrations"].as_array()?;
    if row["provider"] != CHATGPT || list.is_empty() || list.len() > LIMIT {
        return None;
    }
    let mut clients = HashSet::new();
    let mut ids = HashSet::new();
    for item in list {
        let client = item["client_id"].as_str()?;
        let subject = item["subject"].as_str()?;
        if item.as_object()?.len() != 4
            || !client_id(client)
            || !valid_login(subject)
            || !clients.insert(client)
            || !sealed(&item["proof"])
            || item["id"] != fingerprint(client, subject)[..16]
            || !ids.insert(item["id"].as_str()?)
        {
            return None;
        }
    }
    Some(list)
}

pub(super) fn saved(row: &Value) -> bool {
    row.as_object().is_some_and(|fields| fields.len() == 2)
        && records(row).is_some_and(|items| !items.is_empty())
}

pub(super) fn choices(row: &Value, active: bool) -> Value {
    records(row).unwrap_or_default().iter().map(|item| {
        json!({"id":item["id"], "active":active && row["registration_id"] == item["id"]})
    }).collect::<Vec<_>>().into()
}

fn verify(store: &CredentialStore, item: &Value) -> Result<()> {
    let digest = fingerprint(
        item["client_id"].as_str().context(INVALID)?,
        item["subject"].as_str().context(INVALID)?,
    );
    let proof = store.unseal(item["proof"].as_str().context(INVALID)?)?;
    ensure!(
        proof.as_slice() == format!("variant1.chatgpt.client.v1:{digest}").as_bytes(),
        INVALID
    );
    Ok(())
}

pub(super) fn verified_records(store: &CredentialStore, row: &Value) -> Vec<Value> {
    // A damaged entry must not strand an independently verified registration.
    let mut saved = Vec::new();
    for entry in row["registrations"]
        .as_array()
        .into_iter()
        .flatten()
        .take(LIMIT)
    {
        let candidate = json!({"provider":CHATGPT,"registrations":[entry]});
        if records(&candidate).is_some()
            && verify(store, entry).is_ok()
            && saved.iter().all(|prior: &Value| {
                prior["client_id"] != entry["client_id"] && prior["id"] != entry["id"]
            })
        {
            saved.push(entry.clone());
        }
    }
    saved
}

pub(super) fn select<'a>(
    store: &CredentialStore,
    items: &'a [Value],
    id: &str,
) -> Result<Option<&'a str>> {
    if id.is_empty() {
        ensure!(items.len() < LIMIT, INVALID);
        return Ok(None);
    }
    let item = items
        .iter()
        .find(|entry| entry["id"] == id)
        .context(INVALID)?;
    verify(store, item)?;
    Ok(Some(item["client_id"].as_str().context(INVALID)?))
}

pub(super) fn register(
    store: &CredentialStore,
    items: &mut Vec<Value>,
    id: &str,
    client: &str,
    subject: &str,
) -> Result<String> {
    ensure!(client_id(client) && valid_login(subject), INVALID);
    let digest = fingerprint(client, subject);
    if !id.is_empty() {
        ensure!(
            id == &digest[..16]
                && select(store, items, id)? == Some(client)
                && items
                    .iter()
                    .any(|item| item["id"] == id && item["subject"] == subject),
            INVALID
        );
    } else {
        ensure!(
            items.len() < LIMIT
                && items
                    .iter()
                    .all(|item| item["client_id"] != client && item["id"] != digest[..16]),
            INVALID
        );
        let proof = store.seal(&format!("variant1.chatgpt.client.v1:{digest}"))?;
        items.push(json!({"id":&digest[..16], "client_id":client, "subject":subject,"proof":proof.encoded()}));
    }
    Ok(digest[..16].to_owned())
}

pub(super) fn current(row: &Value) -> Option<&Value> {
    records(row)?
        .iter()
        .find(|item| item["id"] == row["registration_id"])
}
