//! Verify only the issuer's published RS256 identity tokens. Never derive a
//! signing-key location, an account or a permission from an unverified JWT.
use super::INVALID;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ring::signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA256};
use serde::{de::IgnoredAny, Deserialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub(super) const ISSUER: &str = "https://auth.openai.com";

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: String,
    crit: Option<IgnoredAny>,
}

#[derive(Deserialize)]
pub(super) struct Keys {
    keys: Vec<Key>,
}

#[derive(Deserialize)]
struct Key {
    kid: Option<String>,
    kty: String,
    alg: Option<String>,
    #[serde(rename = "use")]
    usage: Option<String>,
    key_ops: Option<Vec<String>>,
    n: Option<String>,
    e: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    azp: Option<String>,
    sub: String,
    exp: u64,
    iat: u64,
    nbf: Option<u64>,
    nonce: Option<String>,
}

impl Claims {
    fn identity(&self, client: &str, nonce: Option<&str>, now: u64) -> Result<String> {
        ensure!(
            self.iss == ISSUER
                && self.exp > now
                && self.exp > self.iat
                && self.iat <= now.saturating_add(60)
                && self.nbf.is_none_or(|v| v <= now),
            INVALID
        );
        let audience = match &self.aud {
            Audience::One(id) => id == client,
            Audience::Many(ids) => ids.len() == 1 && ids[0] == client,
        };
        ensure!(
            audience && self.azp.as_deref().is_none_or(|id| id == client),
            INVALID
        );
        if let Some(expected) = nonce {
            let actual = self.nonce.as_deref().context(INVALID)?;
            ensure!(
                bool::from(actual.as_bytes().ct_eq(expected.as_bytes())),
                INVALID
            );
        }
        ensure!(
            (1..=255).contains(&self.sub.len()) && self.sub.bytes().all(|b| b.is_ascii_graphic()),
            INVALID
        );
        let mut hash = Sha256::new();
        hash.update(b"variant1.chatgpt.subject.v1\0");
        hash.update(self.sub.as_bytes());
        Ok(format!("{:x}", hash.finalize()))
    }
}

impl Keys {
    pub(super) fn verify(
        &self,
        token: &str,
        client: &str,
        nonce: Option<&str>,
        now: u64,
    ) -> Result<String> {
        let (signed, signature) = token.rsplit_once('.').context(INVALID)?;
        let (encoded, claims) = signed.split_once('.').context(INVALID)?;
        let header: Header = serde_json::from_slice(&B64.decode(encoded).ok().context(INVALID)?)
            .ok()
            .context(INVALID)?;
        ensure!(
            header.alg == "RS256"
                && header.crit.is_none()
                && (1..=256).contains(&header.kid.len())
                && self.keys.len() <= 128,
            INVALID
        );
        let mut matching = self
            .keys
            .iter()
            .filter(|key| key.kid.as_ref() == Some(&header.kid));
        let key = matching.next().context(INVALID)?;
        ensure!(
            matching.next().is_none()
                && key.kty == "RSA"
                && key.usage.as_deref().is_none_or(|v| v == "sig")
                && key.alg.as_deref().is_none_or(|v| v == "RS256")
                && key
                    .key_ops
                    .as_ref()
                    .is_none_or(|ops| ops.iter().any(|op| op == "verify")),
            INVALID
        );
        let public = RsaPublicKeyComponents {
            n: B64
                .decode(key.n.as_deref().context(INVALID)?)
                .ok()
                .context(INVALID)?,
            e: B64
                .decode(key.e.as_deref().context(INVALID)?)
                .ok()
                .context(INVALID)?,
        };
        let signature = B64.decode(signature).ok().context(INVALID)?;
        public
            .verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
            .ok()
            .context(INVALID)?;
        let body = Zeroizing::new(B64.decode(claims).ok().context(INVALID)?);
        let claims: Claims = serde_json::from_slice(&body).ok().context(INVALID)?;
        claims.identity(client, nonce, now)
    }
}
