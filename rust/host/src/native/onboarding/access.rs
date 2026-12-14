use super::{
    can_provision, directory, document, entry, file_exists, provision_locked, publish, stage,
    CredentialStore, Credentials, KEY,
};
use crate::native::{field, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeroize::Zeroizing;

const RECEIPT: &str = "private/credential-access";
const INVALID: &str = "Review credential access in the main window.";
const CHANGED: &str = "Credential storage changed. Refresh and review the selection again.";
const BLOCKED: &str = "Credential storage could not be verified. Restore the original key and check the profile permissions.";

#[derive(Clone, Copy, Default, PartialEq, Serialize)]
struct Scopes {
    models: bool,
    services: bool,
}

#[derive(Clone)]
pub(in crate::native) struct Access {
    root: PathBuf,
    current: Scopes,
    environment: bool,
    nonce: String,
    keys: Vec<Arc<CredentialStore>>,
}

struct Status {
    key: &'static str,
    saved: Scopes,
    review: bool,
    receipt: Option<Zeroizing<Vec<u8>>>,
    binding: String,
    revision: String,
}

fn private_file(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>> {
    if !file_exists(path)? {
        return Ok(None);
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.len() <= 4096, BLOCKED);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.uid() == unsafe { libc::getuid() }
                && meta.nlink() == 1
                && meta.mode() & 0o077 == 0,
            BLOCKED
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0, BLOCKED);
    }
    let mut contents = Zeroizing::new(Vec::with_capacity(4097));
    (&file).take(4097).read_to_end(&mut contents)?;
    ensure!(contents.len() as u64 == meta.len(), BLOCKED);
    Ok(Some(contents))
}

impl Access {
    pub(in crate::native) fn open(profile: &Path, credentials: &mut Credentials) -> Result<Self> {
        let mut access = Self {
            root: profile.canonicalize()?,
            current: Scopes {
                models: credentials.models.is_some(),
                services: credentials.services.is_some(),
            },
            environment: credentials.models.is_some() || credentials.services.is_some(),
            nonce: crate::secret()?,
            keys: Vec::new(),
        };
        if access.environment {
            for path in credentials.models.iter().chain(credentials.services.iter()) {
                access.keys.push(Arc::new(CredentialStore::select(path)?));
            }
        } else if access.has_selection().unwrap_or(false) {
            if let Ok((store, status)) = access.selection() {
                access.keys.push(Arc::new(store));
                access.current = status.saved;
                credentials.models = status.saved.models.then(|| access.root.join(KEY));
                credentials.services = status.saved.services.then(|| access.root.join(KEY));
            }
        }
        Ok(access)
    }

    fn selection(&self) -> Result<(CredentialStore, Status)> {
        let store = CredentialStore::select(&self.root.join(KEY))?;
        let status = self.status()?;
        ensure!(
            status.key == "usable" && status.saved != Scopes::default(),
            BLOCKED
        );
        Ok((store, status))
    }

    fn has_selection(&self) -> Result<bool> {
        directory(&self.root, false, false)?;
        let dir = self.root.join("private");
        if entry(&dir)?.is_none() {
            return Ok(false);
        }
        directory(&dir, false, true)?;
        Ok(private_file(&self.root.join(RECEIPT))?
            .is_some_and(|data| !data.starts_with(b"disabled:")))
    }

    fn status(&self) -> Result<Status> {
        directory(&self.root, false, false)?;
        let dir = self.root.join("private");
        if entry(&dir)?.is_some() {
            directory(&dir, false, true)?;
        }
        let receipt = private_file(&self.root.join(RECEIPT))?;
        let path = self.root.join(KEY);
        let issued = file_exists(&dir.join("secretstore.issued"))?;
        let mut binding = Sha256::new();
        binding.update(self.root.as_os_str().as_encoded_bytes());
        binding.update([0]);
        let store = if file_exists(&path)? {
            let material = private_file(&path)?.context(BLOCKED)?;
            #[cfg(windows)]
            ensure!(material.as_slice() == b"VARIANT-1 DPAPI v1\n", BLOCKED);
            binding.update(&*material);
            Some(CredentialStore::open(&path)?)
        } else {
            None
        };
        let binding = format!("{:x}", binding.finalize());
        let mut saved = Scopes::default();
        let mut review = false;
        if let Some(raw) = &receipt {
            if !raw.starts_with(b"disabled:") {
                let verified = store.as_ref().and_then(|store| {
                    store
                        .open_profile_access(std::str::from_utf8(raw).ok()?, &binding)
                        .ok()
                });
                if let Some((models, services)) = verified {
                    saved = Scopes { models, services };
                } else {
                    review = true;
                }
            }
        }
        let key = if review {
            "blocked"
        } else if store.is_some() {
            "usable"
        } else if issued || receipt.is_some() {
            "blocked"
        } else {
            "absent"
        };
        let mut hash = Sha256::new();
        hash.update(&self.nonce);
        hash.update(&binding);
        hash.update([issued as u8, receipt.is_some() as u8]);
        if let Some(data) = &receipt {
            hash.update(data.as_slice());
        }
        let revision = format!("{:x}", hash.finalize());
        Ok(Status {
            key,
            saved,
            review,
            receipt,
            binding,
            revision,
        })
    }

    fn review(&self, settings: &Value) -> Result<(Status, String)> {
        let status = self.status()?;
        let mut hash = Sha256::new();
        hash.update(&status.revision);
        serde_json::to_writer(&mut hash, settings)?;
        for name in ["messaging_credentials.json", "connector_auth.json"] {
            let path = self.root.join("config").join(name);
            if let Some(meta) = entry(&path)? {
                ensure!(meta.is_file(), BLOCKED);
                hash.update([1]);
                hash.update(meta.len().to_le_bytes());
                hash.update(
                    meta.modified()?
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_nanos()
                        .to_le_bytes(),
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    hash.update(meta.dev().to_le_bytes());
                    hash.update(meta.ino().to_le_bytes());
                }
            } else {
                hash.update([0]);
            }
        }
        Ok((status, format!("{:x}", hash.finalize())))
    }

    fn view(&self) -> Value {
        let source = if self.environment {
            "environment"
        } else {
            "profile"
        };
        let config = self.root.join("config");
        let projection = document::load(&config).and_then(|settings| {
            let (status, revision) = self.review(&settings)?;
            let may_create = !self.environment
                && status.key == "absent"
                && can_provision(&self.root, &settings).is_ok();
            Ok((status, revision, may_create))
        });
        let Ok((status, revision, may_create)) = projection else {
            return json!({"key_state":"blocked","source":source,"can_edit":false,"may_create":false,
                "may_use_existing":false,"current":self.current,"saved":Scopes::default(),
                "restart_required":false,"review_required":true,"revision":"0".repeat(64)});
        };
        let can_edit = !self.environment && (may_create || status.key == "usable" || status.review);
        json!({"key_state":status.key,"source":source,"can_edit":can_edit,
            "may_create":may_create,"may_use_existing":can_edit && status.key=="usable",
            "current":self.current,"saved":status.saved,"restart_required":!self.environment && status.saved!=self.current,
            "review_required":status.review || status.key=="blocked" || (status.key=="absent" && !self.environment && !may_create),
            "revision":revision})
    }

    fn save(&self, message: &Value, connected: impl Fn() -> bool) -> Result<()> {
        ensure!(
            !self.environment
                && message.as_object().is_some_and(|m| m.len() == 7)
                && message["approved"] == true,
            INVALID
        );
        let scopes = Scopes {
            models: message["models"].as_bool().context(INVALID)?,
            services: message["services"].as_bool().context(INVALID)?,
        };
        let mode = message["mode"].as_str().context(INVALID)?;
        ensure!(
            (scopes == Scopes::default()) == (mode == "disable"),
            INVALID
        );
        let config = self.root.join("config");
        let dir = self.root.join("private");
        document::inspect_then(
            &config,
            |settings| {
                let (before, revision) = self.review(settings)?;
                ensure!(
                    message["expected_revision"] == revision && connected(),
                    CHANGED
                );
                let (token, expected) = match mode {
                    "disable" if before.receipt.is_some() => {
                        (format!("disabled:{}", crate::secret()?), revision)
                    }
                    "create" | "use_existing" => {
                        if mode == "create" {
                            ensure!(before.key == "absent", CHANGED);
                            provision_locked(&self.root, settings)?;
                        } else {
                            ensure!(before.key == "usable", BLOCKED);
                        }
                        let (ready, updated) = self.review(settings)?;
                        ensure!(
                            ready.key == "usable"
                                && ready.receipt == before.receipt
                                && (mode == "create" || revision == updated),
                            CHANGED
                        );
                        let store = CredentialStore::open(&self.root.join(KEY))?;
                        let sealed = store.seal_profile_access(
                            &ready.binding,
                            scopes.models,
                            scopes.services,
                        )?;
                        ensure!(
                            store.open_profile_access(sealed.encoded(), &ready.binding)?
                                == (scopes.models, scopes.services),
                            BLOCKED
                        );
                        (sealed.encoded().to_owned(), updated)
                    }
                    _ => anyhow::bail!(INVALID),
                };
                let pending = stage(&dir, token.as_bytes(), true)?;
                Ok((pending, expected, before.receipt.is_some()))
            },
            |(pending, expected, replace)| {
                let target = self.root.join(RECEIPT);
                let settings = document::load(&config)?;
                if mode == "create" {
                    can_provision(&self.root, &settings)?;
                }
                ensure!(
                    self.review(&settings)?.1 == expected && connected(),
                    CHANGED
                );
                if replace {
                    pending.persist(&target)?;
                    #[cfg(unix)]
                    File::open(&dir)?.sync_all()?;
                } else {
                    ensure!(publish(&target, pending, true)?, CHANGED);
                }
                let after = self.status()?;
                ensure!(!after.review && after.saved == scopes, CHANGED);
                Ok(())
            },
        )
    }
}

impl Native {
    pub(in crate::native) async fn credential_access(
        &self,
        peer: &Peer,
        message: &Value,
    ) -> Result<()> {
        let request = field(message, "request_id");
        let get = message["type"] == "credentials:access:get";
        let reply_type = if get {
            "credentials:access"
        } else {
            "credentials:access:saved"
        };
        let invalid = request.is_empty()
            || request.len() > 200
            || request.chars().any(char::is_control)
            || message["request_id"] != request;
        let mut reply = json!({"type":reply_type,"request_id":if invalid {""} else {request},"ok":false,"error":INVALID});
        if peer.pinned.is_none() && !invalid {
            let access = self.access.clone();
            if get && message.as_object().is_some_and(|m| m.len() == 2) {
                let status = tokio::task::spawn_blocking(move || access.view()).await?;
                reply = json!({"type":reply_type,"request_id":request,"access":status});
            } else if !get {
                let proposal = message.clone();
                let socket = peer.out.clone();
                let result = tokio::task::spawn_blocking(move || {
                    access.save(&proposal, || !socket.is_closed())
                })
                .await?;
                match result {
                    Ok(()) => reply = json!({"type":reply_type,"request_id":request,"ok":true}),
                    Err(e) => {
                        reply["error"] = match e.to_string().as_str() {
                            INVALID => INVALID,
                            CHANGED => CHANGED,
                            _ => BLOCKED,
                        }
                        .into()
                    }
                }
            }
        }
        send(&peer.out, reply).await
    }
}
