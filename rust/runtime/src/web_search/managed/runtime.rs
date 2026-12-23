use super::*;
use std::collections::BTreeMap;
use std::fs;
use std::time::SystemTime;
use variant1_execution_hosts::{
    bounded::{run_bounded, BoundedResult, Limits},
    SpawnSpec, Transport,
};

const FAILED: &str = "The local container runtime command failed.";
const INVALID: &str = "The local runtime returned incomplete container information.";

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    file: (u64, u64),
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    #[cfg(unix)]
    if meta.permissions().mode() & 0o111 == 0 || meta.permissions().mode() & 0o002 != 0 {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    Some(Stamp {
        size: meta.len(),
        modified: meta.modified().ok()?,
        #[cfg(unix)]
        file: (meta.dev(), meta.ino()),
    })
}

#[derive(Clone)]
pub(super) struct Runtime {
    pub kind: &'static str,
    path: PathBuf,
    stamp: Stamp,
    endpoint: Option<String>,
}

fn docker_endpoint() -> String {
    #[cfg(windows)]
    {
        "npipe:////./pipe/docker_engine".to_owned()
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        let system = Path::new("/var/run/docker.sock");
        if !system.exists() {
            if let Some(home) = std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            {
                let socket = home.join(if cfg!(target_os = "macos") {
                    ".docker/run/docker.sock"
                } else {
                    ".docker/desktop/docker.sock"
                });
                if socket
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_socket())
                {
                    return format!("unix://{}", socket.display());
                }
            }
        }
        "unix:///var/run/docker.sock".to_owned()
    }
}

pub(super) fn discover() -> Vec<Runtime> {
    #[cfg(unix)]
    let roots = [
        "/Applications/Docker.app/Contents/Resources/bin",
        "/usr/bin",
        "/usr/local/bin",
        "/opt/homebrew/bin",
    ]
    .map(PathBuf::from);
    #[cfg(windows)]
    let roots = [PathBuf::from(
        r"C:\Program Files\Docker\Docker\resources\bin",
    )];
    let mut found = Vec::new();
    for kind in ["docker", "podman"] {
        if kind == "podman" && !cfg!(target_os = "linux") {
            continue;
        }
        for dir in &roots {
            let candidate = dir.join(format!("{kind}{}", std::env::consts::EXE_SUFFIX));
            let Ok(path) = candidate.canonicalize() else {
                continue;
            };
            #[cfg(unix)]
            if !roots.iter().any(|root| path.starts_with(root))
                && !path.starts_with("/opt/homebrew/Cellar")
                && !path.starts_with("/usr/local/Cellar")
            {
                continue;
            }
            if let Some(runtime) =
                Runtime::pin(kind, path, (kind == "docker").then(docker_endpoint))
            {
                found.push(runtime);
                break;
            }
        }
    }
    found
}

fn item(bytes: &[u8]) -> Result<Value> {
    let mut rows: Value = variant1_kernel_supervisor::bridge::parse_payload(bytes)
        .map_err(|_| anyhow::anyhow!(INVALID))?;
    ensure!(
        rows.as_array()
            .is_some_and(|rows| rows.len() == 1 && rows[0].is_object()),
        INVALID
    );
    Ok(rows[0].take())
}

pub(super) fn id(row: &Value) -> Result<&str> {
    let id = row["Id"]
        .as_str()
        .or_else(|| row["ID"].as_str())
        .context(INVALID)?;
    ensure!(
        row.get("ID").is_none_or(|v| v == id) && row.get("Id").is_none_or(|v| v == id),
        INVALID
    );
    Ok(id)
}

impl Runtime {
    pub(super) fn pin(kind: &'static str, path: PathBuf, endpoint: Option<String>) -> Option<Self> {
        let stamp = stamp(&path)?;
        Some(Self {
            kind,
            path,
            stamp,
            endpoint,
        })
    }

    pub fn invoke(
        &self,
        args: &[&str],
        seconds: u64,
        cancel: &Cancellation,
    ) -> Result<BoundedResult> {
        ensure!(!cancel.is_cancelled(), CANCELLED);
        ensure!(
            stamp(&self.path).as_ref() == Some(&self.stamp),
            "Local container runtime changed. Restart VARIANT-1 before continuing."
        );
        let private = tempfile::Builder::new()
            .prefix("variant1-search-")
            .tempdir()
            .context(FAILED)?;
        let temp = private.path().to_str().context(FAILED)?;
        let mut argv = vec![self.path.to_str().context(FAILED)?.to_owned()];
        let mut env = BTreeMap::from([
            ("LANG".to_owned(), "C".to_owned()),
            ("HOME".to_owned(), temp.to_owned()),
            ("DOCKER_CONFIG".to_owned(), temp.to_owned()),
        ]);
        #[cfg(windows)]
        {
            let root = std::env::var("SystemRoot").context(FAILED)?;
            env.insert("SystemRoot".into(), root.clone());
            env.insert("WINDIR".into(), root);
            for name in ["TEMP", "TMP", "USERPROFILE"] {
                env.insert(name.to_owned(), temp.into());
            }
        }
        #[cfg(unix)]
        env.insert("PATH".into(), "/usr/bin:/bin".into());
        if let Some(socket) = &self.endpoint {
            argv.extend(["--host".into(), socket.clone()]);
        } else {
            ensure!(self.kind == "podman", FAILED);
            argv.push("--remote=false".into());
            for name in ["HOME", "XDG_RUNTIME_DIR"] {
                if let Some(path) = std::env::var(name)
                    .ok()
                    .filter(|v| Path::new(v).is_absolute())
                {
                    env.insert(name.into(), path);
                }
            }
            let auth = private.path().join("auth.json");
            fs::write(&auth, br#"{"auths":{}}"#).context(FAILED)?;
            env.insert(
                "REGISTRY_AUTH_FILE".into(),
                auth.to_str().context(FAILED)?.into(),
            );
        }
        argv.extend(args.iter().copied().map(str::to_owned));
        let spec = SpawnSpec {
            argv,
            cwd: temp.to_owned(),
            env,
            shell: false,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        };
        let response = run_bounded(
            spec,
            &[],
            &Limits {
                timeout: Duration::from_secs(seconds),
                max_stdout_bytes: 1 << 20,
                max_stderr_bytes: 64 << 10,
                terminate_on_overflow: true,
            },
            || cancel.is_cancelled(),
        )
        .context(FAILED)?;
        ensure!(!response.cancelled, CANCELLED);
        ensure!(
            !response.timed_out,
            "The local container command timed out."
        );
        ensure!(
            !response.output_limit_exceeded(),
            "The local container runtime response exceeded its limit."
        );
        Ok(response)
    }

    pub fn inspect(&self, value: &str, cancel: &Cancellation) -> Result<Option<Value>> {
        let response = self.invoke(&["container", "inspect", "--", value], 5, cancel)?;
        if response.returncode != 0 {
            let err = String::from_utf8_lossy(&response.stderr).to_ascii_lowercase();
            ensure!(
                ["no such container", "no such object", "no container with"]
                    .iter()
                    .any(|part| err.contains(part)),
                "The local runtime could not confirm the container identity."
            );
            return Ok(None);
        }
        let row = item(&response.stdout)?;
        ensure!(
            config::full_id(id(&row)?) && row["State"]["Running"].is_boolean(),
            INVALID
        );
        Ok(Some(row))
    }

    pub fn image(&self, image: &str, cancel: &Cancellation) -> Result<String> {
        let response = self.invoke(&["image", "inspect", "--", image], 8, cancel)?;
        ensure!(
            response.returncode == 0,
            "The configured SearXNG image is not installed locally. Install it before starting."
        );
        let row = item(&response.stdout)?;
        let hash = id(&row)?;
        ensure!(
            config::full_id(hash.strip_prefix("sha256:").unwrap_or(hash)),
            INVALID
        );
        Ok(hash.to_owned())
    }
}
