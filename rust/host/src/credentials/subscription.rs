mod minimax;

use super::{CredentialError, CredentialStore, SealedToken};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const INVALID: &str = "Subscription credentials are unavailable.";
const SOURCE: &str = "user_code_pkce";

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

pub fn supported(provider: &str) -> bool {
    matches!(provider, "minimax-oauth" | "minimax-oauth-cn")
}

pub fn permitted(cloud: &Value, provider: &str) -> bool {
    if !supported(provider)
        || !(cloud["oauth"].is_object() || cloud["oauth"].is_null())
        || ["keys", "credential_pools"]
            .iter()
            .any(|key| cloud[key].get(provider).is_some())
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
            || owned(id, saved))
}

pub fn owned(provider: &str, record: &Value) -> bool {
    supported(provider)
        && record["client_id"] == minimax::CLIENT_ID
        && record["scope"] == minimax::SCOPE
        && record["token_type"] == "Bearer"
        && record["auth_flow"] == SOURCE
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

pub fn principal(provider: &str, record: &Value) -> Option<String> {
    if !owned(provider, record) {
        return None;
    }
    if let Some(value) = record.get("native_login") {
        let text = value.as_str()?;
        return (text.len() == 64
            && text
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
        .then(|| text.to_owned());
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

pub fn active(provider: &str, record: &Value, at: u64) -> bool {
    principal(provider, record).is_some()
        && (usable(record, at) || sealed(&record["refresh_token"]))
}

pub fn status(provider: &str, record: &Value, at: u64) -> Value {
    let managed = owned(provider, record);
    let available = managed && usable(record, at);
    let connected = active(provider, record, at);
    let expiry = if managed {
        record["expires_at"].as_u64().unwrap_or_default()
    } else {
        0
    };
    json!({
        "provider": provider, "stored": managed && (sealed(&record["access_token"]) || sealed(&record["refresh_token"])),
        "connected":connected,"usable":available,"needs_refresh":connected && !available,
        "client_id_set":managed,"expires_at":expiry,"expires_in":expiry.saturating_sub(at),
        "scope": if managed {minimax::SCOPE} else {""},
        "token_type":"Bearer","auth_flow":if managed {SOURCE} else {""},
        "managed_external":false,"account_id_present":false,"project_id_present":false,
        "account_tier":"","transport":"anthropic","adapter":"anthropic.messages"
    })
}

fn secret<T>(
    store: &CredentialStore,
    field: &Value,
    apply: impl FnOnce(&str) -> T,
) -> Result<T, CredentialError> {
    let invalid = CredentialError::InvalidToken;
    let bytes = store.unseal(field.as_str().ok_or(invalid)?)?;
    if bytes.len() > 16 * 1024 || !bytes.iter().all(u8::is_ascii_graphic) {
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
    if principal(provider, record).is_none() || !usable(record, at) {
        return Err(CredentialError::Unavailable);
    }
    secret(store, &record["access_token"], apply)
}

pub struct Account {
    provider: String,
    store: CredentialStore,
    proof: SealedToken,
}

pub struct Pending {
    account: Account,
    grant: minimax::Grant,
}

pub struct Change {
    account: Account,
    row: Value,
}

impl Account {
    pub fn open(provider: &str, path: &Path) -> Result<Self> {
        ensure!(
            supported(provider) && path.is_absolute() && path.symlink_metadata()?.is_file(),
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

    pub async fn start(self) -> Result<Pending> {
        self.verify()?;
        let grant = minimax::request(&self.provider).await?;
        Ok(Pending {
            account: self,
            grant,
        })
    }

    fn change(self, tokens: minimax::Tokens, mut row: Value) -> Result<Change> {
        self.verify()?;
        ensure!(tokens.expires_at > now()?, INVALID);
        let previous = principal(&self.provider, &row);
        row["access_token"] = self.store.seal(&tokens.access_token)?.encoded().into();
        row["refresh_token"] = self.store.seal(&tokens.refresh_token)?.encoded().into();
        row["expires_at"] = tokens.expires_at.into();
        let login = previous
            .or_else(|| principal(&self.provider, &row))
            .context(INVALID)?;
        row["native_login"] = login.into();
        row["provider"] = self.provider.clone().into();
        ensure!(
            secret(&self.store, &row["access_token"], |v| v
                == tokens.access_token.as_str())?
                && secret(&self.store, &row["refresh_token"], |v| v
                    == tokens.refresh_token.as_str())?,
            INVALID
        );
        self.verify()?;
        Ok(Change { account: self, row })
    }

    pub fn due(provider: &str, row: &Value, at: u64) -> bool {
        principal(provider, row).is_some()
            && sealed(&row["refresh_token"])
            && !usable(row, at.saturating_add(120))
    }

    pub async fn refresh(self, row: Value) -> Result<Change> {
        self.verify()?;
        ensure!(Self::due(&self.provider, &row, now()?), INVALID);
        let token = self
            .store
            .unseal(row["refresh_token"].as_str().context(INVALID)?)?;
        let response = minimax::refresh(
            &self.provider,
            std::str::from_utf8(&token).ok().context(INVALID)?,
        )
        .await?;
        self.change(response, row)
    }
}

impl Pending {
    pub fn verification(&self) -> (&str, &str, u64) {
        (
            &self.grant.verification_uri,
            &self.grant.user_code,
            self.grant.expires_in(),
        )
    }

    pub async fn poll(self) -> Result<Change> {
        let tokens = minimax::poll(self.grant).await?;
        let row = json!({
            "client_id":minimax::CLIENT_ID, "scope":minimax::SCOPE,
            "token_type":"Bearer", "auth_flow":SOURCE,
            "managed_external":false, "provider":self.account.provider
        });
        self.account.change(tokens, row)
    }
}

impl Change {
    pub fn finish(self, provider: &str) -> Result<Value> {
        ensure!(
            self.account.provider == provider && owned(provider, &self.row),
            INVALID
        );
        self.account.verify()?;
        with_access(&self.account.store, provider, &self.row, now()?, |_| ())?;
        Ok(self.row)
    }
}
