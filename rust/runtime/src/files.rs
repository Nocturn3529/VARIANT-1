use crate::artifacts::{files::Directory, ArtifactStore};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

mod disk;
mod grep;
mod journal;
pub(crate) use journal::committed_receipt;
mod patch;
pub(crate) use patch::review::{output_identity, verify_output};
mod pattern;
mod read;
mod review_diff;
mod search;
pub use patch::PatchAuthorization;

#[derive(Debug)]
pub struct FileError {
    pub code: &'static str,
    message: String,
}

impl fmt::Display for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for FileError {}

fn error(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    FileError {
        code,
        message: message.into(),
    }
    .into()
}

pub fn error_code(error: &anyhow::Error) -> &'static str {
    error
        .downcast_ref::<FileError>()
        .map_or("tool_error", |e| e.code)
}

fn hex(bytes: &[u8]) -> String {
    use fmt::Write;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn integer(value: &Value, default: i64) -> Result<i64> {
    if value.is_null() {
        return Ok(default);
    }
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .context("expected an integer")
}

fn name(path: &Path) -> Result<&OsStr> {
    path.file_name().context("file path requires a filename")
}

fn directory(path: &Path, create: bool) -> Result<Directory> {
    Directory::open(
        path.parent().context("file path requires a parent")?,
        create,
    )
}

fn open(path: &Path) -> Result<File> {
    directory(path, false)?.read(name(path)?)
}

fn missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Signature(bool, u64, i64, u64, u128, u32);

fn signature(file: &File) -> Result<Signature> {
    let metadata = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Signature(
            true,
            metadata.len(),
            metadata
                .mtime()
                .saturating_mul(1_000_000_000)
                .saturating_add(metadata.mtime_nsec()),
            metadata.dev(),
            u128::from(metadata.ino()),
            metadata.mode(),
        ))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let (volume, index) = disk::stat_identity(file)?;
        let ticks = metadata.last_write_time() as i64 - 116_444_736_000_000_000;
        let mode = if metadata.permissions().readonly() {
            0o100444
        } else {
            0o100666
        };
        Ok(Signature(
            true,
            metadata.len(),
            ticks.saturating_mul(100),
            volume,
            index,
            mode,
        ))
    }
}

fn ensure_active(cancelled: &dyn Fn() -> bool) -> Result<()> {
    if cancelled() {
        return Err(error("cancelled", "File operation cancelled"));
    }
    Ok(())
}

struct CheckedReader<'a> {
    file: &'a mut File,
    cancelled: &'a dyn Fn() -> bool,
    stopped: bool,
}

impl<'a> CheckedReader<'a> {
    fn new(file: &'a mut File, cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            file,
            cancelled,
            stopped: false,
        }
    }

    fn ensure_active(&self) -> Result<()> {
        ensure_active(&|| self.stopped || (self.cancelled)())
    }
}

impl io::Read for CheckedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.cancelled)() {
            self.stopped = true;
            return Err(io::Error::other("cancelled"));
        }
        io::Read::read(self.file, buf)
    }
}

fn expanded(path: &str) -> PathBuf {
    if Path::new(path).is_absolute() {
        return PathBuf::from(path);
    }
    #[cfg(windows)]
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = match path.strip_prefix('~') {
        Some(rest)
            if rest.is_empty()
                || rest.starts_with('/')
                || (cfg!(windows) && rest.starts_with('\\')) =>
        {
            std::env::home_dir().map_or_else(
                || path.to_owned(),
                |home| format!("{}{rest}", home.display()),
            )
        }
        _ => path.to_owned(),
    };
    static VARIABLES: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(if cfg!(windows) {
            r"\$([A-Za-z0-9_]+)|\$\{([^}]+)\}|%([^%]+)%"
        } else {
            r"\$([A-Za-z0-9_]+)|\$\{([^}]+)\}"
        })
        .unwrap()
    });
    PathBuf::from(
        VARIABLES
            .replace_all(&path, |caps: &regex::Captures<'_>| {
                caps.iter()
                    .skip(1)
                    .flatten()
                    .next()
                    .and_then(|key| variant1_execution_hosts::directory_variable(key.as_str()))
                    .unwrap_or_else(|| caps[0].to_owned())
            })
            .as_ref(),
    )
}

fn response(result: Value, display: &str, receipt_metadata: Value, artifacts: Vec<Value>) -> Value {
    let mut reply = json!({"display":display});
    reply["result"] = result;
    reply["receipt_metadata"] = receipt_metadata;
    reply["artifacts"] = Value::Array(artifacts);
    reply
}

pub struct Files {
    cwd: PathBuf,
    artifacts: Arc<ArtifactStore>,
    chat_id: String,
    journal_root: Option<PathBuf>,
}

fn path_within(path: &Path, root: &Path) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let mut candidate = path.components();
        use unicode_casefold::UnicodeCaseFold;
        root.components().all(|component| {
            candidate.next().is_some_and(|next| {
                component == next
                    || component
                        .as_os_str()
                        .to_string_lossy()
                        .case_fold()
                        .eq(next.as_os_str().to_string_lossy().case_fold())
            })
        })
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    path.starts_with(root)
}

impl Files {
    pub fn new(
        cwd: impl AsRef<Path>,
        artifacts: Arc<ArtifactStore>,
        chat_id: &str,
    ) -> Result<Self> {
        ensure!(
            !chat_id.trim().is_empty(),
            "file operations require a chat scope"
        );
        let cwd = match Directory::open(cwd.as_ref(), false) {
            Ok(dir) => dir.path,
            Err(e) if missing(&e) => std::path::absolute(cwd)?,
            Err(e) => return Err(e),
        };
        Ok(Self {
            cwd,
            artifacts,
            chat_id: chat_id.to_owned(),
            journal_root: None,
        })
    }

    pub fn with_journal_root(mut self, root: impl AsRef<Path>) -> Result<Self> {
        self.journal_root = Some(
            self.resolve(
                root.as_ref()
                    .to_str()
                    .context("invalid patch journal path")?,
            )?,
        );
        Ok(self)
    }

    fn resolve(&self, path: &str) -> Result<PathBuf> {
        ensure!(
            !path.is_empty() && !path.contains('\0'),
            "invalid file path"
        );
        let path = expanded(path);
        if !path.is_absolute() {
            Directory::open(&self.cwd, false).map_err(|_| error(
                "project_root_unavailable",
                format!("The bound project is unavailable: {}. Restore or reselect the project, or supply an absolute path.", self.cwd.display()),
            ))?;
        }
        let mut result = PathBuf::new();
        for part in self.cwd.join(path).components() {
            match part {
                Component::ParentDir => {
                    result.pop();
                }
                Component::CurDir => (),
                _ => result.push(part),
            }
        }
        ensure!(result.is_absolute(), "expected an absolute file path");
        let mut base = result.as_path();
        let mut suffix = Vec::new();
        loop {
            let existing = match std::fs::symlink_metadata(base) {
                Ok(metadata)
                    if metadata.is_dir()
                        || (cfg!(target_os = "macos")
                            && matches!(base.to_str(), Some("/tmp" | "/var" | "/etc"))) =>
                {
                    true
                }
                Ok(_) => false,
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Err(e) => return Err(e.into()),
            };
            if existing {
                break;
            }
            suffix.push(name(base)?);
            base = base.parent().context("missing file directory")?;
        }
        let mut resolved = Directory::open(base, false)?.path;
        resolved.extend(suffix.into_iter().rev());
        ensure!(
            !self
                .journal_root
                .as_ref()
                .is_some_and(|root| path_within(&resolved, root)),
            "cannot target a patch journal"
        );
        Ok(resolved)
    }
}
