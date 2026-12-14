use super::*;
use crate::local_models::hex;

pub(super) const SCHEMA: &str = "variant1.plugin-review.v1";

fn version(s: &str) -> bool {
    if !s.is_ascii() || s.len() > 128 {
        return false;
    }
    let (core, pre) = s
        .split_once('-')
        .map_or((s, None), |(core, pre)| (core, Some(pre)));
    let mut numbers = core.split('.');
    (0..3).all(|_| {
        numbers.next().is_some_and(|part| {
            part.bytes().all(|b| b.is_ascii_digit())
                && part.parse::<u64>().is_ok()
                && (!part.starts_with('0') || part == "0")
        })
    }) && numbers.next().is_none()
        && pre.is_none_or(|suffix| {
            suffix.split('.').all(|part| {
                !part.is_empty()
                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    && !(part.len() > 1
                        && part.starts_with('0')
                        && part.bytes().all(|b| b.is_ascii_digit()))
            })
        })
}

fn valid(row: &Value) -> Option<&str> {
    let id = row["package_id"].as_str()?;
    let digest = row["package_digest"].as_str()?;
    let installed = row["version"].as_str()?;
    let active = row["active_digest"].as_str()?;
    let prior = row["active_version"].as_str()?;
    let kinds = row["kinds"].as_array()?;
    if !matches!(id.len(), 2..=128)
        || !id.as_bytes()[0].is_ascii_alphanumeric()
        || !id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
        || !hex(digest, 64)
        || !version(installed)
        || !(active.is_empty() && prior.is_empty() || hex(active, 64) && version(prior))
        || (active == digest && prior != installed)
        || kinds.len() > 18
    {
        return None;
    }
    let mut previous = "";
    for kind in kinds {
        let s = kind.as_str()?;
        if s <= previous || s.len() > 32 || !s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        {
            return None;
        }
        previous = s;
    }
    Some(id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Enable,
    Disable,
    Install,
}

impl Action {
    pub(super) fn offered(self, item: &Value) -> bool {
        if item.get("folder").is_some() {
            return self == Self::Install;
        }
        match self {
            Self::Install => false,
            Self::Enable => item["active_digest"] != item["package_digest"],
            Self::Disable => item["active_digest"] != "" || item["pins"] != 0,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Install => "install-reviewed",
        }
    }
}

pub(super) struct Review {
    pub inspect: bool,
    pub sources: Option<sources::Stats>,
    pub id: String,
    pub deadline: Instant,
    pub rows: Vec<Value>,
}

impl Review {
    pub fn parse(result: &Value, started: Instant, now: Instant) -> Option<Self> {
        let id = result["review_id"].as_str()?;
        let ttl = result["remaining_ms"]
            .as_u64()
            .filter(|n| (1..=120_000).contains(n))?;
        let deadline = started + Duration::from_millis(ttl);
        let rows = result["items"].as_array()?;
        if !hex(id, 32) || deadline <= now || rows.len() > 500 {
            return None;
        }
        let sources = match result["schema"].as_str()? {
            SCHEMA => None,
            sources::SCHEMA => Some(sources::Stats::parse(result, rows)?),
            _ => return None,
        };
        let mut previous = "";
        for row in rows {
            let package = valid(row)?;
            if package <= previous
                || sources.is_none()
                    && (row.as_object()?.len() != 8
                        || row["pins"].as_u64()? > u32::MAX as u64
                        || row["dev_mounts"].as_u64()? > u32::MAX as u64)
            {
                return None;
            }
            previous = package;
        }
        Some(Self {
            inspect: sources.is_none() && result["source_review"] == true,
            sources,
            id: id.into(),
            deadline,
            rows: rows.clone(),
        })
    }
}
