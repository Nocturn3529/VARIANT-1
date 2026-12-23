use super::{Tab, permitted};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};
use url::Url;

pub(super) const LIMIT: usize = 256;
pub(super) const MAX_URL: usize = 8192;

pub(super) fn restorable(value: &str) -> String {
    if value.len() > MAX_URL || !permitted(value) {
        return String::new();
    }
    let Ok(mut url) = Url::parse(value) else {
        return String::new();
    };
    url.set_fragment(None);
    if url.query_pairs().any(|(k, _)| {
        let key = k.to_ascii_lowercase();
        [
            "key",
            "token",
            "secret",
            "signature",
            "password",
            "session",
            "code",
            "auth",
            "ticket",
        ]
        .iter()
        .any(|name| key.contains(name))
    }) {
        return String::new();
    }
    let address = url.to_string();
    if address.len() <= MAX_URL {
        address
    } else {
        String::new()
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Saved {
    owner: String,
    pub current: usize,
    pub addresses: Vec<String>,
}

fn path(profile: &Path, owner: &str) -> std::path::PathBuf {
    let key = Sha256::digest(owner.as_bytes());
    let mut name = String::with_capacity(69);
    use std::fmt::Write;
    for byte in key {
        write!(&mut name, "{byte:02x}").unwrap();
    }
    name.push_str(".json");
    profile.join(name)
}

impl Saved {
    pub fn load(profile: &Path, owner: &str) -> Option<Self> {
        let file = path(profile, owner);
        let info = file.symlink_metadata().ok()?;
        if !info.is_file() || info.len() > (LIMIT * (MAX_URL + 8) + 1024) as u64 {
            return None;
        }
        let mut data: Self = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
        if data.owner != owner
            || data.addresses.is_empty()
            || data.addresses.len() > LIMIT
            || data.current >= data.addresses.len()
        {
            return None;
        }
        for value in &mut data.addresses {
            *value = restorable(value);
        }
        Some(data)
    }

    pub fn write(profile: &Path, owner: &str, current: usize, tabs: &[Tab]) -> io::Result<()> {
        if owner.len() > 512 || (!tabs.is_empty() && current >= tabs.len()) || tabs.len() > LIMIT {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let selected = tabs
            .iter()
            .take(current)
            .filter(|tab| tab.meta.retain())
            .count();
        let addresses = tabs
            .iter()
            .filter(|tab| tab.meta.retain())
            .map(|tab| restorable(&tab.loaded))
            .collect::<Vec<_>>();
        if addresses.is_empty() {
            return match fs::remove_file(path(profile, owner)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            };
        }
        let data = Self {
            owner: owner.into(),
            current: selected.min(addresses.len() - 1),
            addresses,
        };
        fs::create_dir_all(profile)?;
        let mut file = tempfile::NamedTempFile::new_in(profile)?;
        serde_json::to_writer(&mut file, &data)?;
        file.persist(path(profile, owner))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_tabs_are_private_to_the_owner_and_exclude_unsubmitted_text() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let tabs = vec![
            Tab {
                loaded: "https://example.org/test#part".into(),
                address: "draft".into(),
                ..Default::default()
            },
            Tab {
                loaded: "https://example.org/page?q=red".into(),
                ..Default::default()
            },
            Tab {
                address: "https://example.org/unsubmitted".into(),
                ..Default::default()
            },
        ];
        Saved::write(profile, "a", 1, &tabs).unwrap();
        let data = Saved::load(profile, "a").unwrap();
        assert_eq!(data.current, 1);
        assert_eq!(
            data.addresses,
            [
                "https://example.org/test",
                "https://example.org/page?q=red",
                ""
            ]
        );
        assert!(Saved::load(profile, "b").is_none());
        fs::copy(path(profile, "a"), path(profile, "b")).unwrap();
        assert!(Saved::load(profile, "b").is_none());
        Saved::write(profile, "a", 0, &tabs[2..]).unwrap();
        assert_eq!(Saved::load(profile, "a").unwrap().addresses, [""]);
        fs::write(path(profile, "a"), b"{").unwrap();
        assert!(Saved::load(profile, "a").is_none());
    }

    #[test]
    fn credentials_and_unsafe_locations_are_not_restored() {
        for value in [
            "https://a:b@example.org/",
            "https://example.org/?access_token=value",
            "https://example.org/?CODE=x",
            "file:///tmp/f",
            "javascript:alert(1)",
        ] {
            assert_eq!(restorable(value), "");
        }
    }
}
