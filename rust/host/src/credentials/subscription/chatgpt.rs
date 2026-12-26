//! First-party Sign in with ChatGPT for local open-source clients.
//! https://developers.openai.com/siwc/token-sharing-open-source/sign-in
mod callback;
mod identity;
mod issuer;
mod registration;
#[cfg(test)]
mod tests;

use super::{now, sealed, secret, Account, Change, CredentialStore, CHATGPT, INVALID};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use issuer::{Issuer, Tokens};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};
use tokio::time::{timeout_at, Instant};
use zeroize::Zeroizing;

const DYNAMIC: &str = "dynamic_agent_client";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
pub(super) const DIRECT: &str = "chatgpt.tokens.use.direct";

#[derive(Debug)]
pub struct PlanRequired;

impl std::fmt::Display for PlanRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "ChatGPT plan access was not granted. Check this app’s access in ChatGPT Settings.",
        )
    }
}

impl std::error::Error for PlanRequired {}

fn plan_scope(scope: &str) -> bool {
    scope.len() <= 2048
        && scope.bytes().all(|c| c == b' ' || c.is_ascii_graphic())
        && scope.split_ascii_whitespace().any(|v| v == DIRECT)
}

pub(super) fn inactive(row: &Value) -> bool {
    registration::saved(row)
}

pub(super) fn choices(row: &Value, active: bool) -> Value {
    registration::choices(row, active)
}

/// A recognizable native record may still be removed with explicit consent
/// when its model list, entitlement or token binding fails validation.
pub(super) fn recoverable(row: &Value) -> bool {
    row["provider"] == CHATGPT
        && row["managed_external"] == false
        && row["auth_flow"] == "pkce"
        && row["token_type"] == "Bearer"
        && ["access_token", "refresh_token", "grant_proof"]
            .iter()
            .any(|name| row.get(name).is_some())
}

pub(super) fn owned(row: &Value) -> bool {
    row["auth_flow"] == "pkce"
        && row["provider"] == CHATGPT
        && row["scope"].as_str().is_some_and(plan_scope)
        && sealed(&row["id_token"])
        && row.get("listing_unavailable").is_none_or(|v| v == true)
        && registration::current(row).is_some()
        && crate::models::chatgpt::valid_listing(&row["workspace_models"])
}

pub(super) fn principal(login: &str, row: &Value) -> Option<String> {
    let registered = registration::current(row)?;
    let mut digest = Sha256::new();
    digest.update(b"variant1.chatgpt.session.v1\0");
    digest.update(login.as_bytes());
    digest.update([0]);
    digest.update(registered["client_id"].as_str()?.as_bytes());
    digest.update([0]);
    digest.update(registered["subject"].as_str()?.as_bytes());
    Some(format!("{:x}", digest.finalize()))
}

// Seal the relationship as well as the individual credentials. Copying a
// well-formed ciphertext from an API-key pool must not grant plan access.
fn binding(row: &Value) -> Result<String> {
    let item = registration::current(row).context(INVALID)?;
    let mut h = Sha256::new();
    for field in [
        &item["subject"],
        &item["client_id"],
        &row["scope"],
        &row["native_login"],
        &row["access_token"],
        &row["refresh_token"],
        &row["id_token"],
    ] {
        h.update(field.as_str().context(INVALID)?.as_bytes());
        h.update([0]);
    }
    h.update(row["expires_at"].as_u64().context(INVALID)?.to_be_bytes());
    h.update([u8::from(row["listing_unavailable"] == true)]);
    let mut listing = row["workspace_models"].clone();
    listing.sort_all_objects();
    h.update(serde_json::to_vec(&listing)?);
    Ok(format!("variant1.chatgpt.grant.v1:{:x}", h.finalize()))
}

pub(crate) fn verify(store: &CredentialStore, row: &Value) -> Result<()> {
    ensure!(
        super::owned(CHATGPT, row)
            && sealed(&row["access_token"])
            && (row["refresh_token"] == "" || sealed(&row["refresh_token"]))
            && row["native_login"].as_str().is_some_and(super::valid_login),
        INVALID
    );
    let proof = store.unseal(row["grant_proof"].as_str().context(INVALID)?)?;
    ensure!(proof.as_slice() == binding(row)?.as_bytes(), INVALID);
    registration::select(
        store,
        registration::records(row).context(INVALID)?,
        row["registration_id"].as_str().context(INVALID)?,
    )?
    .context(INVALID)?;
    Ok(())
}

// Reuse this check when discovery replaces the listing and when a rotating
// grant keeps the old one. Even sanitized model labels must not reflect tokens.
fn sign_listing(store: &CredentialStore, row: &mut Value) -> Result<()> {
    ensure!(super::owned(CHATGPT, row), INVALID);
    for name in ["access_token", "refresh_token", "id_token"] {
        if name == "refresh_token" && row[name] == "" {
            continue;
        }
        ensure!(
            secret(store, &row[name], |value| {
                !value.is_empty()
                    && row["workspace_models"].as_array().is_some_and(|models| {
                        models.iter().all(|model| {
                            ["id", "label"].iter().all(|key| {
                                !model[key].as_str().is_some_and(|text| text.contains(value))
                            })
                        })
                    })
            })?,
            INVALID
        );
    }
    row["grant_proof"] = store.seal(&binding(row)?)?.encoded().into();
    verify(store, row)
}

/// Accept only a validated listing for the same, previously verified account.
/// A failed discovery keeps the previous rows sealed but unavailable.
pub fn update_chatgpt_listing(key: &Path, row: &mut Value, details: &[Value]) -> Result<()> {
    let store = CredentialStore::open(key)?;
    verify(&store, row)?;
    let mut next = row.clone();
    if details.is_empty() {
        next["listing_unavailable"] = true.into();
    } else {
        next["workspace_models"] = Value::Array(details.to_vec());
        next.as_object_mut()
            .context(INVALID)?
            .remove("listing_unavailable");
    }
    sign_listing(&store, &mut next)?;
    *row = next;
    Ok(())
}

fn issue(account: Account, mut row: Value, tokens: Tokens) -> Result<Change> {
    row["scope"] = tokens.scope.into();
    if let Some(jwt) = tokens.id_token {
        row["id_token"] = account.store.seal(&jwt)?.encoded().into();
    }
    let mut change =
        account.seal_tokens(&tokens.access, &tokens.refresh, tokens.expires_at, row)?;
    sign_listing(&change.account.store, &mut change.row)?;
    Ok(change)
}

fn random() -> Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(bytes.as_mut()).ok().context(INVALID)?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_slice())))
}

pub struct Authorization {
    account: Account,
    registrations: Vec<Value>,
    selected: String,
    url: Zeroizing<String>,
    listener: callback::Callback,
    deadline: Instant,
    state: Zeroizing<String>,
    verifier: Zeroizing<String>,
    nonce: Zeroizing<String>,
}

impl Account {
    pub async fn start_chatgpt(
        self,
        directory: &Path,
        row: &Value,
        selected: &str,
    ) -> Result<Authorization> {
        ensure!(
            self.provider == CHATGPT
                && (inactive(row)
                    || row.is_null()
                    || row.as_object().is_some_and(|m| m.is_empty())),
            INVALID
        );
        self.verify()?;
        let records = registration::records(row).context(INVALID)?;
        let prior = registration::select(&self.store, records, selected)?;
        let host_id = registration::host_id(directory)?;
        let listener = callback::Callback::bind().await?;
        let state = random()?;
        let verifier = random()?;
        let nonce = random()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = reqwest::Url::parse(issuer::AUTHORIZE)?;
        {
            let mut fields = url.query_pairs_mut();
            fields.append_pair("client_id", prior.unwrap_or(DYNAMIC));
            if prior.is_none() {
                fields.append_pair("agent_name_hint", "VARIANT-1");
            }
            fields
                .append_pair("ext_agent_host_id", &host_id)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", &listener.redirect())
                .append_pair("scope", SCOPES)
                .append_pair("resource", issuer::RESOURCE)
                .append_pair("state", &state)
                .append_pair("nonce", &nonce)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256");
        }
        Ok(Authorization {
            account: self,
            registrations: records.to_vec(),
            selected: selected.into(),
            url: Zeroizing::new(url.into()),
            listener,
            deadline: Instant::now() + Duration::from_secs(300),
            state,
            verifier,
            nonce,
        })
    }

    /// Revoke remotely only if the entire grant, including the issuer's
    /// registered client, is intact. A damaged row authorizes no network use.
    pub fn chatgpt_revocation(&self, row: &Value, local_only: bool) -> Result<Option<Revocation>> {
        ensure!(self.provider == CHATGPT && recoverable(row), INVALID);
        self.verify()?;
        // Never reinterpret consent if an on-disk change kept the same revision.
        ensure!(verify(&self.store, row).is_err() == local_only, INVALID);
        if local_only || !sealed(&row["refresh_token"]) {
            return Ok(None);
        }
        let client = registration::current(row).context(INVALID)?["client_id"]
            .as_str()
            .context(INVALID)?;
        let token = secret(&self.store, &row["refresh_token"], |value| {
            Zeroizing::new(value.to_owned())
        })?;
        Ok(Some(Revocation {
            client: client.into(),
            token,
        }))
    }

    /// Verify registrations separately from the access grant. A damaged
    /// binding must not make a forged client available on the next sign-in.
    pub fn chatgpt_signed_out(&self, row: &Value) -> Result<Option<Value>> {
        ensure!(self.provider == CHATGPT && recoverable(row), INVALID);
        self.verify()?;
        let entries = registration::verified_records(&self.store, row);
        Ok((!entries.is_empty()).then(|| json!({"provider":CHATGPT,"registrations":entries})))
    }
}

pub struct Revocation {
    client: String,
    token: Zeroizing<String>,
}

impl Revocation {
    pub async fn revoke(self) -> Result<()> {
        Issuer::new()?.revoke(&self.client, &self.token).await
    }
}

impl Authorization {
    pub fn verification(&self) -> (&str, u64) {
        (
            &self.url,
            self.deadline
                .saturating_duration_since(Instant::now())
                .as_secs(),
        )
    }

    pub async fn complete(self, current: impl Fn() -> bool + Send + Sync) -> Result<Change> {
        self.finish(Issuer::new()?, current).await
    }

    async fn finish(
        mut self,
        issuer: Issuer,
        current: impl Fn() -> bool + Send + Sync,
    ) -> Result<Change> {
        timeout_at(self.deadline, async {
            let prior =
                registration::select(&self.account.store, &self.registrations, &self.selected)?;
            let redirect = self.listener.redirect();
            let result = self.listener.receive(&self.state, prior).await?;
            self.account.verify()?;
            ensure!(current(), INVALID);
            let tokens = issuer
                .exchange(&result.client, &redirect, &result.code, &self.verifier)
                .await?;
            ensure!(current(), INVALID);
            let subject = issuer
                .verify(
                    tokens.id_token.as_deref().context(INVALID)?,
                    &result.client,
                    Some(&self.nonce),
                )
                .await?;
            let id = registration::register(
                &self.account.store,
                &mut self.registrations,
                &self.selected,
                &result.client,
                &subject,
            )?;
            ensure!(current(), INVALID);
            self.account.verify()?;
            let models = issuer.listing(&tokens).await?;
            ensure!(current(), INVALID);
            let row = json!({"provider":CHATGPT,"token_type":"Bearer","managed_external":false,
                "registrations":self.registrations,"registration_id":id,
                "auth_flow":"pkce","workspace_models":models});
            issue(self.account, row, tokens)
        })
        .await
        .ok()
        .context(INVALID)?
    }
}

async fn renew(account: Account, row: Value, issuer: Issuer) -> Result<Change> {
    verify(&account.store, &row)?;
    let item = registration::current(&row).context(INVALID)?;
    let client = item["client_id"].as_str().context(INVALID)?;
    let previous = secret(&account.store, &row["refresh_token"], |v| {
        Zeroizing::new(v.to_owned())
    })?;
    let tokens = issuer
        .refresh(client, &previous, row["scope"].as_str().context(INVALID)?)
        .await?;
    if let Some(jwt) = &tokens.id_token {
        let subject = issuer.verify(jwt, client, None).await?;
        ensure!(item["subject"] == subject, INVALID);
    }
    issue(account, row, tokens)
}

pub(super) async fn refresh(account: Account, row: Value) -> Result<Change> {
    renew(account, row, Issuer::new()?).await
}

#[cfg(test)]
pub(crate) fn fixture(selector: &Path, token: &str, rows: Value) -> Value {
    let account = Account::open(CHATGPT, selector).unwrap();
    let mut entries = vec![];
    let id = registration::register(
        &account.store,
        &mut entries,
        "",
        "oaiapp_synthetic",
        &"a".repeat(64),
    )
    .unwrap();
    let row = json!({"provider":CHATGPT,"auth_flow":"pkce","token_type":"Bearer","managed_external":false,
        "registrations":entries,"registration_id":id,"workspace_models":rows});
    issue(
        account,
        row,
        Tokens {
            access: Zeroizing::new(token.to_owned()),
            refresh: Zeroizing::new("refresh-synthetic".into()),
            id_token: Some(Zeroizing::new("signed-identity-fixture".into())),
            expires_at: now().unwrap() + 3600,
            scope: SCOPES.into(),
        },
    )
    .unwrap()
    .finish(CHATGPT)
    .unwrap()
}
