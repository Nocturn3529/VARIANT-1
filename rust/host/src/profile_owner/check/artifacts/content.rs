use super::{history, present, Directory, SEMANTIC_KEY};
use crate::profile_owner::check::copy::Stamp;
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    path::PathBuf,
};

pub(in crate::profile_owner::check) struct Verified {
    root: PathBuf,
    index: Connection,
    objects: Vec<(String, Stamp)>,
    bytes: u64,
}

fn open(root: &Directory, digest: &str) -> Result<File> {
    ensure!(
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "invalid object digest"
    );
    root.child(&digest[..2], false)?
        .child(&digest[2..4], false)?
        .read(digest)
}

pub(super) fn verify(
    root: &Directory,
    index: Connection,
    migrated: &Connection,
) -> Result<Verified> {
    let mut objects = Vec::new();
    let mut bytes = 0u64;
    let mut statement = migrated.prepare("SELECT ref,sha256,bytes FROM artifact_object")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let reference = row.get_ref(0)?.as_str()?;
        let digest = row.get_ref(1)?.as_str()?;
        let expected: u64 = row.get(2)?;
        ensure!(
            reference.strip_prefix("artifact://sha256/") == Some(digest),
            "invalid object reference"
        );
        let file = open(root, digest)?;
        let stamp = Stamp::from_file(&file)?;
        ensure!(file.metadata()?.len() == expected, "object size mismatch");
        let mut hash = Sha256::new();
        let n = io::copy(&mut (&file).take(expected), &mut hash)?;
        ensure!(
            n == expected && format!("{:x}", hash.finalize()) == digest,
            "object hash mismatch"
        );
        ensure!(stamp == Stamp::from_file(&file)?, "object changed");
        bytes = bytes.checked_add(n).context("object byte total overflow")?;
        objects.push((digest.to_owned(), stamp));
    }
    Ok(Verified {
        root: root.path.clone(),
        index,
        objects,
        bytes,
    })
}

impl Verified {
    pub(in crate::profile_owner::check) fn recheck(&self) -> Result<()> {
        let root = Directory::open(&self.root, false)?;
        for (digest, stamp) in &self.objects {
            let file = open(&root, digest)?;
            ensure!(*stamp == Stamp::from_file(&file)?, "object changed");
        }
        Ok(())
    }
}

pub(in crate::profile_owner::check) fn summary(contents: Option<&Verified>) -> Value {
    match contents {
        Some(v) => json!({"status":"verified","objects":v.objects.len(),"bytes":v.bytes}),
        None => json!({"status":"no_index"}),
    }
}

pub(in crate::profile_owner::check) fn compare(
    before: Option<&Verified>,
    after: Option<&Verified>,
) -> Result<Value> {
    let Some(original) = before else {
        return Ok(json!({"status":"no_original_index"}));
    };
    let trial = after.context("missing artifact index")?;
    let mut retained = json!({});
    let mut added = json!({});
    for (name, table, keys) in [
        ("objects", "artifact_object", &["ref"][..]),
        ("grants", "artifact_grant", &["scope", "ref"]),
        ("semantic_grants", "artifact_semantic_grant", SEMANTIC_KEY),
        ("retired_scopes", "artifact_retired_scope", &["scope"]),
    ] {
        let exists = present(&trial.index, table)?;
        let kept = if present(&original.index, table)? {
            ensure!(exists, "missing original table");
            history::records(&original.index, &trial.index, table, keys)?
        } else {
            0
        };
        let extra = if exists {
            history::additions(&trial.index, table, kept)?
        } else {
            0
        };
        retained[name] = kept.into();
        added[name] = extra.into();
    }
    Ok(json!({"status":"retained","retained":retained,"added":added}))
}
