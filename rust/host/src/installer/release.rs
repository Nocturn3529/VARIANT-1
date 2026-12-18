use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::LazyLock;

const PINS: &str = include_str!("release.json");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    tag: String,
    assets: BTreeMap<String, (String, u64)>,
}

static RELEASE: LazyLock<Release> =
    LazyLock::new(|| serde_json::from_str(PINS).expect("invalid built-in release"));

#[derive(Clone)]
pub(super) struct Asset {
    pub name: String,
    pub hash: String,
    pub size: u64,
}

#[derive(Clone)]
pub struct Plan {
    pub(super) backend: String,
    pub(super) assets: Vec<Asset>,
}

fn platform_backends(os: &str, cpu: &str) -> &'static [&'static str] {
    match (os, cpu) {
        ("macos", "aarch64") => &["metal"],
        ("macos", "x86_64") => &["cpu"],
        ("windows", "x86_64") => &["cuda", "vulkan", "cpu"],
        ("windows", "aarch64") => &["cuda", "cpu"],
        ("linux", "x86_64" | "aarch64") => &["vulkan", "cpu"],
        _ => &[],
    }
}

pub fn backends() -> &'static [&'static str] {
    platform_backends(std::env::consts::OS, std::env::consts::ARCH)
}

pub fn recommended() -> &'static str {
    let available = backends();
    if available.contains(&"metal") {
        return "metal";
    }
    #[cfg(target_os = "linux")]
    if available.contains(&"vulkan")
        && ["/etc/vulkan/icd.d", "/usr/share/vulkan/icd.d"]
            .iter()
            .any(|dir| {
                std::fs::read_dir(dir).is_ok_and(|items| {
                    items.flatten().take(128).any(|item| {
                        let name = item.file_name().to_string_lossy().to_ascii_lowercase();
                        name.ends_with(".json")
                            && !name.contains("lvp")
                            && !name.contains("lavapipe")
                    })
                })
            })
    {
        return "vulkan";
    }
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_absolute())
    {
        let system = root.join("System32");
        if available.contains(&"cuda") && system.join("nvidia-smi.exe").is_file() {
            return "cuda";
        }
        if available.contains(&"vulkan") && system.join("vulkan-1.dll").is_file() {
            return "vulkan";
        }
    }
    if available.contains(&"cpu") {
        "cpu"
    } else {
        ""
    }
}

pub fn tag() -> &'static str {
    &RELEASE.tag
}

impl Plan {
    pub fn resolve(backend: &str) -> Result<Self> {
        let selected = match backend {
            "" | "auto" => recommended(),
            other => other,
        };
        Self::platform(std::env::consts::OS, std::env::consts::ARCH, selected)
    }

    fn platform(os: &str, cpu: &str, backend: &str) -> Result<Self> {
        ensure!(
            platform_backends(os, cpu).contains(&backend),
            "unsupported llama.cpp backend"
        );
        let arch = match cpu {
            "aarch64" => "arm64",
            "x86_64" => "x64",
            _ => bail!("unsupported architecture"),
        };
        let prefix = format!("llama-{}-bin", tag());
        let names = match (os, backend) {
            ("macos", _) => vec![format!("{prefix}-macos-{arch}.tar.gz")],
            ("linux", "vulkan") => vec![format!("{prefix}-ubuntu-vulkan-{arch}.tar.gz")],
            ("linux", _) => vec![format!("{prefix}-ubuntu-{arch}.tar.gz")],
            ("windows", "cuda") => {
                let version = if cpu == "aarch64" { "13.4" } else { "13.3" };
                vec![
                    format!("{prefix}-win-cuda-{version}-{arch}.zip"),
                    format!("cudart-llama-bin-win-cuda-{version}-{arch}.zip"),
                ]
            }
            ("windows", _) => vec![format!("{prefix}-win-{backend}-{arch}.zip")],
            _ => bail!("unsupported platform"),
        };
        let mut assets = Vec::new();
        for name in names {
            let (hash, size) = RELEASE.assets.get(&name).context("asset not pinned")?;
            ensure!(
                hash.len() == 64
                    && hash.bytes().all(|b| b.is_ascii_hexdigit())
                    && (1..=1024 * 1024 * 1024).contains(size),
                "invalid release pin"
            );
            assets.push(Asset {
                name,
                hash: hash.to_owned(),
                size: *size,
            });
        }
        Ok(Self {
            backend: backend.to_owned(),
            assets,
        })
    }

    pub fn backend(&self) -> &str {
        &self.backend
    }

    pub fn size(&self) -> u64 {
        self.assets.iter().map(|asset| asset.size).sum()
    }

    pub fn identity(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(b"variant1.llamacpp.v1\0");
        hash.update(tag());
        hash.update(self.backend.as_bytes());
        for asset in &self.assets {
            hash.update([0]);
            hash.update(&asset.name);
            hash.update(&asset.hash);
            hash.update(asset.size.to_be_bytes());
        }
        format!("{:x}", hash.finalize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn supported_targets_cover_the_exact_release() {
        let mut names = BTreeSet::new();
        let mut fingerprints = BTreeSet::new();
        for os in ["macos", "windows", "linux"] {
            for cpu in ["aarch64", "x86_64"] {
                for backend in platform_backends(os, cpu) {
                    let plan = Plan::platform(os, cpu, backend).unwrap();
                    assert_eq!(plan.backend(), *backend);
                    assert!(plan.size() > 0);
                    assert!(fingerprints.insert(plan.identity()));
                    names.extend(plan.assets.into_iter().map(|asset| asset.name));
                }
            }
        }
        assert_eq!(names, RELEASE.assets.keys().cloned().collect());
        assert!(Plan::platform("windows", "aarch64", "vulkan").is_err());
        assert!(Plan::platform("macos", "x86_64", "metal").is_err());
        assert!(Plan::resolve("../cpu").is_err());
        assert!(Plan::platform("linux", "other", "cpu").is_err());
    }
}
