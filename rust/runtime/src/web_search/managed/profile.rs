use super::*;
use crate::artifacts::files::{regular_or_missing, Directory, Stage};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};

const SETTINGS: &str = "Check the private SearXNG settings directory.";
pub(super) const PROOF: &str =
    "The managed SearXNG container ownership record could not be verified.";
pub(super) const MISMATCH: &str =
    "The recorded SearXNG container does not match the configured image, mount or endpoint.";

pub(super) struct Profile {
    pub root: PathBuf,
    pub label: String,
}

pub(super) struct Lease(File);

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Key {
    pub kind: &'static str,
    pub cid: String,
}

pub(super) fn secret() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(SETTINGS))?;
    Ok(format!("{:032x}", u128::from_ne_bytes(bytes)))
}

fn local_path(path: &Path) -> Result<String> {
    let value = path.to_str().context(SETTINGS)?;
    #[cfg(windows)]
    let value = value
        .trim_start_matches(r"\\?\")
        .replace('/', r"\")
        .to_lowercase();
    Ok(value.to_owned())
}

fn check_file(file: &File) -> Result<()> {
    let meta = file.metadata()?;
    ensure!(meta.is_file(), PROOF);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, PROOF);
    }
    Ok(())
}

impl Profile {
    pub fn new(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), SETTINGS);
        let root = Directory::open(path, false).context(SETTINGS)?.path;
        let label = format!("{:x}", Sha256::digest(local_path(&root)?.as_bytes()));
        Ok(Self { root, label })
    }

    fn records(&self) -> PathBuf {
        self.root.join("data/searxng")
    }

    pub fn lock(&self) -> Result<Arc<Lease>> {
        let dir = Directory::open(&self.records(), true).context(PROOF)?;
        let path = dir.path.join("owner.lock");
        regular_or_missing(&path).context(PROOF)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x0020_0000);
        }
        let file = options.open(path).context(PROOF)?;
        check_file(&file).context(PROOF)?;
        file.try_lock()
            .context("Another host controls the managed SearXNG container.")?;
        Ok(Arc::new(Lease(file)))
    }

    pub fn record(&self) -> Result<Option<Key>> {
        let root = self.records();
        if !root.try_exists().context(PROOF)? {
            return Ok(None);
        }
        let dir = Directory::open(&root, false).context(PROOF)?;
        let mut result = None;
        for kind in ["docker", "podman"] {
            let name = format!("{kind}.cid");
            if !regular_or_missing(&root.join(&name)).context(PROOF)? {
                continue;
            }
            ensure!(
                result.is_none(),
                "Reconcile the multiple SearXNG container records before starting or stopping."
            );
            let file = dir.read(name).context(PROOF)?;
            check_file(&file).context(PROOF)?;
            let mut text = String::new();
            file.take(67).read_to_string(&mut text).context(PROOF)?;
            let id = text
                .strip_suffix("\r\n")
                .or_else(|| text.strip_suffix('\n'))
                .unwrap_or(&text);
            ensure!(config::full_id(id), PROOF);
            result = Some(Key {
                kind,
                cid: id.into(),
            });
        }
        Ok(result)
    }

    pub fn inspect(&self, runtime: &Runtime, key: &Key, cancel: &Cancellation) -> Result<Value> {
        ensure!(
            self.record()?.as_ref() == Some(key) && runtime.kind == key.kind,
            PROOF
        );
        let row=runtime.inspect(&key.cid,cancel)?.context("The recorded container is missing. Reconcile the SearXNG ownership record before starting.")?;
        let labels = &row["Config"]["Labels"];
        ensure!(
            runtime::id(&row)? == key.cid
                && labels["com.variant1.managed"] == "searxng"
                && labels["com.variant1.profile"] == self.label
                && self.record()?.as_ref() == Some(key),
            PROOF
        );
        Ok(row)
    }

    fn settings(&self, create: bool) -> Result<String> {
        let dir = Directory::open(&self.root.join("config/searxng"), create).context(SETTINGS)?;
        let name = "settings.yml";
        if regular_or_missing(&dir.path.join(name)).context(SETTINGS)? {
            check_file(&dir.read(name).context(SETTINGS)?).context(SETTINGS)?;
        } else {
            ensure!(create, SETTINGS);
            let mut stage = Stage::new(&dir).context(SETTINGS)?;
            write!(stage.writer(),"use_default_settings: true\nserver:\n  secret_key: \"{}\"\n  limiter: false\n  image_proxy: false\nsearch:\n  formats:\n    - html\n    - json\n",secret()?).context(SETTINGS)?;
            stage
                .publish(&dir, name.as_ref(), false)
                .context(SETTINGS)?;
        }
        let path = local_path(&dir.path)?;
        ensure!(
            !path.contains([',', '"']) && !path.chars().any(char::is_control),
            SETTINGS
        );
        Ok(path)
    }

    pub fn matches(&self, row: &Value, cfg: &Config, image: &str) -> Result<()> {
        let actual = row["Image"].as_str().context(MISMATCH)?;
        let bare = |s: &str| s.strip_prefix("sha256:").unwrap_or(s).to_owned();
        let host = &row["HostConfig"];
        ensure!(
            row["Name"]
                .as_str()
                .is_some_and(|name| name.trim_start_matches('/') == cfg.name)
                && bare(image) == bare(actual)
                && host["Privileged"] != true
                && host["NetworkMode"] != "host"
                && host["PortBindings"]
                    .as_object()
                    .is_some_and(|m| m.len() == 1),
            MISMATCH
        );
        let ports = host["PortBindings"]["8080/tcp"]
            .as_array()
            .context(MISMATCH)?;
        ensure!(
            ports.len() == 1
                && ports[0]["HostIp"] == cfg.host
                && ports[0]["HostPort"]
                    .as_str()
                    .and_then(|s| s.parse::<u16>().ok())
                    == Some(cfg.port),
            MISMATCH
        );
        let mounts = row["Mounts"].as_array().context(MISMATCH)?;
        let mut settings = None;
        for mount in mounts {
            if mount["Type"] == "volume" && mount["Destination"] == "/var/cache/searxng" {
                continue;
            }
            ensure!(
                settings.is_none()
                    && mount["Type"] == "bind"
                    && mount["Destination"] == "/etc/searxng",
                MISMATCH
            );
            settings = Some(local_path(Path::new(
                mount["Source"].as_str().context(MISMATCH)?,
            ))?);
        }
        ensure!(
            settings.context(MISMATCH)? == self.settings(false)?,
            MISMATCH
        );
        Ok(())
    }

    pub fn run(
        &self,
        runtime: &Runtime,
        cfg: &Config,
        image: &str,
        token: &str,
        cancel: &Cancellation,
    ) -> Result<()> {
        let socket = cfg.local.context(MISMATCH)?;
        let cidfile = self.records().join(format!("{}.cid", runtime.kind));
        let mount = self.settings(true)?;
        ensure!(
            self.record()?.is_none()
                && matches!(fs::symlink_metadata(&cidfile),Err(e) if e.kind()==std::io::ErrorKind::NotFound),
            PROOF
        );
        let result = runtime.invoke(
            &[
                "run",
                "-d",
                "--pull=never",
                "--cidfile",
                cidfile.to_str().context(PROOF)?,
                "--name",
                &cfg.name,
                "--label",
                "com.variant1.managed=searxng",
                "--label",
                &format!("com.variant1.profile={}", self.label),
                "--label",
                &format!("com.variant1.launch={token}"),
                "-p",
                &format!("{socket}:8080"),
                "--mount",
                &format!("type=bind,source={mount},target=/etc/searxng,readonly"),
                "-e",
                &format!("SEARXNG_BASE_URL={}/", cfg.base()),
                "--restart",
                "no",
                image,
            ],
            30,
            cancel,
        )?;
        ensure!(
            result.returncode == 0,
            "The local runtime could not create SearXNG with the installed image."
        );
        Ok(())
    }
}
