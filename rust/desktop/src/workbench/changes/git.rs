use super::{Change, Check, Side, source::Source};
#[cfg(unix)]
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::{
    fs,
    io::ErrorKind,
    path::Path,
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{io::Read, os::unix::fs::PermissionsExt};
use tempfile::TempDir;

const PROCESS: &str = "Git couldn’t read this project. Check the repository and refresh.";
const STAGING: &str = "Couldn’t prepare a private copy of the Git index.";
const TOO_LARGE: &str = "The Git output is too large for this panel.";
const TIMEOUT: &str = "Git took too long to respond. Refresh to try again.";
const UNAVAILABLE: &str = "A system Git installation is required to view changes.";

#[cfg(unix)]
pub(super) fn executable() -> Check<&'static str> {
    #[cfg(target_os = "macos")]
    let paths = [
        "/Library/Developer/CommandLineTools/usr/bin/git",
        "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
    ];
    #[cfg(target_os = "linux")]
    let paths = ["/usr/bin/git"];
    paths
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .ok_or(UNAVAILABLE)
}

pub(super) struct Git<'a> {
    tmp: TempDir,
    #[cfg(windows)]
    _pins: Vec<fs::File>,
    root: &'a Path,
    objects: &'a Path,
    cancel: &'a AtomicBool,
    deadline: Instant,
}

impl<'a> Git<'a> {
    pub fn new(root: &'a Path, source: &'a Source, cancel: &'a AtomicBool) -> Check<Self> {
        #[cfg(windows)]
        let (tmp, pins) = super::windows::setup(root, &source.objects).ok_or(STAGING)?;
        #[cfg(unix)]
        let tmp = {
            let temp = std::env::temp_dir().canonicalize().map_err(|_| STAGING)?;
            if temp.starts_with(root) {
                return Err(STAGING);
            }
            let tmp = tempfile::Builder::new()
                .prefix("variant1-review-")
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(temp)
                .map_err(|_| STAGING)?;
            if tmp
                .path()
                .canonicalize()
                .map_err(|_| STAGING)?
                .starts_with(root)
            {
                return Err(STAGING);
            }
            tmp
        };
        let dir = tmp.path();
        fs::create_dir(dir.join("refs")).map_err(|_| STAGING)?;
        let head = source
            .stamp
            .head
            .as_deref()
            .unwrap_or("ref: refs/heads/initial");
        fs::write(dir.join("HEAD"), format!("{head}\n")).map_err(|_| STAGING)?;
        if head.len() == 64 {
            fs::write(
                dir.join("config"),
                "[core]\nrepositoryformatversion=1\n[extensions]\nobjectFormat=sha256\n",
            )
            .map_err(|_| STAGING)?;
        }
        if let Some(index) = &source.index {
            fs::write(dir.join("index"), index).map_err(|_| STAGING)?;
        }
        if let Some(data) = &source.excludes {
            fs::create_dir(dir.join("info")).map_err(|_| STAGING)?;
            fs::write(dir.join("info/exclude"), data).map_err(|_| STAGING)?;
        }
        Ok(Self {
            tmp,
            #[cfg(windows)]
            _pins: pins,
            root,
            objects: &source.objects,
            cancel,
            deadline: Instant::now() + Duration::from_secs(20),
        })
    }

    pub fn status(&self) -> Check<Vec<u8>> {
        self.run(
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                "--ignore-submodules=all",
                "--untracked-files=all",
            ],
            2 * 1024 * 1024,
        )
    }

    pub fn patch(&self, change: &Change, context: usize) -> Check<Vec<u8>> {
        let unified = format!("--unified={}", context.clamp(3, 1000));
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            "--no-renames",
            "--no-color",
            &unified,
        ];
        if change.side == Side::Staged {
            args.push("--cached");
        }
        args.extend(["--", &change.path]);
        self.run(&args, super::MAX_PATCH)
    }

    pub(super) fn run(&self, args: &[&str], limit: usize) -> Check<Vec<u8>> {
        self.run_with_objects(args, limit, self.objects)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn directory(&self) -> &Path {
        self.tmp.path()
    }

    pub(super) fn run_with_objects(
        &self,
        args: &[&str],
        limit: usize,
        objects: &Path,
    ) -> Check<Vec<u8>> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(PROCESS);
        }
        if Instant::now() >= self.deadline {
            return Err(TIMEOUT);
        }
        let dir = self.tmp.path();
        #[cfg(windows)]
        let mut command = super::windows::command(dir).ok_or(UNAVAILABLE)?;
        #[cfg(unix)]
        let mut command = {
            let mut command = std::process::Command::new(executable()?);
            command
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("GIT_CONFIG_GLOBAL", "/dev/null");
            command
        };
        let mut child = command
            .current_dir(dir)
            .env("HOME", dir)
            .env("XDG_CONFIG_HOME", dir)
            .env("GIT_DIR", dir)
            .env("GIT_WORK_TREE", self.root)
            .env("GIT_OBJECT_DIRECTORY", objects)
            .envs([
                ("LC_ALL", "C"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_ATTR_NOSYSTEM", "1"),
                ("GIT_OPTIONAL_LOCKS", "0"),
                ("GIT_NO_LAZY_FETCH", "1"),
                ("GIT_ALLOW_PROTOCOL", ""),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_NO_REPLACE_OBJECTS", "1"),
            ])
            .args([
                "--no-pager",
                "--literal-pathspecs",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.bigFileThreshold=4m",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.untrackedCache=false",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
                "-c",
                "protocol.allow=never",
                "-c",
                "submodule.recurse=false",
                "-c",
                "core.precomposeUnicode=true",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| UNAVAILABLE)?;
        let result = (|| {
            let mut pipe = child.stdout.take().ok_or(PROCESS)?;
            #[cfg(unix)]
            {
                let flags = fcntl_getfl(&pipe).map_err(|_| PROCESS)?;
                fcntl_setfl(&pipe, flags | OFlags::NONBLOCK).map_err(|_| PROCESS)?;
            }
            let deadline = self.deadline.min(Instant::now() + Duration::from_secs(10));
            let mut out = Vec::new();
            let mut buffer = [0; 16384];
            loop {
                if self.cancel.load(Ordering::Acquire) {
                    return Err(PROCESS);
                }
                if Instant::now() >= deadline {
                    return Err(TIMEOUT);
                }
                #[cfg(unix)]
                let received = pipe.read(&mut buffer);
                #[cfg(windows)]
                let received = super::windows::receive(&mut pipe, &mut buffer);
                match received {
                    Ok(0) => {
                        if let Some(status) = child.try_wait().map_err(|_| PROCESS)? {
                            return if status.success() {
                                Ok(out)
                            } else {
                                Err(PROCESS)
                            };
                        }
                    }
                    Ok(n) => {
                        if out.len() + n > limit {
                            return Err(TOO_LARGE);
                        }
                        out.extend_from_slice(&buffer[..n]);
                        continue;
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => (),
                    Err(_) => return Err(PROCESS),
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }
}
