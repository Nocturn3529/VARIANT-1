use super::*;
use crate::artifacts::files::{regular_or_missing, Directory};
use crate::execution_store::paths::Owner;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufReader, Read};

const LIMIT: u64 = 4 * 1024 * 1024;
const CONFIG: &str = "Cannot verify the local SearXNG configuration.";

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tools {
    web_search: Search,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Search {
    searxng: Settings,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Settings {
    managed: bool,
    host: Option<String>,
    port: Option<Value>,
    base_url: Option<String>,
    container_name: Option<String>,
    docker_image: Option<String>,
}

fn location(
    profile: &Path,
    installed: bool,
    get: impl Fn(&str) -> Option<PathBuf>,
) -> Result<PathBuf> {
    let path = if installed {
        profile.join("config/tools.json")
    } else {
        get("VARIANT1_TOOLS_CONFIG")
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| {
                get("VARIANT1_CONFIG")
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| profile.join("config"))
                    .join("tools.json")
            })
    };
    ensure!(path.is_absolute() && path.file_name().is_some(), CONFIG);
    Ok(path)
}

fn configuration(path: &Path) -> Result<Value> {
    if !regular_or_missing(path).context(CONFIG)? {
        return Ok(json!({}));
    }
    let parent = Directory::open(path.parent().context(CONFIG)?, false).context(CONFIG)?;
    let file = parent
        .read(path.file_name().context(CONFIG)?)
        .context(CONFIG)?;
    let meta = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, CONFIG);
    }
    ensure!(meta.len() <= LIMIT, CONFIG);
    let mut reader = BufReader::new(file.take(LIMIT + 1));
    let settings: Tools =
        serde_json::from_reader(&mut reader).map_err(|_| anyhow::anyhow!(CONFIG))?;
    ensure!(reader.get_ref().limit() > 0, CONFIG);
    Ok(json!({"searxng":settings.web_search.searxng}))
}

pub fn cleanup_after_exit(profile: &Path, installed: bool) -> Result<()> {
    cleanup(
        profile,
        installed,
        |name| std::env::var_os(name).map(PathBuf::from),
        runtime::discover,
    )
}

pub(super) fn cleanup(
    profile: &Path,
    installed: bool,
    get: impl Fn(&str) -> Option<PathBuf>,
    runtimes: impl FnOnce() -> Vec<Runtime>,
) -> Result<()> {
    ensure!(profile.is_absolute(), profile::PROOF);
    match fs::symlink_metadata(profile) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        r => ensure!(r.context(profile::PROOF)?.is_dir(), profile::PROOF),
    }
    let proof = Profile::new(profile)?;
    let Some(key) = proof.record()? else {
        return Ok(());
    };
    let path = location(&proof.root, installed, get)?;
    let web = configuration(&path)?;
    let config = Config::parse(&web)?;
    if !config.managed || config.local.is_none() {
        return Ok(());
    }
    let data = Directory::open(&proof.root.join("data"), false)?;
    let astb = data.child("astb", true)?;
    let _ledger = Owner::acquire(&astb.path.join("kernel-cells.sqlite3.owner.lock"))?;
    let _kernels = Owner::acquire(&astb.path.join("kernels.owner.lock"))?;
    let lease = proof.lock()?;
    ensure!(proof.record()?.as_ref() == Some(&key), profile::PROOF);
    let manager = ManagedSearxng::open(&proof.root, &web, runtimes(), Duration::ZERO)?;
    ensure!(configuration(&path)? == web, CONFIG);
    let mut live = Live {
        launched: Some((key, lease)),
        ..Live::default()
    };
    manager.0.stop_checked(&config, &mut live, || {
        ensure!(configuration(&path)? == web, CONFIG);
        Ok(())
    })
}
