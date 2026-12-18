use super::super::context;
use super::{
    canonical_route, model_record, resolve, state, trimmed, SessionHead, SessionStore, Writer,
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use variant1_runtime::artifacts::files::{Directory, Stage};
use zeroize::Zeroizing;

const KEY: &str = ".model-selection.key";
const PURPOSE: &[u8] = b"variant1.session.checked-model.v1\0";
const UNAVAILABLE: &str = "model selection key unavailable";
const LIMIT: usize = 16 * 1024;
const STALE: &str = "session changed during model selection";

pub struct ModelSwitch {
    writer: Weak<Mutex<Writer>>,
    head: SessionHead,
    previous: Option<Value>,
    stamp: Option<StateStamp>,
}

impl ModelSwitch {
    pub fn head(&self) -> &SessionHead {
        &self.head
    }

    pub fn previous(&self) -> Option<&Value> {
        self.previous.as_ref()
    }
}

#[derive(PartialEq)]
struct StateStamp {
    version: i64,
    updated: u64,
    digest: [u8; 32],
    verified: bool,
}

fn stamp(db: &Connection, owner: &SessionHead, profile: &Path) -> Result<Option<StateStamp>> {
    let row = db
        .query_row(
            "SELECT version, updated_at, state_json, branch_id=?2 AND version>=1
            AND json_type(state_json)='object'
            AND NOT EXISTS (SELECT 1 FROM json_each(state_json)
              WHERE key IN ('model_route','_checked_model_v1','context_projection')
              GROUP BY key HAVING count(*)>1)
            AND NOT EXISTS (SELECT 1 FROM json_each(state_json,'$.model_route')
              GROUP BY key HAVING count(*)>1)
         FROM conversation_session_state WHERE runtime_chat_id=?1",
            params![owner.session_id, owner.branch_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, f64>(1)?.to_bits(),
                    Sha256::digest(row.get_ref(2)?.as_str()?.as_bytes()).into(),
                    row.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((version, updated, digest, valid)) = row else {
        return Ok(None);
    };
    ensure!(valid, "invalid model selection state");
    let verified = state::signed_model(db, owner)?
        .is_some_and(|(record, token)| verify(profile, owner, &record, &token).is_some());
    Ok(Some(StateStamp {
        version,
        updated,
        digest,
        verified,
    }))
}

fn key(profile: &Path, create: bool) -> Result<Zeroizing<[u8; 32]>> {
    let dir = Directory::open(&profile.join("data/conversations"), create)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        for path in dir.path.ancestors().take(3) {
            let meta = path.symlink_metadata()?;
            ensure!(
                meta.is_dir()
                    && meta.uid() == unsafe { libc::getuid() }
                    && meta.mode() & 0o022 == 0,
                UNAVAILABLE
            );
        }
    }
    let mut bytes = Zeroizing::new([0u8; 32]);
    if create
        && dir
            .path
            .join(KEY)
            .symlink_metadata()
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        getrandom::fill(bytes.as_mut()).map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
        let mut stage = Stage::new(&dir)?;
        stage.writer().write_all(bytes.as_ref())?;
        stage.publish(&dir, KEY.as_ref(), false)?;
    }
    let mut file = dir.read(KEY)?;
    let meta = file.metadata()?;
    ensure!(meta.len() == 32, UNAVAILABLE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.nlink() == 1
                && meta.uid() == unsafe { libc::getuid() }
                && meta.mode() & 0o077 == 0,
            UNAVAILABLE
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        ensure!(
            unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0
                && info.nNumberOfLinks == 1,
            UNAVAILABLE
        );
    }
    file.read_exact(bytes.as_mut())?;
    Ok(bytes)
}

fn mac(secret: &[u8], owner: &SessionHead, record: &Value, encoded: &str) -> Result<Hmac<Sha256>> {
    let mut tag = Hmac::<Sha256>::new_from_slice(secret)?;
    tag.update(PURPOSE);
    tag.update(&serde_json::to_vec(&(
        &owner.session_id,
        &owner.conversation_id,
        &owner.branch_id,
        record,
        encoded,
    ))?);
    Ok(tag)
}

fn valid(evidence: &Value) -> bool {
    evidence.as_object().is_some_and(|obj| obj.len() == 2)
        && evidence["provider_stamp"].as_str().is_some_and(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
        })
        && evidence["detail"].is_object()
}

pub(super) fn sign(
    profile: &Path,
    head: &SessionHead,
    record: &Value,
    evidence: &Value,
) -> Result<String> {
    ensure!(valid(evidence), "invalid model evidence");
    let bytes = serde_json::to_vec(evidence)?;
    ensure!(bytes.len() <= LIMIT, "model evidence too large");
    let encoded = URL_SAFE_NO_PAD.encode(bytes);
    let secret = key(profile, true).context(UNAVAILABLE)?;
    let tag = mac(secret.as_ref(), head, record, &encoded)?
        .finalize()
        .into_bytes();
    Ok(format!("{encoded}.{}", URL_SAFE_NO_PAD.encode(tag)))
}

fn verify(profile: &Path, head: &SessionHead, record: &Value, token: &str) -> Option<Value> {
    let (encoded, tag) = token.split_once('.')?;
    if encoded.len() > (LIMIT * 4).div_ceil(3) || tag.len() != 43 {
        return None;
    }
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let secret = key(profile, false).ok()?;
    mac(secret.as_ref(), head, record, encoded)
        .ok()?
        .verify_slice(&tag)
        .ok()?;
    let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
    let evidence = serde_json::from_slice(&bytes).ok()?;
    valid(&evidence).then_some(evidence)
}

fn normalized(route: &Value) -> bool {
    canonical_route(route).is_ok_and(|value| value == *route)
        && ["provider", "model"].iter().all(|&k| {
            route[k]
                .as_str()
                .is_some_and(|s| !s.is_empty() && !s.chars().any(char::is_control))
        })
        && route["reasoning_effort"].as_str().is_none_or(|s| {
            route.get("reasoning_enabled").is_none() && !s.chars().any(char::is_control)
        })
}

fn checked_record(sid: &str, route: &Value, evidence: Option<&Value>) -> Result<Value> {
    ensure!(
        trimmed(sid) == sid
            && normalized(route)
            && (evidence.is_none() || route["mode"] == "cloud"),
        "invalid checked model route"
    );
    model_record(route)
}

impl SessionStore {
    pub fn begin_model_switch(&self, sid: &str) -> Result<ModelSwitch> {
        ensure!(trimmed(sid) == sid, "invalid session");
        let mut writer = self.lock()?;
        let tx = writer.db.transaction()?;
        let head = resolve(&tx, sid)?;
        ensure!(
            !self.gateway_owned(&tx, &head)?,
            "gateway settings are pinned"
        );
        let stamp = stamp(&tx, &head, &self.profile)?;
        let previous = state::field(&tx, &head, "model_route")?
            .as_ref()
            .map(canonical_route)
            .transpose()?;
        tx.commit()?;
        Ok(ModelSwitch {
            writer: Arc::downgrade(&self.writer),
            head,
            previous,
            stamp,
        })
    }

    pub fn model_switch_current(&self, switch: &ModelSwitch) -> Result<bool> {
        if !Weak::ptr_eq(&switch.writer, &Arc::downgrade(&self.writer)) {
            return Ok(false);
        }
        let mut writer = self.lock()?;
        let tx = writer.db.transaction()?;
        let head = match resolve(&tx, &switch.head.session_id) {
            Ok(head) => head,
            Err(error) if error.is::<rusqlite::Error>() => return Err(error),
            Err(_) => return Ok(false),
        };
        let current = head == switch.head
            && !self.gateway_owned(&tx, &head)?
            && stamp(&tx, &head, &self.profile)? == switch.stamp;
        tx.commit()?;
        Ok(current)
    }

    pub fn commit_model_switch(
        &self,
        switch: &ModelSwitch,
        route: &Value,
        evidence: Option<&Value>,
        projection: Option<(&[Value], &Value, u64)>,
    ) -> Result<()> {
        let record = checked_record(&switch.head.session_id, route, evidence)?;
        self.commit_selection(switch, record, evidence, projection)
    }

    pub fn commit_local_attachment(&self, switch: &ModelSwitch, route: &Value) -> Result<()> {
        ensure!(
            route["mode"] == "local"
                && route["provider"] == "local"
                && route.as_object().is_some_and(|v| v.len() == 3),
            STALE
        );
        let mut record = checked_record(&switch.head.session_id, route, None)?;
        record["_local_attachment_v1"] = true.into();
        self.commit_selection(switch, record, None, None)
    }

    pub fn delegable_model_route(&self, sid: &str) -> Result<Option<Value>> {
        let writer = self.lock()?;
        let head = resolve(&writer.db, sid)?;
        state::field(&writer.db, &head, "model_route")?
            .filter(|v| v.get("_local_attachment_v1").is_none())
            .as_ref()
            .map(canonical_route)
            .transpose()
    }

    pub fn requires_local_attachment(&self, sid: &str) -> Result<bool> {
        let writer = self.lock()?;
        let head = resolve(&writer.db, sid)?;
        Ok(state::field(&writer.db, &head, "model_route")?
            .is_some_and(|v| v.get("_local_attachment_v1").is_some()))
    }

    fn commit_selection(
        &self,
        switch: &ModelSwitch,
        record: Value,
        evidence: Option<&Value>,
        projection: Option<(&[Value], &Value, u64)>,
    ) -> Result<()> {
        ensure!(
            Weak::ptr_eq(&switch.writer, &Arc::downgrade(&self.writer)),
            STALE
        );
        let sid = &switch.head.session_id;
        self.mutate(sid, |tx, owner| {
            ensure!(
                owner == &switch.head && stamp(tx, owner, &self.profile)? == switch.stamp,
                STALE
            );
            let expected = if let Some((messages, cursor, limit)) = projection {
                let projected = context::text_projection(tx, owner, messages, cursor, limit)?
                    .context("invalid model selection projection")?;
                state::set(tx, owner, context::FIELD, &projected)?;
                Some(projected)
            } else {
                state::field(tx, owner, context::FIELD)?
            };
            self.write_model(tx, owner, &record, evidence)?;
            ensure!(
                state::field(tx, owner, context::FIELD)? == expected && resolve(tx, sid)? == *owner,
                STALE
            );
            Ok(())
        })
    }

    pub fn set_model_route_checked(
        &self,
        sid: &str,
        route: &Value,
        evidence: Option<&Value>,
    ) -> Result<()> {
        self.save_model(sid, &checked_record(sid, route, evidence)?, evidence)
    }

    pub fn retain_checked_models(&self, provider: &str, models: &[Value]) -> Result<()> {
        ensure!(
            !provider.is_empty() && models.len() <= 500,
            "invalid checked list"
        );
        let names = models
            .iter()
            .map(|row| row["id"].as_str().context("invalid model"))
            .collect::<Result<Vec<_>>>()?;
        let writer = self.lock()?;
        writer.db.execute(
            "UPDATE conversation_session_state AS s
                SET state_json=json_remove(state_json,'$._checked_model_v1'),
                    version=version+1,updated_at=?3
              WHERE json_valid(state_json)
                AND json_type(state_json,'$._checked_model_v1')='text'
                AND json_extract(state_json,'$.model_route.mode')='cloud'
                AND json_extract(state_json,'$.model_route.provider')=?1
                AND json_extract(state_json,'$.model_route.model') NOT IN (SELECT value FROM json_each(?2))
                AND EXISTS (SELECT 1 FROM conversation_branch b JOIN conversation c ON c.conversation_id=b.conversation_id
                     WHERE b.runtime_chat_id=s.runtime_chat_id AND b.branch_id=s.branch_id
                     AND b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL)",
            rusqlite::params![provider,serde_json::to_string(&names)?,super::now()?])?;
        Ok(())
    }

    pub fn model_receipt(&self, sid: &str, route: &Value) -> Result<Option<Value>> {
        if trimmed(sid) != sid || route["mode"] != "cloud" || !normalized(route) {
            return Ok(None);
        }
        let writer = self.lock()?;
        let head = resolve(&writer.db, sid)?;
        let Some((record, token)) = state::signed_model(&writer.db, &head)? else {
            return Ok(None);
        };
        let mut expected = route.clone();
        if expected.get("reasoning_effort").is_none() {
            expected["reasoning_effort"] = "".into();
        }
        if !record["updated_at"]
            .as_f64()
            .is_some_and(|stamp| stamp.is_finite() && stamp > 0.0)
        {
            return Ok(None);
        }
        expected["updated_at"] = record["updated_at"].clone();
        if expected != record || self.gateway_owned(&writer.db, &head)? {
            return Ok(None);
        }
        Ok(verify(&self.profile, &head, &record, &token))
    }
}
