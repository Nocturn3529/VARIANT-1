use super::Extensions;
use crate::artifacts::files::Directory;
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use variant1_execution_hosts::{SpawnSpec, Transport};

pub(super) struct Gate {
    path: PathBuf,
    token: String,
    _base: TempDir,
}

impl Gate {
    fn prepare(root: &Path, env: &mut BTreeMap<String, String>) -> Result<Self> {
        let root = Directory::open(&root.join("workers"), true)?;
        let base = tempfile::Builder::new()
            .prefix("boot-")
            .tempdir_in(root.path)?;
        let path = base.path().join("ready");
        let mut random = [0u8; 32];
        getrandom::fill(&mut random)
            .map_err(|_| anyhow::anyhow!("worker gate entropy unavailable"))?;
        let token = super::sha(&random);
        env.insert(
            "VARIANT1_KERNEL_GATE_FILE".into(),
            path.to_str().context("invalid gate path")?.into(),
        );
        env.insert("VARIANT1_KERNEL_GATE_TOKEN".into(), token.clone());
        env.insert("VARIANT1_KERNEL_GATE_TIMEOUT_S".into(), "30".into());
        Ok(Self {
            path,
            token,
            _base: base,
        })
    }

    pub fn release(&self) -> io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&self.path)?.write_all(self.token.as_bytes())
    }
}

pub(super) enum Action<'a> {
    Version,
    Install(Vec<String>),
    Plugin(&'a Path),
}

impl Extensions {
    pub fn with_worker(mut self, path: impl AsRef<Path>) -> Result<Self> {
        self = self.with_python(path)?;
        self.packaged = true;
        Ok(self)
    }

    pub(super) fn launch(
        &self,
        cwd: &Path,
        action: Action<'_>,
    ) -> Result<(SpawnSpec, Option<Gate>)> {
        let program = self
            .python
            .as_ref()
            .context("extension requires a configured Python interpreter")?;
        let mut argv = vec![program
            .to_str()
            .context("invalid extension executable path")?
            .to_owned()];
        let mut env: BTreeMap<String, String> = variant1_execution_hosts::inherited_environment()
            .filter(|(key, _)| {
                let key = key.to_ascii_uppercase();
                !(key.starts_with("VARIANT1_KERNEL_")
                    || key.starts_with("_PYI_")
                    || matches!(
                        key.as_str(),
                        "PYTHONHOME" | "PYTHONPATH" | "VIRTUAL_ENV" | "PYTHONUSERBASE"
                    )
                    || ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"]
                        .iter()
                        .any(|marker| key.contains(marker)))
            })
            .collect();
        if self.packaged {
            env.insert("PYINSTALLER_RESET_ENVIRONMENT".into(), "1".into());
        } else {
            argv.extend(["-I".into(), "-B".into()]);
        }
        let gate = if self.packaged && !matches!(action, Action::Version) {
            Some(Gate::prepare(&self.root, &mut env)?)
        } else {
            None
        };
        match action {
            Action::Version if self.packaged => argv.push("--python-version".into()),
            Action::Version => argv.extend([
                "-c".into(),
                "import sys;print('.'.join(map(str,sys.version_info[:3])))".into(),
            ]),
            Action::Install(args) => {
                if self.packaged {
                    argv.push("--extension-install".into());
                } else {
                    argv.extend(["-m".into(), "pip".into()]);
                }
                argv.extend(args);
            }
            Action::Plugin(config) => {
                if self.packaged {
                    argv.push("--extension-worker".into());
                } else {
                    argv.extend([
                        "-u".into(),
                        "-c".into(),
                        BOOT.into(),
                        SOURCE.into(),
                        ENTRY.into(),
                    ]);
                }
                argv.extend([
                    "--config".into(),
                    config
                        .to_str()
                        .context("invalid extension config path")?
                        .to_owned(),
                ]);
            }
        }
        ensure!(
            cwd.is_absolute() && cwd.is_dir(),
            "extension source unavailable"
        );
        Ok((
            SpawnSpec {
                argv,
                env,
                cwd: cwd
                    .to_str()
                    .context("invalid extension source path")?
                    .to_owned(),
                shell: false,
                transport: Transport::Pipe,
                cols: 80,
                rows: 24,
            },
            gate,
        ))
    }
}

const SOURCE: &str = include_str!("../../../../backend/extensions/source_manifest.py");
const ENTRY: &str = include_str!("../../../../backend/extensions/worker_entry.py");
const BOOT:&str="import sys, types\nmanifest = sys.modules['source_manifest'] = types.ModuleType('source_manifest')\nexec(compile(sys.argv.pop(1), 'source_manifest.py', 'exec'), manifest.__dict__)\nexec(compile(sys.argv.pop(1), 'worker_entry.py', 'exec'))";
