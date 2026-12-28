pub(crate) mod chatgpt;
pub use chatgpt::{update_chatgpt_listing, Authorization, PlanRequired, Revocation};
// Historic device flows are only retained for offline compatibility fixtures.
#[cfg(test)]
mod codex;
#[cfg(test)]
mod console;
pub mod google;
#[cfg(test)]
mod minimax;
mod opencode;
mod workspace;
mod xai;

use super::{CredentialError, CredentialStore, SealedToken};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const INVALID: &str = "Subscription credentials are unavailable.";
const SOURCE: &str = "user_code_pkce";
const DEVICE: &str = "device_code";
const LEGACY_CODEX_CLIENT: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const LEGACY_MINIMAX_CLIENT: &str = "78257093-7e40-4613-99e0-527b14b39113";
const LEGACY_MINIMAX_SCOPE: &str = "group_id profile model.completion";
const CODEX: &str = "openai-codex";
pub const CHATGPT: &str = "chatgpt";
pub const WORKSPACE: &str = "opencode-go-workspace";
pub const WORKSPACE_BASE: &str = "https://opencode.ai/inference/go";
pub(crate) const WORKSPACE_LIST: &str = "https://opencode.ai/console/api/v1/models";

pub(crate) fn workspace_listing(data: &[u8]) -> Option<Vec<Value>> {
    workspace::parse(data).ok()
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

pub fn chat_scoped(provider: &str) -> bool {
    [WORKSPACE, google::PROVIDER, CHATGPT]
        .iter()
        .any(|id| id.eq_ignore_ascii_case(provider.trim()))
}

pub fn supported(provider: &str) -> bool {
    matches!(
        provider,
        "minimax-oauth" | "minimax-oauth-cn" | CODEX | WORKSPACE | google::PROVIDER | CHATGPT
    )
}

/// Retain these credential formats so owners can remove a previous connection.
/// Their client identifiers do not register VARIANT-1 with the issuer.
pub fn legacy_only(provider: &str) -> bool {
    matches!(
        provider,
        CODEX | WORKSPACE | "minimax-oauth" | "minimax-oauth-cn" | "xai" | google::PROVIDER
    )
}

pub fn manages(provider: &str) -> bool {
    supported(provider) || provider == "xai"
}

pub fn available(cloud: &Value, provider: &str) -> bool {
    supported(provider)
        || (provider == "xai" && xai::choice(cloud) == Some(xai::Choice::Subscription))
}

pub fn permits_key(cloud: &Value, provider: &str) -> bool {
    if provider == "xai" {
        return xai::choice(cloud) == Some(xai::Choice::Key);
    }
    let row = &cloud["oauth"][provider];
    !supported(provider)
        && (cloud["oauth"].is_null() || cloud["oauth"].is_object())
        && (row.is_null() || row.as_object().is_some_and(|r| r.is_empty()))
}

pub fn permitted(cloud: &Value, provider: &str) -> bool {
    available(cloud, provider) && allowed_options(cloud, provider)
}

pub const XAI_PER_CHAT: &str = "api_key_per_chat";

pub fn xai_has_record(cloud: &Value) -> bool {
    let record = &cloud["oauth"]["xai"];
    !record.is_null() && !record.as_object().is_some_and(|row| row.is_empty())
}

pub fn xai_key_setup(cloud: &Value, provider: &str) -> bool {
    let policy = &cloud["xai_credential_policy"];
    provider == "xai"
        && (matches!(
            policy.as_str(),
            Some("subscription_first" | "subscription_only" | "try_both")
        ) || (policy.is_null() || policy == "") && cloud["oauth"].get(provider).is_some())
        && !xai_has_record(cloud)
        && allowed_options(cloud, provider)
}

pub fn xai_restricted(cloud: &Value, provider: &str) -> bool {
    provider.trim().eq_ignore_ascii_case("xai")
        && (cloud["xai_credential_policy"] == XAI_PER_CHAT || !permits_key(cloud, "xai"))
}

pub fn xai_disconnect_policy(cloud: &Value) -> Option<&'static str> {
    let policy = match &cloud["xai_credential_policy"] {
        Value::Null => "subscription_first",
        Value::String(name) => match name.as_str() {
            "" | "subscription_first" => "subscription_first",
            "subscription_only" => "subscription_only",
            "try_both" => "try_both",
            "api_key_only" => "api_key_only",
            _ => return None,
        },
        _ => return None,
    };
    (allowed_options(cloud, "xai")
        && revision(cloud, "xai").is_some()
        && owned("xai", &cloud["oauth"]["xai"]))
    .then_some(policy)
}

fn allowed_options(cloud: &Value, provider: &str) -> bool {
    if !(cloud["oauth"].is_object() || cloud["oauth"].is_null())
        || (provider != "xai"
            && ["keys", "credential_pools"]
                .iter()
                .any(|key| cloud[key].get(provider).is_some()))
        || ["keys", "credential_pools"]
            .iter()
            .any(|&k| !cloud[k].is_null() && !cloud[k].is_object())
        || !(cloud["provider_options"].is_null() || cloud["provider_options"].is_object())
    {
        return false;
    }
    if let Some(options) = cloud["provider_options"].get(provider) {
        let Some(map) = options.as_object() else {
            return false;
        };
        if !map.iter().all(|(name, value)| match name.as_str() {
            "enabled" => value == true,
            "base_url" if provider == "xai" => matches!(
                value.as_str(),
                Some("https://api.x.ai/v1" | "https://api.x.ai/v1/")
            ),
            "synthetic_auth" if provider == "xai" => value == false,
            "profile" if provider == "xai" => value.as_object().is_some_and(|r| r.is_empty()),
            "discover_models" => value.is_boolean(),
            "models" => value.is_array(),
            "context_windows" => value.is_object(),
            "context_window" | "context_window_tokens" => value.is_number() || value.is_string(),
            _ => false,
        }) {
            return false;
        }
    }
    true
}

pub fn revision(cloud: &Value, id: &str) -> Option<u64> {
    if !cloud["credential_revisions"].is_null() && !cloud["credential_revisions"].is_object() {
        return None;
    }
    cloud["credential_revisions"]
        .get(id)
        .map_or(Some(0), Value::as_u64)
        .filter(|n| *n < 9_007_199_254_740_991)
}

pub fn editable(cloud: &Value, id: &str) -> bool {
    let saved = &cloud["oauth"][id];
    permitted(cloud, id)
        && revision(cloud, id).is_some()
        && (saved.is_null()
            || saved.as_object().is_some_and(|row| row.is_empty())
            || (id == CHATGPT && chatgpt::inactive(saved))
            || removable(id, saved))
}

pub(crate) fn account_id<'a>(
    provider: &str,
    record: &'a Value,
) -> Result<Option<&'a str>, CredentialError> {
    if provider != CODEX {
        return Ok(None);
    }
    let id = match record.get("account_id") {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value.as_str().ok_or(CredentialError::InvalidSettings)?,
    };
    if id.len() > 256
        || !id
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"_-.:@".contains(&v))
    {
        return Err(CredentialError::InvalidSettings);
    }
    Ok((!id.is_empty()).then_some(id))
}

/// Removal of a damaged local record does not imply authorization to use it.
pub fn removable(provider: &str, record: &Value) -> bool {
    if provider == CHATGPT {
        chatgpt::recoverable(record)
    } else {
        owned(provider, record)
    }
}

pub fn owned(provider: &str, record: &Value) -> bool {
    let accepted = match provider {
        CHATGPT => chatgpt::owned(record),
        google::PROVIDER => google::owned(record),
        WORKSPACE => opencode::owned(record),
        "xai" => xai::owned(record),
        CODEX => {
            record["client_id"] == LEGACY_CODEX_CLIENT
                && record["auth_flow"] == DEVICE
                && record.get("scope").is_none_or(|v| {
                    v.as_str().is_some_and(|text| {
                        text.len() <= 1024
                            && text.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
                    })
                })
                && account_id(provider, record).is_ok()
        }
        "minimax-oauth" | "minimax-oauth-cn" => {
            record["client_id"] == LEGACY_MINIMAX_CLIENT
                && record["scope"] == LEGACY_MINIMAX_SCOPE
                && record["auth_flow"] == SOURCE
        }
        _ => false,
    };
    accepted
        && record["token_type"] == "Bearer"
        && record["managed_external"] == false
        && record.get("provider").is_none_or(|value| value == provider)
}

fn sealed(value: &Value) -> bool {
    let prefix = if cfg!(windows) { "dpapi:" } else { "fernet:" };
    value.as_str().is_some_and(|v| {
        v.len() <= 524_288 && v.strip_prefix(prefix).is_some_and(|s| !s.is_empty())
    })
}

fn usable(record: &Value, at: u64) -> bool {
    sealed(&record["access_token"]) && record["expires_at"].as_u64().is_some_and(|v| v > at)
}

fn valid_login(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn login_id(provider: &str, record: &Value) -> Option<String> {
    if !owned(provider, record) {
        return None;
    }
    if let Some(value) = record.get("native_login") {
        let text = value.as_str()?;
        return valid_login(text).then(|| text.to_owned());
    }
    let old = [&record["refresh_token"], &record["access_token"]]
        .into_iter()
        .find(|v| sealed(v))?;
    let mut digest = Sha256::new();
    digest.update(b"variant1.subscription.login.v1\0");
    digest.update(provider.as_bytes());
    digest.update([0]);
    digest.update(old.as_str()?.as_bytes());
    Some(format!("{:x}", digest.finalize()))
}

pub fn principal(provider: &str, record: &Value) -> Option<String> {
    let login = login_id(provider, record)?;
    let (domain, id) = match provider {
        google::PROVIDER => return google::principal(&login, record),
        CHATGPT => return chatgpt::principal(&login, record),
        WORKSPACE => return opencode::principal(&login, record),
        "xai" => ("variant1.xai.session.v1\0", record["account_id"].as_str()),
        CODEX => (
            "variant1.codex.session.v1\0",
            account_id(provider, record).ok()?,
        ),
        _ => return Some(login),
    };
    let mut digest = Sha256::new();
    digest.update(domain.as_bytes());
    digest.update(login.as_bytes());
    digest.update([0]);
    digest.update(id.unwrap_or_default().as_bytes());
    Some(format!("{:x}", digest.finalize()))
}

pub fn active(provider: &str, record: &Value, at: u64) -> bool {
    principal(provider, record).is_some()
        && (usable(record, at) || sealed(&record["refresh_token"]))
}

/// Account rows can be edited outside the host. Verify the saved client,
/// token binding and returned model list before reporting a live plan.
pub fn verified_chatgpt(store: &CredentialStore, row: &Value) -> bool {
    chatgpt::verify(store, row).is_ok()
}

pub fn status(provider: &str, record: &Value, at: u64) -> Value {
    let managed = removable(provider, record);
    let (flow, scope, transport, adapter) = match provider {
        CHATGPT => ("pkce", chatgpt::DIRECT, "responses", "chatgpt.responses"),
        CODEX => (DEVICE, "", "responses", "openai_codex.responses"),
        google::PROVIDER => (
            google::FLOW,
            "",
            "cloud_code_assist",
            "google_ai.generate_content",
        ),
        WORKSPACE => (DEVICE, "", "multi", "opencode.console"),
        "xai" => ("pkce", "", "responses", "xai.responses"),
        _ => (
            SOURCE,
            LEGACY_MINIMAX_SCOPE,
            "anthropic",
            "anthropic.messages",
        ),
    };
    let account = if matches!(provider, WORKSPACE | google::PROVIDER | CHATGPT) {
        managed
    } else if provider == "xai" {
        record["account_id"].as_str().is_some_and(|s| !s.is_empty())
    } else {
        account_id(provider, record).is_ok_and(|v| v.is_some())
    };
    let available =
        managed && owned(provider, record) && usable(record, at) && !legacy_only(provider);
    let connected = active(provider, record, at) && !legacy_only(provider);
    let expiry = if managed {
        record["expires_at"].as_u64().unwrap_or_default()
    } else {
        0
    };
    let mut result = json!({
        "provider": provider, "stored": managed && (provider == CHATGPT || sealed(&record["access_token"]) || sealed(&record["refresh_token"])),
        "connected":connected,"usable":available,"needs_refresh":connected && !available,
        "client_id_set":managed,"expires_at":expiry,"expires_in":expiry.saturating_sub(at),
        "scope": if managed {scope} else {""},
        "token_type":"Bearer","auth_flow":if managed {flow} else {""},
        "managed_external":false,"account_id_present":managed && account,"project_id_present":managed && provider==google::PROVIDER,
        "account_tier":"","transport":transport,"adapter":adapter
    });
    if provider == CHATGPT {
        result["registrations"] = chatgpt::choices(record, managed);
    }
    if legacy_only(provider) && managed {
        result["disconnect_only"] = true.into();
    }
    result
}

fn secret<T>(
    store: &CredentialStore,
    field: &Value,
    apply: impl FnOnce(&str) -> T,
) -> Result<T, CredentialError> {
    let invalid = CredentialError::InvalidToken;
    let bytes = store.unseal(field.as_str().ok_or(invalid)?)?;
    if bytes.len() > 32 * 1024 || !bytes.iter().all(u8::is_ascii_graphic) {
        return Err(invalid);
    }
    Ok(apply(std::str::from_utf8(&bytes).map_err(|_| invalid)?))
}

pub(crate) fn with_access<T>(
    store: &CredentialStore,
    provider: &str,
    record: &Value,
    at: u64,
    apply: impl FnOnce(&str) -> T,
) -> Result<T, CredentialError> {
    // A recognized historic credential allows local removal only.
    if provider != CHATGPT {
        return Err(CredentialError::Unavailable);
    }
    examine(store, provider, record, at, apply)
}

#[cfg(test)]
pub(crate) fn inspect_token<T>(
    store: &CredentialStore,
    provider: &str,
    record: &Value,
    at: u64,
    apply: impl FnOnce(&str) -> T,
) -> Result<T, CredentialError> {
    examine(store, provider, record, at, apply)
}

// Validate records independently of granting a model access. The legacy
// encoders and decoders exist only for offline compatibility fixtures.
fn examine<T>(
    store: &CredentialStore,
    provider: &str,
    record: &Value,
    at: u64,
    apply: impl FnOnce(&str) -> T,
) -> Result<T, CredentialError> {
    if principal(provider, record).is_none() || !usable(record, at) {
        return Err(CredentialError::Unavailable);
    }
    if provider == CHATGPT {
        chatgpt::verify(store, record).map_err(|_| CredentialError::InvalidToken)?;
        return secret(store, &record["access_token"], apply);
    }
    #[cfg(test)]
    if legacy_only(provider) {
        return secret(store, &record["access_token"], |value| {
            if provider == CODEX {
                codex::validate(value, account_id(provider, record)?, at)
                    .map_err(|_| CredentialError::InvalidToken)?;
            } else if value.len() > 16 * 1024 {
                return Err(CredentialError::InvalidToken);
            }
            Ok(apply(value))
        })?;
    }
    Err(CredentialError::Unavailable)
}

pub struct Account {
    provider: String,
    store: CredentialStore,
    proof: SealedToken,
}

#[cfg(test)]
fn private_selector(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("synthetic-only.key");
    #[cfg(unix)]
    {
        use std::{
            io::Write,
            os::unix::fs::{OpenOptionsExt, PermissionsExt},
        };
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
    }
    #[cfg(windows)]
    std::fs::write(&path, b"test-selector").unwrap();
    path.canonicalize().unwrap()
}

#[cfg(test)]
pub struct Pending {
    account: Account,
    grant: Grant,
}

#[cfg(test)]
enum Grant {
    UserCode(minimax::Grant),
    Device(codex::Grant),
    Google(Box<google::Authorization>),
    Personal(Box<xai::pkce::Pending>),
}

pub struct Change {
    account: Account,
    row: Value,
}

impl Account {
    pub fn open(provider: &str, path: &Path) -> Result<Self> {
        ensure!(
            manages(provider) && path.is_absolute() && path.symlink_metadata()?.is_file(),
            INVALID
        );
        let store = CredentialStore::open(path)?;
        let proof = store.seal(&format!("variant1.subscription.v1/{provider}"))?;
        Ok(Self {
            provider: provider.into(),
            store,
            proof,
        })
    }

    fn verify(&self) -> Result<()> {
        let proof = self.store.unseal(self.proof.encoded())?;
        ensure!(
            proof.as_slice() == format!("variant1.subscription.v1/{}", self.provider).as_bytes(),
            INVALID
        );
        Ok(())
    }

    #[cfg(test)]
    pub async fn start(self) -> Result<Pending> {
        anyhow::bail!(INVALID)
    }

    #[cfg(test)]
    fn change(self, tokens: minimax::Tokens, row: Value) -> Result<Change> {
        ensure!(
            matches!(self.provider.as_str(), "minimax-oauth" | "minimax-oauth-cn"),
            INVALID
        );
        self.seal_tokens(
            &tokens.access_token,
            &tokens.refresh_token,
            tokens.expires_at,
            row,
        )
    }

    #[cfg(test)]
    fn device_change(self, tokens: codex::Tokens, mut row: Value, renew: bool) -> Result<Change> {
        ensure!(self.provider == CODEX, INVALID);
        if renew {
            let old = account_id(&self.provider, &row)?.unwrap_or_default();
            ensure!(
                tokens.account_id.is_empty() || old == tokens.account_id.as_str(),
                INVALID
            );
        } else {
            row["account_id"] = tokens.account_id.as_str().into();
        }
        if !renew || !tokens.scope.is_empty() {
            row["scope"] = tokens.scope.as_str().into();
        }
        self.seal_tokens(
            &tokens.access_token,
            &tokens.refresh_token,
            tokens.expires_at,
            row,
        )
    }

    fn seal_tokens(
        self,
        access: &str,
        refresh: &str,
        expiry: u64,
        mut row: Value,
    ) -> Result<Change> {
        self.verify()?;
        ensure!(expiry > now()? && owned(&self.provider, &row), INVALID);
        let previous = login_id(&self.provider, &row);
        row["access_token"] = self.store.seal(access)?.encoded().into();
        if self.provider != "xai"
            || !sealed(&row["refresh_token"])
            || !secret(&self.store, &row["refresh_token"], |value| value == refresh)?
        {
            row["refresh_token"] = if refresh.is_empty() {
                Value::from("")
            } else {
                self.store.seal(refresh)?.encoded().into()
            };
        }
        row["expires_at"] = expiry.into();
        let login = previous
            .or_else(|| login_id(&self.provider, &row))
            .context(INVALID)?;
        row["native_login"] = login.into();
        row["provider"] = self.provider.clone().into();
        ensure!(
            secret(&self.store, &row["access_token"], |v| v == access)?
                && (refresh.is_empty()
                    || secret(&self.store, &row["refresh_token"], |v| v == refresh)?),
            INVALID
        );
        self.verify()?;
        Ok(Change { account: self, row })
    }

    pub fn due(provider: &str, row: &Value, at: u64) -> bool {
        // A one-hour skew would expire xAI's default one-hour token immediately.
        let skew = 120;
        principal(provider, row).is_some()
            && sealed(&row["refresh_token"])
            && !usable(row, at.saturating_add(skew))
    }

    pub async fn refresh(self, row: Value) -> Result<Change> {
        self.verify()?;
        ensure!(
            !legacy_only(&self.provider) && Self::due(&self.provider, &row, now()?),
            INVALID
        );
        ensure!(self.provider == CHATGPT, INVALID);
        chatgpt::refresh(self, row).await
    }
}

#[cfg(test)]
impl Pending {
    pub fn verification(&self) -> (&str, &str, u64) {
        match &self.grant {
            Grant::Google(grant) => grant.verification(),
            Grant::Personal(grant) => (grant.url(), "", grant.expires()),
            Grant::Device(grant) => (grant.verification_uri, &grant.user_code, grant.expires_in()),
            Grant::UserCode(grant) => (
                &grant.verification_uri,
                &grant.user_code,
                grant.expires_in(),
            ),
        }
    }

    pub async fn poll(self) -> Result<Change> {
        ensure!(
            !matches!(self.grant, Grant::Personal(_) | Grant::Google(_)),
            INVALID
        );
        self.poll_checked(|| true).await
    }

    pub async fn poll_checked(self, current: impl Fn() -> bool + Send + Sync) -> Result<Change> {
        ensure!(current(), INVALID);
        let mut row = json!({"token_type":"Bearer","managed_external":false,"provider":self.account.provider});
        match self.grant {
            Grant::Google(grant) => grant.complete(self.account, row, current).await,
            Grant::Personal(grant) => xai::authorize(*grant, self.account, current).await,
            Grant::Device(grant) => {
                row["client_id"] = codex::CLIENT_ID.into();
                row["auth_flow"] = DEVICE.into();
                self.account
                    .device_change(codex::poll(grant).await?, row, false)
            }
            Grant::UserCode(grant) => {
                row["client_id"] = minimax::CLIENT_ID.into();
                row["scope"] = LEGACY_MINIMAX_SCOPE.into();
                row["auth_flow"] = SOURCE.into();
                self.account.change(minimax::poll(grant).await?, row)
            }
        }
    }
}

impl Change {
    pub fn finish(self, provider: &str) -> Result<Value> {
        ensure!(
            self.account.provider == provider && owned(provider, &self.row),
            INVALID
        );
        self.account.verify()?;
        examine(&self.account.store, provider, &self.row, now()?, |_| ())?;
        Ok(self.row)
    }
}
