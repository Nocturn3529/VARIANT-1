mod diff;
mod status;

use super::{key, nullable, path, text};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use variant1_execution_hosts::{
    bounded::{run_bounded, BoundedResult, Limits},
    inherited_environment, SpawnSpec, Transport,
};

pub(super) const MAX_BYTES: usize = 128 * 1024 * 1024;
pub(super) struct Git {
    executable: Option<PathBuf>,
    timeout: Duration,
}

pub(super) fn git_path(value: &Path) -> Result<&str> {
    let name = path(value)?;
    #[cfg(windows)]
    if matches!(value.components().next(), Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_)))
    {
        return name.strip_prefix(r"\\?\").context("Invalid Git drive path");
    }
    Ok(name)
}

fn output(raw: &[u8]) -> Result<&str> {
    let value = std::str::from_utf8(raw).context("Git output is not valid UTF-8")?;
    Ok(if cfg!(windows) {
        value.trim_end_matches(['\r', '\n'])
    } else {
        value.strip_suffix('\n').unwrap_or(value)
    })
}

fn diagnostic(result: &BoundedResult) -> String {
    let msg: String = String::from_utf8_lossy(&result.stderr)
        .chars()
        .take(4000)
        .collect();
    if msg.trim().is_empty() {
        format!("Git exited with {}", result.returncode)
    } else {
        msg.trim().into()
    }
}

fn zeroes(bytes: &[u8]) -> Result<impl Iterator<Item = &str>> {
    ensure!(
        bytes.is_empty() || bytes.last() == Some(&0),
        "truncated Git machine-readable stream"
    );
    Ok(std::str::from_utf8(bytes)
        .context("unsupported non-UTF8 Git path")?
        .split_terminator('\0'))
}

fn item<'a>(v: Option<&'a str>, message: &str) -> Result<&'a str> {
    v.filter(|s| !s.is_empty())
        .with_context(|| message.to_owned())
}

fn normal(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

impl Git {
    pub fn new(configured: Option<PathBuf>, timeout: Duration) -> Result<Self> {
        if let Some(exe) = &configured {
            ensure!(exe.is_absolute(), "Git executable must be absolute")
        }
        let executable = configured.or_else(|| {
            std::env::var_os("PATH").and_then(|p| {
                std::env::split_paths(&p)
                    .filter(|root| root.is_absolute())
                    .map(|root| root.join(if cfg!(windows) { "git.exe" } else { "git" }))
                    .find(|exe| exe.is_file())
            })
        });
        Ok(Self {
            executable,
            timeout: timeout.clamp(Duration::from_millis(100), Duration::from_secs(3600)),
        })
    }

    fn command(
        &self,
        root: &Path,
        args: &[&str],
        mutating: bool,
        limit: Duration,
        max_bytes: usize,
    ) -> Result<BoundedResult> {
        ensure!(
            root.is_absolute() && root.is_dir(),
            "Git working directory is unavailable"
        );
        let exe = self
            .executable
            .as_ref()
            .filter(|p| p.is_file())
            .context("Git executable is unavailable")?;
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let hooks = format!("core.hooksPath={null}");
        let mut argv = vec![path(exe)?.to_owned()];
        for option in [
            "core.quotepath=false",
            "core.longpaths=true",
            &hooks,
            "core.fsmonitor=false",
            "core.untrackedCache=false",
            "protocol.allow=never",
            "submodule.recurse=false",
            "gc.auto=0",
            "maintenance.auto=false",
        ] {
            argv.extend(["-c".to_string(), option.to_string()])
        }
        argv.extend(["-C".to_string(), git_path(root)?.to_owned()]);
        argv.extend(args.iter().map(|s| s.to_string()));
        let mut env: BTreeMap<_, _> = inherited_environment()
            .filter(|(k, _)| !k.to_ascii_uppercase().starts_with("GIT_"))
            .collect();
        for (key, value) in [
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_PAGER", "cat"),
            ("GIT_EDITOR", "true"),
            ("GIT_SEQUENCE_EDITOR", "true"),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_ALLOW_PROTOCOL", ""),
            ("GIT_CONFIG_GLOBAL", null),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_ATTR_NOSYSTEM", "1"),
            ("LC_ALL", "C"),
            ("LANG", "C"),
        ] {
            env.insert(key.to_owned(), value.to_owned());
        }
        if !mutating {
            env.insert("GIT_OPTIONAL_LOCKS".into(), "0".into());
        }
        let spec = SpawnSpec {
            argv,
            cwd: path(root)?.to_owned(),
            env,
            shell: false,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        };
        let result = run_bounded(
            spec,
            &[],
            &Limits {
                timeout: limit,
                max_stdout_bytes: max_bytes,
                max_stderr_bytes: max_bytes,
                terminate_on_overflow: true,
            },
            || false,
        )
        .context("Git command could not start")?;
        ensure!(!result.timed_out, "Git command timed out");
        ensure!(
            !result.output_limit_exceeded(),
            "Git command output exceeded the configured bound"
        );
        Ok(result)
    }

    pub(super) fn version(&self, root: &Path) -> Result<String> {
        let result = self.command(
            root,
            &["--version"],
            false,
            self.timeout.min(Duration::from_secs(2)),
            4096,
        )?;
        let value = output(&result.stdout)?;
        ensure!(
            result.returncode == 0 && value.starts_with("git version "),
            "Git version unavailable"
        );
        Ok(value.to_owned())
    }

    fn run(&self, root: &Path, args: &[&str], mutating: bool) -> Result<BoundedResult> {
        let deadline = Instant::now() + self.timeout;
        if matches!(
            args.first(),
            Some(&("diff" | "status" | "merge" | "worktree"))
        ) {
            let filters = self.command(
                root,
                &[
                    "config",
                    "--name-only",
                    "--get-regexp",
                    r"^filter\..*\.(clean|smudge|process)$",
                ],
                false,
                self.timeout,
                MAX_BYTES,
            )?;
            ensure!(
                filters.returncode == 1,
                "configured repository filters cannot be executed in unattended Git operations"
            );
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .context("Git command timed out")?;
        self.command(root, args, mutating, remaining, MAX_BYTES)
    }
    pub fn checked(&self, root: &Path, args: &[&str], mutating: bool) -> Result<Vec<u8>> {
        let result = self.run(root, args, mutating)?;
        ensure!(result.returncode == 0, "Git: {}", diagnostic(&result));
        Ok(result.stdout)
    }
    pub fn read(&self, root: &Path, args: &[&str]) -> Result<String> {
        Ok(output(&self.checked(root, args, false)?)?.to_owned())
    }
    pub fn optional(&self, root: &Path, args: &[&str]) -> Result<String> {
        let result = self.run(root, args, false)?;
        if result.returncode == 0 {
            Ok(output(&result.stdout)?.into())
        } else {
            Ok(String::new())
        }
    }
    pub fn predicate(&self, root: &Path, args: &[&str]) -> Result<bool> {
        let result = self.run(root, args, false)?;
        match result.returncode {
            0 => Ok(true),
            1 => Ok(false),
            _ => bail!("Git: {}", diagnostic(&result)),
        }
    }

    pub fn resolve(&self, root: &Path, reference: &str, allow_missing: bool) -> Result<String> {
        let name = if reference.is_empty() {
            "HEAD"
        } else {
            reference
        };
        let commit = format!("{name}^{{commit}}");
        let args = ["rev-parse", "--verify", "--end-of-options", &commit];
        let oid = if allow_missing {
            self.optional(root, &args)?
        } else {
            self.read(root, &args)?
        };
        ensure!(
            (allow_missing && oid.is_empty())
                || matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid commit identifier"
        );
        Ok(oid)
    }

    pub fn branch(&self, root: &Path) -> Result<String> {
        self.optional(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
    }
    pub fn repository(&self, location: &Path) -> Result<Value> {
        self.repository_at(location, None)
    }
    pub fn repository_at(&self, location: &Path, admitted: Option<&Path>) -> Result<Value> {
        let canonical = location
            .canonicalize()
            .context("Git working directory is unavailable")?;
        let base = if canonical.is_file() {
            canonical.parent().context("missing repository directory")?
        } else {
            &canonical
        };
        ensure!(
            admitted.is_none_or(|dir| base.starts_with(dir) && dir.join(".git").exists()),
            "Git location outside admitted root"
        );
        let root =
            PathBuf::from(self.read(base, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
        ensure!(
            admitted.is_none_or(|dir| dir == root),
            "repository outside admitted root"
        );
        let git_dir = PathBuf::from(self.read(&root, &["rev-parse", "--absolute-git-dir"])?)
            .canonicalize()?;
        let common = root
            .join(self.read(&root, &["rev-parse", "--git-common-dir"])?)
            .canonicalize()?;
        let format = self.optional(&root, &["rev-parse", "--show-object-format"])?;
        let format = if format.is_empty() { "sha1" } else { &format };
        ensure!(
            matches!(format, "sha1" | "sha256"),
            "unsupported Git object format"
        );
        let head = self.resolve(&root, "HEAD", true)?;
        let branch = self.branch(&root)?;
        let remote = self.optional(
            &root,
            &[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
        )?;
        let mut default = remote
            .split_once('/')
            .map(|(_, s)| s.to_owned())
            .unwrap_or_default();
        if default.is_empty() {
            default = branch.clone();
            for name in ["main", "master"] {
                if self.predicate(
                    &root,
                    &[
                        "show-ref",
                        "--verify",
                        "--quiet",
                        &format!("refs/heads/{name}"),
                    ],
                )? {
                    default = name.into();
                    break;
                }
            }
        }
        let mut remotes = BTreeMap::new();
        let list = self.optional(&root, &["remote", "-v"])?;
        for line in list.lines() {
            if let Some((name, endpoint)) = line.split_once('\t') {
                let (url, kind) = if let Some(s) = endpoint.strip_suffix(" (fetch)") {
                    (s, "fetch")
                } else if let Some(s) = endpoint.strip_suffix(" (push)") {
                    (s, "push")
                } else {
                    (endpoint, "unknown")
                };
                remotes.insert((name, kind), json!({"name":name,"kind":kind,"url":url}));
            }
        }
        let material = format!("{}\0{format}", key(&common)?);
        Ok(
            json!({"repository_id":format!("repo_{}",&super::sha(material.as_bytes())[..24]),"root":path(&root)?,
        "git_dir":path(&git_dir)?,"common_dir":path(&common)?,"object_format":format,"head_oid":nullable(&head),
        "branch":nullable(&branch),"default_branch":nullable(&default),"remotes":remotes.into_values().collect::<Vec<_>>() }),
        )
    }

    pub fn worktrees(&self, root: &Path) -> Result<Vec<Value>> {
        let raw = self.checked(root, &["worktree", "list", "--porcelain", "-z"], false)?;
        let mut records = Vec::new();
        let mut current = json!({});
        for part in zeroes(&raw)?.chain(std::iter::once("")) {
            if part.is_empty() {
                if let Some(root) = current["worktree"].as_str() {
                    let dir = Path::new(root);
                    let resolved = dir.canonicalize().unwrap_or_else(|_| dir.to_owned());
                    records.push(json!({"root":path(&resolved)?,"head_oid":text(&current,"HEAD"),"branch_ref":text(&current,"branch"),
                        "locked":text(&current,"locked"),"prunable":text(&current,"prunable"),"detached":current.get("detached").is_some(),"bare":current.get("bare").is_some()}));
                }
                current = json!({});
            } else {
                let (name, value) = part.split_once(' ').unwrap_or((part, "True"));
                current[name] = value.into();
            }
        }
        Ok(records)
    }
    pub fn branches(&self, root: &Path, remote: bool) -> Result<Vec<Value>> {
        let mut args = vec!["for-each-ref", "--format=%(refname)%00%(refname:short)%00%(objectname)%00%(HEAD)%00%(upstream:short)%00%(upstream:track)%00%(subject)%00", "--sort=refname", "refs/heads"];
        if remote {
            args.push("refs/remotes")
        }
        let raw = self.read(root, &args)?;
        let mut rows = Vec::new();
        let fields = raw.split_terminator('\0').collect::<Vec<_>>();
        for f in fields.chunks(7) {
            ensure!(f.len() == 7, "invalid Git branch record");
            let full = f[0].trim_start_matches(['\n', '\r']);
            rows.push(json!({"name":f[1],"full_name":full,"oid":f[2],"current":f[3].trim()=="*","remote":full.starts_with("refs/remotes/"),
                "upstream":nullable(f[4]),"upstream_track":nullable(f[5]),"subject":f[6]}))
        }
        Ok(rows)
    }
    pub fn commits(&self, root: &Path, reference: &str, limit: usize) -> Result<Vec<Value>> {
        let oid = self.resolve(root, reference, false)?;
        let raw = self.checked(
            root,
            &[
                "log",
                "--no-decorate",
                "-z",
                &format!("--max-count={}", limit.clamp(1, 500)),
                "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%ct%x00%s",
                &oid,
                "--",
            ],
            false,
        )?;
        let fields = zeroes(&raw)?.collect::<Vec<_>>();
        let mut rows = Vec::new();
        for f in fields.chunks(7) {
            ensure!(f.len() == 7, "invalid Git commit record");
            rows.push(json!({"oid":f[0],"parents":f[1].split_whitespace().collect::<Vec<_>>(),"author":{"name":f[2],"email":f[3]},
                "authored_at":f[4].parse::<i64>()?,"committed_at":f[5].parse::<i64>()?,"subject":f[6]}))
        }
        Ok(rows)
    }
}
