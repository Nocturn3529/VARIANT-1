use super::{entry, installed, manifest};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    env,
    ffi::OsString,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
use variant1_runtime::artifacts::files::Directory;

const FORMAT: &str = "variant1.installation-check.v1";

macro_rules! resources {
    ($($name:literal),+ $(,)?) => {
        &[$(($name, include_bytes!(concat!("../../../../", $name)).as_slice())),+]
    }
}

const RESOURCES: &[(&str, &[u8])] = resources!(
    "config/TOOLS.md",
    "config/llm_config.default.json",
    "config/messaging.default.json",
    "config/prompts/subagent.txt",
    "config/searxng/settings.yml",
    "config/tools.default.json",
    "LICENSE",
    "THIRD_PARTY_NOTICES.md",
);

fn desktop(root: &Path) -> Result<PathBuf> {
    let location = if cfg!(target_os = "macos") {
        ensure!(root.ends_with("Contents/Resources"), "app layout");
        let contents = root.parent().context("app contents")?;
        entry(&contents.join("Info.plist"), false, false)?;
        entry(&root.join("icon.icns"), false, false)?;
        contents.join("MacOS")
    } else {
        root.to_owned()
    };
    entry(&location, true, false)?;
    Ok(location.join(format!("variant1-desktop{}", env::consts::EXE_SUFFIX)))
}

fn executable(path: &Path) -> Result<String> {
    entry(path, false, true)?;
    let (digest, size) =
        manifest::hash_file(File::open(path)?, 2 * 1024 * 1024 * 1024, &mut [0; 65536])?;
    ensure!(size > 0, "empty executable");
    Ok(digest)
}

fn inspect(expected: Option<&str>, step: &mut &'static str) -> Result<Value> {
    *step = "installation_unavailable";
    let host = env::current_exe()?.canonicalize()?;
    let bin = host.parent().context("bin")?;
    ensure!(bin.ends_with("bin"), "installation layout");
    let root = bin.parent().context("app root")?;
    let ui = desktop(root)?;
    let package: Value = serde_json::from_str(include_str!("../../../../package.json"))?;
    let version = package["version"].as_str().context("application version")?;
    *step = "desktop_unverified";
    let desktop_hash = executable(&ui)?;
    ensure!(
        expected.is_none_or(|digest| digest == desktop_hash),
        "desktop mismatch"
    );
    *step = "resources_unverified";
    for (name, contents) in RESOURCES {
        let path = root.join(name);
        let dir = Directory::open(path.parent().context("resource parent")?, false)?;
        let file = dir.read(path.file_name().context("resource name")?)?;
        let mut bytes = Vec::new();
        file.take(contents.len() as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes == *contents, "resource mismatch");
    }
    *step = "runtime_unverified";
    let (_, proof) = installed(root, version)?;
    let host_hash = executable(&host)?;
    Ok(json!({
        "schema":FORMAT, "status":if expected.is_some() {"ok"} else {"review"},
        "platform":env::consts::OS, "arch":env::consts::ARCH, "version":version,
        "desktop_verified":expected.is_some(),"desktop_sha256":desktop_hash,
        "host_sha256":host_hash,"worker_sha256":proof.worker,"runtime_sha256":proof.runtime,
        "worker_contract_sha256":env!("VARIANT1_WORKER_CONTRACT"),"resources":RESOURCES.len()
    }))
}

pub(crate) fn command(args: &[OsString]) -> i32 {
    let digest = match args {
        [] => None,
        [option, value] if option == "--desktop-sha256" => {
            let Some(digest) = value.to_str().filter(|v| {
                v.len() == 64
                    && v.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }) else {
                return 2;
            };
            Some(digest)
        }
        _ => return 2,
    };
    let mut step = "";
    let result = inspect(digest, &mut step);
    let code = i32::from(result.is_err());
    let report =
        result.unwrap_or_else(|_| json!({"schema":FORMAT,"status":"blocked","reason":step}));
    println!("{report}");
    code
}
