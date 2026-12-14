use super::{ensure, json, Config, Context, Path, PathBuf, Result, Value, PLUGIN};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs,
    io::{Read, Write},
};
use variant1_host::FileLock;
use variant1_runtime::artifacts::files::{Directory, Stage};

const MARKER: &str = ".variant1-managed";
const ID: &[u8] = b"variant1-grok-peer-adapter-v1";
const RECEIPT: &str = ".variant1-installation.json";
const SCHEMA: &str = "variant1.peer-adapter-install.v1";
const LOCK: &str = ".variant1-peer-install.lock";

#[derive(Clone, PartialEq)]
pub(super) struct Snapshot {
    pub digest: String,
    pub previous: String,
    pub target: Option<PathBuf>,
    bridge_digest: String,
    prior: Option<Value>,
}

pub(super) fn text(path: &Path) -> Result<&str> {
    let s = path.to_str().context("invalid path")?;
    ensure!(path.is_absolute() && s.len()<=4096 && !s.chars().any(|c|
        c.is_control() || matches!(c, '\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')), "invalid path");
    Ok(s)
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(!meta.is_symlink(), "linked adapter");
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn regular(file: &fs::File, executable: bool) -> Result<u64> {
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "invalid file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            (executable || meta.nlink() == 1)
                && meta.mode() & 0o022 == 0
                && (!executable || meta.mode() & 0o111 != 0),
            "untrusted file"
        );
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(meta.len())
}

pub(super) fn executable(path: &Path) -> Result<String> {
    text(path)?;
    let dir = Directory::open(path.parent().context("no executable parent")?, false)?;
    let mut file = dir.read(path.file_name().context("no executable name")?)?;
    let size = regular(&file, true)?;
    ensure!(
        (1..=512 * 1024 * 1024).contains(&size),
        "invalid executable"
    );
    let mut hash = Sha256::new();
    let n = std::io::copy(&mut (&mut file).take(size + 1), &mut hash)?;
    ensure!(
        n == size && regular(&file, true)? == size,
        "executable changed"
    );
    Ok(format!("{:x}", hash.finalize()))
}

fn read(dir: &Directory, name: &str) -> Result<Vec<u8>> {
    let input = dir.read(name)?;
    let n = regular(&input, false)?;
    ensure!(n <= 65536, "metadata too large");
    let mut bytes = vec![];
    input.take(n + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == n, "metadata changed");
    Ok(bytes)
}

pub(super) fn publish(dir: &Directory, name: &str, bytes: &[u8], replace: bool) -> Result<()> {
    let mut stage = Stage::new(dir)?;
    stage.writer().write_all(bytes)?;
    stage.publish(dir, OsStr::new(name), replace)
}

fn manifest() -> Value {
    json!({"name":PLUGIN,"version":"0.3.0",
        "description":"Persistent peer messaging for the current native Grok session, across normal launch and resume."})
}

fn inspect(dir: &Directory, source: bool) -> Result<Value> {
    for entry in fs::read_dir(&dir.path)? {
        let item = entry?;
        let name = item.file_name();
        match name.to_str() {
            Some(MARKER | "plugin.json" | ".mcp.json") => (),
            Some(RECEIPT) if source => (),
            Some("hooks")
                if item.file_type()?.is_dir() && fs::read_dir(item.path())?.next().is_none() => {}
            _ => anyhow::bail!("unmanaged plugin content"),
        }
    }
    ensure!(
        read(dir, MARKER)? == ID
            && serde_json::from_slice::<Value>(&read(dir, "plugin.json")?)? == manifest(),
        "unmanaged plugin"
    );
    let data: Value = serde_json::from_slice(&read(dir, ".mcp.json")?)?;
    let server = &data["mcpServers"][PLUGIN];
    let args = server["args"].as_array().context("invalid arguments")?;
    let start = args.len().checked_sub(7).context("invalid command")?;
    ensure!(
        start <= 1
            && args[start] == "--peer-bridge"
            && args[start + 1] == "--harness"
            && args[start + 2] == "grok"
            && args[start + 3] == "--profile-id"
            && args[start + 5] == "--discovery-dir"
            && server["command"].is_string()
            && data == json!({"mcpServers":{(PLUGIN):{"command":server["command"],"args":args}}}),
        "unrecognized plugin"
    );
    Ok(data)
}

fn define(dir: &Directory, value: &Value, new: bool) -> Result<()> {
    if new {
        publish(dir, MARKER, ID, false)?;
        publish(dir, "plugin.json", &serde_json::to_vec(&manifest())?, false)?;
    }
    publish(dir, ".mcp.json", &serde_json::to_vec(value)?, !new)
}

impl Config {
    pub(super) fn installed(&self, snapshot: &Snapshot, profile: &str) -> bool {
        snapshot.previous == profile
            && snapshot.target.is_some()
            && snapshot.prior.as_ref() == Some(&self.definition(profile))
    }

    pub(super) fn target(&self, target: &Path) -> Result<Directory> {
        text(target)?;
        let root = self.home.join("installed-plugins");
        let relative = target.strip_prefix(&root)?;
        ensure!(
            relative
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
                && relative.components().next().is_some(),
            "invalid plugin directory"
        );
        Directory::open(target, false)
    }

    pub(super) fn snapshot(&self) -> Result<Snapshot> {
        text(&self.home)?;
        text(&self.discovery)?;
        text(&self.source())?;
        Directory::open(&self.discovery, false)?;
        let home = Directory::open(&self.home, false)?;
        let profile = self.profile.canonicalize()?;
        let root = home.path.canonicalize()?;
        ensure!(
            !profile.starts_with(&root) && !root.starts_with(&profile),
            "overlapping profiles"
        );
        let mut state = Snapshot {
            digest: executable(&self.executable)?,
            bridge_digest: executable(&self.bridge)?,
            previous: String::new(),
            target: None,
            prior: None,
        };
        if !exists(&self.home.join("plugins"))? {
            return Ok(state);
        }
        let plugins = home.child("plugins", false)?;
        if !exists(&self.source())? {
            return Ok(state);
        }
        let source = plugins.child(PLUGIN, false)?;
        let data = inspect(&source, true)?;
        let previous = data["mcpServers"][PLUGIN]["args"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .nth(2)
            .and_then(Value::as_str)
            .context("invalid profile")?;
        ensure!(
            previous.len() == 32
                && previous
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "invalid profile"
        );
        if exists(&source.path.join(RECEIPT))? {
            let receipt: Value = serde_json::from_slice(&read(&source, RECEIPT)?)?;
            ensure!(
                receipt["schema"] == SCHEMA && receipt["profile_id"] == previous,
                "profile mismatch"
            );
            let target = PathBuf::from(
                receipt["installed_path"]
                    .as_str()
                    .context("no installation")?,
            );
            ensure!(
                inspect(&self.target(&target)?, false)? == data,
                "plugin copy changed"
            );
            state.target = Some(target);
        }
        state.previous = previous.into();
        state.prior = Some(data);
        Ok(state)
    }

    pub(super) fn lock(&self) -> Result<FileLock> {
        let plugins = Directory::open(&self.home, false)?.child("plugins", true)?;
        if !exists(&plugins.path.join(LOCK))? {
            publish(&plugins, LOCK, &[], false)?;
        }
        let file = plugins.read(LOCK)?;
        regular(&file, false)?;
        Ok(FileLock::acquire(file)?)
    }

    pub(super) fn definition(&self, profile: &str) -> Value {
        json!({"mcpServers":{(PLUGIN):{"command":self.bridge,
            "args":["--peer-bridge","--harness","grok","--profile-id",profile,"--discovery-dir",self.discovery]}}})
    }

    pub(super) fn create_source(&self, data: &Value) -> Result<()> {
        let options = fs::DirBuilder::new();
        #[cfg(unix)]
        let options = {
            use std::os::unix::fs::DirBuilderExt;
            let mut options = options;
            options.mode(0o700);
            options
        };
        options.create(self.source())?;
        define(&Directory::open(&self.source(), false)?, data, true)
    }

    pub(super) fn update(&self, target: &Path, previous: &Snapshot, data: &Value) -> Result<()> {
        let source = Directory::open(&self.source(), false)?;
        let installed = self.target(target)?;
        let expected = previous.prior.as_ref().unwrap_or(data);
        ensure!(
            inspect(&source, true)? == *expected && inspect(&installed, false)? == *expected,
            "unverified plugin"
        );
        if expected != data {
            define(&source, data, false)?;
            define(&installed, data, false)?;
        }
        Ok(())
    }

    pub(super) fn receipt(&self, target: &Path, profile: &str, data: &Value) -> Result<()> {
        let source = Directory::open(&self.source(), false)?;
        ensure!(
            inspect(&source, true)? == *data && inspect(&self.target(target)?, false)? == *data,
            "changed plugin"
        );
        let proof = json!({"schema":SCHEMA,"profile_id":profile,"installed_path":target});
        publish(&source, RECEIPT, &serde_json::to_vec(&proof)?, true)
    }
}
