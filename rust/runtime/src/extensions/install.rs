use super::launch::Action;
use super::{
    catalog, legacy,
    manifest::Manifest,
    publication,
    source::{check, ScanBudget, Snapshot},
    store::{activate, event, now, stable},
    Extensions, PluginInventory,
};
use crate::artifacts::files::Directory;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use semver::Version;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use variant1_execution_hosts::bounded::{run_gated, Limits};

#[derive(Clone, Copy)]
pub(super) enum Origin<'a> {
    Package,
    Mount(&'a str, &'a str),
    Review(&'a PluginInventory),
}

impl Extensions {
    pub fn with_python(mut self, python: impl AsRef<Path>) -> Result<Self> {
        let python = python.as_ref();
        ensure!(
            python.is_absolute() && python.is_file() && python.to_str().is_some(),
            "extension Python must be an absolute executable path"
        );
        self.python = Some(python.to_owned());
        self.packaged = false;
        Ok(self)
    }

    fn python_command(
        &self,
        cwd: &Path,
        action: Action<'_>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String> {
        let (spec, gate) = self.launch(cwd, action)?;
        let result = run_gated(
            spec,
            &[],
            &Limits {
                timeout: Duration::from_secs(180),
                max_stdout_bytes: 8 << 20,
                max_stderr_bytes: 8 << 20,
                terminate_on_overflow: true,
            },
            cancelled,
            || gate.as_ref().map_or(Ok(()), |g| g.release()),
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
        ensure!(
            result.returncode == 0,
            "extension environment command failed"
        );
        Ok(String::from_utf8_lossy(&result.stdout).into_owned())
    }

    fn inspect_source(
        &self,
        path: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Snapshot, Manifest)> {
        let snapshot = Snapshot::read(path, cancelled)?;
        legacy::check_source(&catalog::connect(&self.root, false)?, &snapshot.digest)?;
        let manifest = Manifest::read(path, &snapshot)?;
        for row in &manifest.contributions {
            if row["kind"] == "mcp_server" {
                crate::mcp_registry::installed_spec(&row["descriptor"])
                    .map_err(|_| anyhow::anyhow!("invalid MCP server configuration"))?;
            }
        }
        Ok((snapshot, manifest))
    }

    fn prepare(&self, path: &Path, cancelled: &dyn Fn() -> bool) -> Result<(Snapshot, Manifest)> {
        let (snapshot, manifest) = self.inspect_source(path, cancelled)?;
        manifest.check(&self.version, || {
            let text = self.python_command(path, Action::Version, cancelled)?;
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
        self.python_command(source, Action::Install(args), cancelled)?;
        Ok(
            json!({"mode":"isolated_target","command":["python","-m","pip","install","--target","<isolated>"],"stdout":""}),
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
        // Reviews must not run a version probe, install dependencies or execute package code.
        let (snapshot, manifest) = self.inspect_source(&source, &|| false)?;
        manifest.check_platform(&self.version)?;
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
        self.install_selected(path, enable, cancelled, expected, update, Origin::Package)
    }

    pub(super) fn install_selected(
        &self,
        path: &Path,
        enable: bool,
        cancelled: &dyn Fn() -> bool,
        expected: Option<&str>,
        update: bool,
        origin: Origin<'_>,
    ) -> Result<Value> {
        let source = self.install_source(path)?;
        let mount = match origin {
            Origin::Mount(chat, id) => Some((chat, id)),
            _ => None,
        };
        let (snapshot, manifest) = if matches!(origin, Origin::Review(_)) {
            ensure!(
                !enable && !update && expected.is_some(),
                "invalid source review"
            );
            self.static_source(&source, &mut ScanBudget::folder(), cancelled)?
        } else {
            self.prepare(&source, cancelled)?
        };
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
                catalog::check_chat(db, chat)?;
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
            if let Origin::Review(review) = origin {
                ensure!(
                    prior.is_none() && PluginInventory::load(db)? == *review,
                    "plugin catalog changed"
                );
                ensure!(
                    !db.prepare(
                        "SELECT 1 FROM extension_activation_v2 WHERE package_digest=?
                    UNION ALL SELECT 1 FROM extension_pin_v2 WHERE package_digest=?"
                    )?
                    .exists([hash, hash])?,
                    "plugin revision already referenced"
                );
            }
            Ok(prior)
        };
        check(cancelled)?;
        if current(&catalog::connect(&self.root, false)?)?.is_some() {
            if enable {
                self.transaction(|db| {
                    check(cancelled)?;
                    self.verify_installed(db, id, hash, cancelled)?;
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
            snapshot.matches(&copy, cancelled)? && snapshot.matches(&source, cancelled)?,
            "extension source changed during staging"
        );
        let build = if matches!(origin, Origin::Review(_)) {
            json!({"mode":"source_only"})
        } else {
            self.build(&copy, &staged.join("environment"), &manifest, cancelled)?
        };
        check(cancelled)?;
        let token = publication::reserve(self, hash, &root, &staged)?;
        let environment = root.join("environment");
        let published = root.join("source");
        let worker = json!({"schema":"variant1.extension-worker.v2","python":self.python,
            "launcher":if self.packaged{"variant1-worker"}else{"same_variant1_backend"},"protocol":"variant1.extension-worker.protocol.v1",
            "module":manifest.raw["entrypoints"]["python"]["module"],
            "environment":environment,"source":published,"import_paths":[environment,published.join("python"),published],
            "out_of_process":true,"build":build});
        self.transaction(|db| {
            check(cancelled)?;
            legacy::check_source(db, hash)?;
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
                snapshot.matches(&copy, cancelled)?,
                "extension source changed during build"
            );
            check(cancelled)?;
            if matches!(origin, Origin::Review(_)) {
                ensure!(
                    snapshot.matches(&source, cancelled)?,
                    "extension source changed during staging"
                );
            }
            publication::claim(db, hash, token.as_deref(), &root, cancelled)?;
            publication::rename(&staged, &root, cancelled)?;
            let verify = || -> Result<()> {
                #[cfg(unix)]
                packages.fd.sync_all()?;
                ensure!(
                    snapshot.matches(&published, cancelled)?,
                    "published extension digest changed"
                );
                check(cancelled)
            };
            if let Err(error) = verify() {
                publication::rename(&root, &staged, &|| false)
                    .context("failed to undo extension publication")?;
                return Err(error);
            }
            Ok(())
        })?;
        self.inspect(id, "", hash)
    }

    pub fn clear_dev_mounts(&self, chat: &str) -> Result<usize> {
        self.transaction(|db| {
            catalog::retire_chat(db, chat)?;
            Ok(db.execute("DELETE FROM extension_dev_mount_v2 WHERE chat_id=?", [chat])?)
        })
    }

    pub fn dev_mount(&self, path: impl AsRef<Path>, chat: &str) -> Result<Value> {
        self.dev_mount_checked(path.as_ref(), chat, None, &|| false)
    }

    pub fn dev_mount_checked(
        &self,
        path: &Path,
        chat: &str,
        expected: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        catalog::validate_chat(chat)?;
        catalog::check_chat(&catalog::connect(&self.root, false)?, chat)?;
        let root = Directory::open(path, false)?.path;
        let (snapshot, manifest) = self.prepare(&root, cancelled)?;
        ensure!(
            expected.is_none_or(|digest| digest == snapshot.digest),
            "developer mount changed since approval"
        );
        self.transaction(|db| {
            check(cancelled)?;
            ensure!(
                snapshot.matches(&root, cancelled)?,
                "developer mount changed during review"
            );
            catalog::check_chat(db, chat)?;
            legacy::check_source(db, &snapshot.digest)?;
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
            Origin::Mount(chat, id),
        )
    }

    pub fn dev_mount_digest(&self, chat: &str, id: &str) -> Result<String> {
        Ok(self.dev_mount_identity(chat, id)?["package_digest"]
            .as_str()
            .context("missing digest")?
            .into())
    }

    pub fn dev_mount_identity(&self, chat: &str, id: &str) -> Result<Value> {
        let (root, digest) = self
            .dev_path(id, chat)?
            .context("developer mount is unavailable")?;
        let identity = self.source_identity(&root)?;
        ensure!(
            identity["package_id"] == id && identity["package_digest"] == digest,
            "developer mount changed; validate and mount it again"
        );
        Ok(identity)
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
            Origin::Mount(chat, id),
        )
    }
}
