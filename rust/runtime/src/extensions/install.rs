use super::{
    catalog,
    manifest::Manifest,
    source::{check, Snapshot},
    store::{activate, event, now, stable},
    Extensions,
};
use crate::artifacts::files::Directory;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use semver::Version;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use variant1_execution_hosts::{
    bounded::{run_bounded, Limits},
    SpawnSpec, Transport,
};

impl Extensions {
    pub fn with_python(mut self, python: impl AsRef<Path>) -> Result<Self> {
        let python = python.as_ref();
        ensure!(
            python.is_absolute() && python.is_file() && python.to_str().is_some(),
            "extension Python must be an absolute executable path"
        );
        self.python = Some(python.to_owned());
        Ok(self)
    }

    fn python_command(
        &self,
        cwd: &Path,
        arguments: Vec<String>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String> {
        let python = self
            .python
            .as_ref()
            .context("extension requires a configured Python interpreter")?;
        let mut argv = vec![python.display().to_string(), "-I".into(), "-B".into()];
        argv.extend(arguments);
        let spec = SpawnSpec {
            argv,
            cwd: cwd.display().to_string(),
            shell: false,
            transport: Transport::Pipe,
            env: variant1_execution_hosts::inherited_environment().collect(),
            cols: 80,
            rows: 24,
        };
        let result = run_bounded(
            spec,
            &[],
            &Limits {
                timeout: Duration::from_secs(180),
                max_stdout_bytes: 8 << 20,
                max_stderr_bytes: 8 << 20,
                terminate_on_overflow: true,
            },
            cancelled,
        )?;
        ensure!(!result.cancelled, "extension operation cancelled");
        ensure!(
            !result.timed_out,
            "extension environment installation timed out"
        );
        ensure!(
            !result.output_limit_exceeded(),
            "extension environment output exceeded 8 MiB"
        );
        if result.returncode != 0 {
            let stderr = String::from_utf8_lossy(&result.stderr);
            bail!(
                "extension environment command failed: {}",
                stderr.chars().take(4000).collect::<String>()
            );
        }
        Ok(String::from_utf8_lossy(&result.stdout).into_owned())
    }

    fn prepare(&self, path: &Path, cancelled: &dyn Fn() -> bool) -> Result<(Snapshot, Manifest)> {
        let snapshot = Snapshot::read(path, cancelled)?;
        let manifest = Manifest::read(path, &snapshot)?;
        manifest.check(&self.version, || {
            let text = self.python_command(
                path,
                vec![
                    "-c".into(),
                    "import sys;print('.'.join(map(str,sys.version_info[:3])))".into(),
                ],
                cancelled,
            )?;
            Ok(Version::parse(text.trim())?)
        })?;
        Ok((snapshot, manifest))
    }

    fn build(
        &self,
        source: &Path,
        environment: &Path,
        manifest: &Manifest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let lock = ["requirements.lock", "requirements.txt"]
            .into_iter()
            .map(|n| source.join(n))
            .find(|path| path.is_file());
        if lock.is_none() && manifest.raw["entrypoints"]["python"].is_null() {
            return Ok(json!({"mode":"source_only"}));
        }
        Directory::open(environment, true)?;
        let mut args = vec![
            "-m".into(),
            "pip".into(),
            "install".into(),
            "--disable-pip-version-check".into(),
            "--target".into(),
            environment.display().to_string(),
        ];
        if let Some(path) = lock {
            args.push("--requirement".into());
            args.push(path.display().to_string());
            if path.ends_with("requirements.lock") {
                args.push("--require-hashes".into());
            }
        } else if source.join("pyproject.toml").is_file() || source.join("setup.py").is_file() {
            args.push(source.display().to_string());
        } else {
            return Ok(json!({"mode":"source_only","command":[],"stdout":""}));
        }
        let log = self.python_command(source, args, cancelled)?;
        let log = log
            .chars()
            .skip(log.chars().count().saturating_sub(2000))
            .collect::<String>();
        Ok(
            json!({"mode":"isolated_target","command":["python","-m","pip","install","--target","<isolated>"],"stdout":log}),
        )
    }

    pub fn install(
        &self,
        path: impl AsRef<Path>,
        enable: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        self.install_checked(path.as_ref(), enable, cancelled, None, false)
    }

    pub fn update(&self, path: impl AsRef<Path>, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        self.install_checked(path.as_ref(), true, cancelled, None, true)
    }

    fn install_source(&self, path: &Path) -> Result<PathBuf> {
        let source = Directory::open(path, false)?.path;
        ensure!(
            !self.root.starts_with(&source),
            "extension source contains its destination"
        );
        Ok(source)
    }

    pub fn source_identity(&self, path: &Path) -> Result<Value> {
        let source = self.install_source(path)?;
        let (snapshot, manifest) = self.prepare(&source, &|| false)?;
        Ok(json!({
            "package_id": manifest.id,
            "version": manifest.version.to_string(),
            "package_digest": snapshot.digest
        }))
    }

    pub fn install_checked(
        &self,
        path: &Path,
        enable: bool,
        cancelled: &dyn Fn() -> bool,
        expected: Option<&str>,
        update: bool,
    ) -> Result<Value> {
        self.install_selected(path, enable, cancelled, expected, update, None)
    }

    fn install_selected(
        &self,
        path: &Path,
        enable: bool,
        cancelled: &dyn Fn() -> bool,
        expected: Option<&str>,
        update: bool,
        mount: Option<(&str, &str)>,
    ) -> Result<Value> {
        let source = self.install_source(path)?;
        let (snapshot, manifest) = self.prepare(&source, cancelled)?;
        let hash = &snapshot.digest;
        ensure!(
            expected.is_none_or(|e| e == hash),
            "extension source changed during staging"
        );
        let id = &manifest.id;
        let version = manifest.version.to_string();
        ensure!(
            mount.is_none_or(|(_, selected)| selected == id),
            "developer mount package changed"
        );
        let consume_mount = |db: &rusqlite::Connection| -> Result<()> {
            if let Some((chat, _)) = mount {
                let removed = db.execute(
                    "DELETE FROM extension_dev_mount_v2
                     WHERE chat_id=? AND package_id=? AND source_digest=? AND source_path=?",
                    params![chat, id, hash, source.display().to_string()],
                )?;
                ensure!(removed == 1, "developer mount changed during promotion");
            }
            Ok(())
        };
        let current = |db: &rusqlite::Connection| -> Result<Option<String>> {
            if update {
                let previous:Option<String>=db.query_row("SELECT p.version FROM extension_package_v2 p LEFT JOIN extension_activation_v2 a
                 ON p.package_digest=a.package_digest WHERE p.package_id=? ORDER BY (a.package_digest IS NOT NULL) DESC,p.installed_at DESC,p.version DESC LIMIT 1",[id],|row|row.get(0)).optional()?;
                if let Some(prior) = previous {
                    ensure!(
                        manifest.version > Version::parse(&prior)?,
                        "update version must be newer than the active version"
                    );
                }
            }
            let prior:Option<String>=db.query_row("SELECT package_digest FROM extension_package_v2 WHERE package_id=? AND version=?",params![id,version],|row|row.get(0)).optional()?;
            ensure!(
                prior.as_ref().is_none_or(|prev| prev == hash),
                "package version is immutable and already has a different digest"
            );
            Ok(prior)
        };
        check(cancelled)?;
        if current(&catalog::connect(&self.root, false)?)?.is_some() {
            if enable {
                self.transaction(|db| {
                    check(cancelled)?;
                    consume_mount(db)?;
                    activate(db, id, hash)?;
                    check(cancelled)
                })?;
            }
            return self.inspect(id, "", hash);
        }
        let packages = Directory::open(&self.root.join("packages"), true)?;
        let root = packages.path.join(hash);
        let stage = tempfile::Builder::new()
            .prefix("extension-")
            .tempdir_in(&self.root)?;
        let staged = stage.path().join(hash);
        let copy = staged.join("source");
        snapshot.copy_to(&source, &copy, cancelled)?;
        ensure!(
            Snapshot::read(&copy, cancelled)?.digest == *hash
                && Snapshot::read(&source, cancelled)?.digest == *hash,
            "extension source changed during staging"
        );
        let build = self.build(&copy, &staged.join("environment"), &manifest, cancelled)?;
        let environment = root.join("environment");
        let published = root.join("source");
        let worker = json!({"schema":"variant1.extension-worker.v2","python":self.python,
            "launcher":"same_variant1_backend","protocol":"variant1.extension-worker.protocol.v1",
            "module":manifest.raw["entrypoints"]["python"]["module"],
            "environment":environment,"source":published,"import_paths":[environment,published.join("python"),published],
            "out_of_process":true,"build":build});
        self.transaction(|db| {
            check(cancelled)?;
            consume_mount(db)?;
            if current(db)?.is_some() {
                if enable {
                    activate(db, id, hash)?;
                }
                return check(cancelled);
            }
            db.execute(
                "INSERT INTO extension_package_v2 VALUES(?,?,?,?,?,?,?,?,?,'ready',?)",
                params![
                    id,
                    version,
                    hash,
                    manifest.name,
                    stable(&manifest.raw)?,
                    stable(&Value::Array(snapshot.rows.clone()))?,
                    published.display().to_string(),
                    environment.display().to_string(),
                    stable(&worker)?,
                    now()
                ],
            )?;
            for row in &manifest.contributions {
                db.execute(
                    "INSERT INTO extension_contribution_v2 VALUES(?,?,?,?,?)",
                    params![
                        hash,
                        row["kind"].as_str(),
                        row["id"].as_str(),
                        stable(&row["descriptor"])?,
                        row["descriptor_digest"].as_str()
                    ],
                )?;
            }
            if enable {
                activate(db, id, hash)?;
            }
            event(
                db,
                "package.installed",
                id,
                hash,
                json!({"version":version,"activated":enable}),
            )?;
            ensure!(
                Snapshot::read(&copy, cancelled)?.digest == *hash,
                "extension source changed during build"
            );
            check(cancelled)?;
            ensure!(
                !root.try_exists()?,
                "extension destination already exists without a catalog entry"
            );
            fs::rename(&staged, &root)?;
            let verify = || -> Result<()> {
                #[cfg(unix)]
                packages.fd.sync_all()?;
                ensure!(
                    Snapshot::read(&published, cancelled)?.digest == *hash,
                    "published extension digest changed"
                );
                check(cancelled)
            };
            if let Err(error) = verify() {
                fs::rename(&root, &staged).context("failed to undo extension publication")?;
                return Err(error);
            }
            Ok(())
        })?;
        self.inspect(id, "", hash)
    }

    pub fn dev_mount(&self, path: impl AsRef<Path>, chat: &str) -> Result<Value> {
        ensure!(!chat.trim().is_empty(), "developer mount requires chat_id");
        let root = Directory::open(path.as_ref(), false)?.path;
        let (snapshot, manifest) = self.prepare(&root, &|| false)?;
        self.transaction(|db| {
            db.execute(
                "INSERT OR REPLACE INTO extension_dev_mount_v2 VALUES(?,?,?,?,?,?)",
                params![
                    chat,
                    manifest.id,
                    root.display().to_string(),
                    snapshot.digest,
                    stable(&manifest.raw)?,
                    now()
                ],
            )?;
            Ok(())
        })?;
        Ok(
            json!({"schema":"variant1.extension-dev-mount.v1","chat_id":chat,"package_id":manifest.id,
            "source_path":root,"source_digest":snapshot.digest,"immutable":false,"chat_local":true}),
        )
    }

    pub fn promote_dev_mount(
        &self,
        chat: &str,
        id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let (root, digest) = self
            .dev_path(id, chat)?
            .context("developer mount is unavailable")?;
        self.install_selected(
            &root,
            true,
            cancelled,
            Some(&digest),
            false,
            Some((chat, id)),
        )
    }

    pub fn dev_mount_digest(&self, chat: &str, id: &str) -> Result<String> {
        let (root, digest) = self
            .dev_path(id, chat)?
            .context("developer mount is unavailable")?;
        let identity = self.source_identity(&root)?;
        ensure!(
            identity["package_id"] == id && identity["package_digest"] == digest,
            "developer mount changed; validate and mount it again"
        );
        Ok(digest)
    }

    pub fn promote_dev_mount_checked(
        &self,
        chat: &str,
        id: &str,
        digest: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let (root, stored) = self
            .dev_path(id, chat)?
            .context("developer mount is unavailable")?;
        ensure!(stored == digest, "developer mount changed since approval");
        self.install_selected(
            &root,
            true,
            cancelled,
            Some(digest),
            false,
            Some((chat, id)),
        )
    }
}
