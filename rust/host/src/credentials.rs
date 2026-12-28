mod pool;
pub mod subscription;
#[cfg(unix)]
mod unix;
mod verification;
#[cfg(windows)]
mod windows;

use reqwest::Url;
use std::fmt;
use std::path::Path;
use std::sync::Weak;
#[cfg(unix)]
use unix::Backend;
#[cfg(windows)]
use windows::Backend;
use zeroize::Zeroizing;

pub use pool::{CredentialPools, PoolSummary, Strategy};

type Result<T> = std::result::Result<T, CredentialError>;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum CredentialError {
    Unavailable,
    InvalidToken,
    InvalidSettings,
    InvalidDestination,
    StaleLease,
}

impl fmt::Display for CredentialError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Unavailable => "credential store unavailable",
            Self::InvalidToken => "invalid encrypted credential",
            Self::InvalidSettings => "invalid credential configuration",
            Self::InvalidDestination => "credential destination mismatch",
            Self::StaleLease => "credential lease no longer valid",
        })
    }
}

impl std::error::Error for CredentialError {}

pub struct CredentialStore(Backend);
pub struct SealedToken(Zeroizing<String>);

impl CredentialStore {
    pub fn open(key_file: &Path) -> Result<Self> {
        Backend::open(key_file).map(Self)
    }

    pub fn select(key_file: &Path) -> Result<Self> {
        #[cfg(unix)]
        return Backend::select(key_file, true).map(Self);
        #[cfg(windows)]
        Self::open(key_file)
    }

    pub fn seal(&self, value: &str) -> Result<SealedToken> {
        validate_secret(value)?;
        Ok(SealedToken(Zeroizing::new(self.0.seal(value.as_bytes())?)))
    }

    pub fn seal_profile_access(
        &self,
        binding: &str,
        models: bool,
        services: bool,
    ) -> Result<SealedToken> {
        let flag = match (models, services) {
            (true, true) => "both",
            (true, false) => "models",
            (false, true) => "services",
            (false, false) => return Err(CredentialError::InvalidToken),
        };
        let record = format!("\0variant1.profile-access.v1:{binding}:{flag}");
        Ok(SealedToken(Zeroizing::new(self.0.seal(record.as_bytes())?)))
    }

    pub fn open_profile_access(&self, token: &str, binding: &str) -> Result<(bool, bool)> {
        if token.len() > 4096 {
            return Err(CredentialError::InvalidToken);
        }
        let bytes = self.0.unseal(token)?;
        let record = std::str::from_utf8(&bytes).map_err(|_| CredentialError::InvalidToken)?;
        let flags = record
            .strip_prefix("\0variant1.profile-access.v1:")
            .and_then(|s| s.strip_prefix(binding))
            .ok_or(CredentialError::InvalidToken)?;
        match flags {
            ":models" => Ok((true, false)),
            ":services" => Ok((false, true)),
            ":both" => Ok((true, true)),
            _ => Err(CredentialError::InvalidToken),
        }
    }

    pub(crate) fn unseal(&self, token: &str) -> Result<Zeroizing<Vec<u8>>> {
        if token.len() > 524_288 {
            return Err(CredentialError::InvalidToken);
        }
        let bytes = self.0.unseal(token)?;
        validate_secret(std::str::from_utf8(&bytes).map_err(|_| CredentialError::InvalidToken)?)?;
        Ok(bytes)
    }
}

impl SealedToken {
    pub fn encoded(&self) -> &str {
        &self.0
    }
}

fn validate_secret(value: &str) -> Result<()> {
    if value.trim().is_empty()
        || value.chars().count() > 65536
        || value.chars().any(char::is_control)
    {
        return Err(CredentialError::InvalidToken);
    }
    Ok(())
}

pub fn service_key(service: &str, provider: &str) -> Result<String> {
    let slug = |name: &str| name.trim().to_ascii_lowercase().replace('_', "-");
    let service = slug(service);
    let provider = slug(provider);
    if !valid_name(&service) || !valid_name(&provider) {
        return Err(CredentialError::InvalidSettings);
    }
    Ok(format!("service-{service}-{provider}"))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 160
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

#[derive(Clone, PartialEq, Eq)]
struct Destination(String);

impl Destination {
    fn parse(raw: &str, request: bool) -> Result<Url> {
        let error = CredentialError::InvalidDestination;
        if raw.len() > 8192
            || raw.contains('\\')
            || raw.chars().any(|v| v.is_control() || v.is_whitespace())
        {
            return Err(error);
        }
        let url = Url::parse(raw).map_err(|_| error)?;
        let host = url.host_str().ok_or(error)?;
        let loopback = host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
        let path = url.path().to_ascii_lowercase();
        if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || (!request && url.query().is_some())
            || ["%2f", "%5c", "%2e", "%25"]
                .iter()
                .any(|s| path.contains(s))
        {
            return Err(error);
        }
        Ok(url)
    }

    fn new(base: &str) -> Result<Self> {
        let url = Self::parse(base, false)?;
        Ok(Self(url.as_str().trim_end_matches('/').to_owned()))
    }

    fn matches(&self, target: &str) -> Result<()> {
        let mut url = Self::parse(target, true)?;
        url.set_query(None);
        if url
            .as_str()
            .strip_prefix(&self.0)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
        {
            Ok(())
        } else {
            Err(CredentialError::InvalidDestination)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    Pool,
    Legacy,
    Service,
    Inference,
}

pub struct Lease {
    pub(crate) cooldown_slot: [u8; 32],
    provider: String,
    credential_id: String,
    source: CredentialSource,
    destination: Destination,
    secret: Zeroizing<Vec<u8>>,
    identity: Weak<()>,
}

impl Lease {
    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub fn credential_id(&self) -> &str {
        &self.credential_id
    }

    pub fn source(&self) -> CredentialSource {
        self.source
    }

    pub fn base_url(&self) -> &str {
        &self.destination.0
    }

    pub fn with_secret_for<T>(&self, target: &str, apply: impl FnOnce(&str) -> T) -> Result<T> {
        self.destination.matches(target)?;
        if self.identity.upgrade().is_none() {
            return Err(CredentialError::StaleLease);
        }
        let text = std::str::from_utf8(&self.secret).map_err(|_| CredentialError::InvalidToken)?;
        Ok(apply(text))
    }
}

macro_rules! redacted {
    ($($ty:ty),+) => {
        $(impl fmt::Debug for $ty {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.debug_struct(stringify!($ty)).finish_non_exhaustive()
            }
        })+
    };
}

redacted!(CredentialStore, CredentialPools, SealedToken, Lease);
