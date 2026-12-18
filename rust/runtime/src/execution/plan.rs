use super::*;
use crate::execution_store::{normalize_owner, normalize_recipe, TerminalLaunch};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};

pub(super) struct Plan {
    pub key: Key,
    pub spec: SpawnSpec,
    pub owner: Value,
    pub recipe: Value,
    pub terminal: Option<TerminalLaunch>,
    pub capabilities: Value,
    pub initial: Vec<u8>,
    pub close_input: bool,
}

pub(super) fn transport_name(transport: Transport) -> &'static str {
    match transport {
        Transport::Pipe => "pipe",
        Transport::PipeFallback => "pipe_fallback",
        Transport::Pty if cfg!(windows) => "conpty",
        Transport::Pty => "posix_pty",
    }
}

fn cwd(args: &Value) -> Result<String> {
    let raw = args["cwd"].as_str().context("cwd is required")?;
    ensure!(!raw.is_empty(), "cwd is required");
    let path =
        std::fs::canonicalize(raw).with_context(|| format!("cwd is not a directory: {raw}"))?;
    ensure!(path.is_dir(), "cwd is not a directory: {raw}");
    let text = path.to_str().context("cwd is not Unicode")?;
    #[cfg(windows)]
    if let Some(tail) = text.strip_prefix(r"\\?\") {
        if let Some(unc) = tail.strip_prefix(r"UNC\") {
            return Ok(format!(r"\\{unc}"));
        }
        return Ok(tail.to_owned());
    }
    Ok(text.to_owned())
}

fn identity(args: &Value, field: &str, prefix: &str) -> Result<String> {
    match args[field].as_str().filter(|v| !v.is_empty()) {
        Some(id) => Ok(id.to_owned()),
        None => new_execution_id(prefix),
    }
}

fn inherited(delta: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<_, _> = variant1_execution_hosts::inherited_environment().collect();
    env.entry("PYTHONIOENCODING".into())
        .or_insert_with(|| "utf-8".into());
    for (key, value) in delta {
        if !variant1_execution_hosts::child_variable(key) {
            continue;
        }
        #[cfg(windows)]
        env.retain(|k, _| !k.eq_ignore_ascii_case(key));
        env.insert(key.clone(), value.clone());
    }
    env
}

fn command(args: &Value, shell: bool) -> Result<Vec<String>> {
    let value = if !args["argv"].is_null() {
        &args["argv"]
    } else {
        &args["command"]
    };
    if let Some(text) = value.as_str() {
        ensure!(
            shell,
            "string commands require shell=true, pass argv for structured execution"
        );
        return Ok(vec![text.to_owned()]);
    }
    let argv: Vec<String> =
        serde_json::from_value(value.clone()).context("expected an argv array")?;
    ensure!(
        !argv.is_empty() && argv.iter().all(|s| !s.is_empty() && !s.contains('\0')),
        "invalid execution argv"
    );
    ensure!(
        !shell || argv.len() == 1,
        "shell execution requires exactly one command"
    );
    Ok(argv)
}

pub(super) fn dimensions(args: &Value, default: Option<(u16, u16)>) -> Result<(u16, u16)> {
    let dim = |key: &str, index: fn((u16, u16)) -> u16| -> Result<u16> {
        if args[key].is_null() {
            return default.map(index).with_context(|| format!("missing {key}"));
        }
        Ok(u16::try_from(
            args[key]
                .as_u64()
                .with_context(|| format!("invalid {key}"))?,
        )?)
    };
    let cols = dim("cols", |p| p.0)?;
    let rows = dim("rows", |p| p.1)?;
    ensure!(
        (2..=1000).contains(&cols) && (1..=500).contains(&rows),
        "terminal dimensions are outside supported bounds"
    );
    Ok((cols, rows))
}

fn runnable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn executable(name: &str) -> Option<String> {
    let name = if cfg!(windows) && !name.ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .map(|dir| dir.join(&name))
        .find(|p| runnable(p))
        .and_then(|p| p.to_str().map(str::to_owned))
}

fn login_shell() -> Option<PathBuf> {
    let p = PathBuf::from(env::var_os("SHELL")?);
    (p.is_absolute() && cfg!(unix) && runnable(&p)).then_some(p)
}

fn named(path: &Path, name: &str) -> bool {
    path.file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case(std::ffi::OsStr::new(name)))
}

fn find_git_bash(
    mut roots: Vec<PathBuf>,
    git: Option<&Path>,
    bash: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = git.and_then(Path::parent).and_then(Path::parent) {
        let root = if ["mingw32", "mingw64", "usr"]
            .iter()
            .any(|name| named(dir, name))
        {
            dir.parent().unwrap_or(dir)
        } else {
            dir
        };
        roots.push(root.to_owned());
    }
    for root in roots.into_iter().filter(|p| p.is_absolute()) {
        for relative in ["bin/bash.exe", "usr/bin/bash.exe"] {
            let candidate = root.join(relative);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let candidate = bash?;
    let bin = candidate.parent()?;
    if !named(bin, "bin") {
        return None;
    }
    let mut root = bin.parent()?;
    if named(root, "usr") {
        root = root.parent()?;
    }
    (candidate.is_file() && root.join("cmd/git.exe").is_file()).then(|| candidate.to_owned())
}

fn git_bash() -> Result<String> {
    let mut roots = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(env::var_os)
        .map(|base| PathBuf::from(base).join("Git"))
        .collect::<Vec<_>>();
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Programs/Git"));
    }
    let resolve = |name| executable(name).and_then(|p| std::fs::canonicalize(p).ok());
    let git = resolve("git.exe");
    let bash = resolve("bash.exe");
    find_git_bash(roots, git.as_deref(), bash.as_deref())
        .and_then(|p| p.to_str().map(str::to_owned))
        .context("Git Bash is not installed")
}

fn powershell() -> Result<String> {
    if cfg!(windows) {
        let root = env::var_os("SystemRoot").context("Windows SystemRoot is unavailable")?;
        let p = Path::new(&root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
        ensure!(
            p.is_absolute() && p.is_file(),
            "PowerShell is not installed"
        );
        return Ok(p.to_str().context("invalid PowerShell path")?.into());
    }
    executable("pwsh").context("PowerShell is not installed")
}

pub(super) fn profiles() -> Vec<String> {
    if cfg!(windows) {
        return [
            "powershell",
            "pwsh",
            "cmd",
            "git-bash",
            "wsl:<distribution>",
            "ssh:<host>",
            "sh",
            "bash",
        ]
        .into_iter()
        .map(String::from)
        .collect();
    }
    let mut profiles: Vec<_> = ["sh", "bash", "zsh", "fish", "ksh", "tcsh", "pwsh"]
        .into_iter()
        .filter(|name| executable(name).is_some())
        .map(String::from)
        .collect();
    let login = login_shell();
    if let Some(name) = login.as_ref().and_then(|p| p.file_name()?.to_str()) {
        if !profiles.iter().any(|s| s == name) {
            profiles.push(name.into());
        }
    }
    if executable("ssh").is_some() {
        profiles.push("ssh:<host>".into());
    }
    profiles
}

fn resolve(args: &Value) -> Result<(String, &'static str, Vec<String>)> {
    let requested = args["profile"].as_str().unwrap_or("").trim();
    let mut name = requested.to_lowercase();
    if !args["argv"].is_null() || !args["command"].is_null() {
        if name.is_empty() {
            name = "custom".into();
        }
        return Ok((name, "local", command(args, false)?));
    }
    let login = login_shell();
    let login_name = login.as_ref().and_then(|p| p.file_name()?.to_str());
    if name.is_empty() {
        name = if cfg!(windows) {
            "powershell"
        } else if cfg!(target_os = "macos") {
            login_name.unwrap_or("sh")
        } else {
            "sh"
        }
        .into();
    }
    let mut host = "local";
    let argv = match name.as_str() {
        "powershell" => vec![powershell()?, "-NoLogo".into()],
        "pwsh" => vec![
            executable("pwsh").context("PowerShell 7 is unavailable")?,
            "-NoLogo".into(),
        ],
        "cmd" => vec![executable("cmd.exe").context("cmd.exe is unavailable")?],
        "git-bash" => vec![git_bash()?, "--login".into(), "-i".into()],
        n if n == "wsl" || n.starts_with("wsl:") => {
            host = "wsl";
            let mut argv = vec![executable("wsl.exe").context("WSL is unavailable")?];
            let distro = requested.split_once(':').map_or("", |(_, s)| s.trim());
            if distro.is_empty() {
                name = "wsl".into();
            } else {
                name = format!("wsl:{distro}");
                argv.extend(["-d".into(), distro.into()]);
            }
            argv
        }
        n if n.starts_with("ssh:") => {
            let target = requested[4..].trim();
            ensure!(
                !target.is_empty() && !target.starts_with('-') && !target.contains('\0'),
                "invalid SSH host target"
            );
            host = "ssh";
            name = format!("ssh:{target}");
            vec![
                executable("ssh").context("SSH client is unavailable")?,
                target.into(),
            ]
        }
        n if matches!(n, "sh" | "bash")
            || cfg!(unix)
                && (matches!(n, "zsh" | "fish" | "ksh" | "tcsh") || Some(n) == login_name) =>
        {
            let program = if Some(n) == login_name {
                login.as_ref().and_then(|p| p.to_str()).map(String::from)
            } else {
                executable(n)
            };
            vec![
                program.with_context(|| format!("{n} is unavailable"))?,
                "-i".into(),
            ]
        }
        _ => bail!("unknown execution profile: {requested}"),
    };
    Ok((name, host, argv))
}

impl Plan {
    pub(super) fn process(owner: &Value, args: &Value, bounded: bool) -> Result<Self> {
        let shell = flag(args, "shell", false)?;
        let tty = flag(args, "tty", false)?;
        ensure!(
            !bounded || (!shell && !tty),
            "bounded execution requires direct argv and pipes"
        );
        let argv = command(args, shell)?;
        if tty {
            let mut terminal = args.clone();
            terminal["argv"] = if !shell {
                json!(argv)
            } else if cfg!(windows) {
                json!([powershell()?, "-NoLogo", "-Command", argv[0]])
            } else {
                json!(["/bin/sh", "-lc", argv[0]])
            };
            terminal["profile"] = "process-tty".into();
            if terminal["terminal_id"].is_null() {
                terminal["terminal_id"] = args["process_id"].clone();
            }
            return Self::terminal(owner, &terminal);
        }
        let cwd = cwd(args)?;
        let mut recipe = args.clone();
        ensure!(recipe.is_object(), "execution arguments must be an object");
        recipe["argv"] = json!(argv);
        recipe["cwd"] = cwd.clone().into();
        if bounded {
            recipe["restart"] = "never".into();
            recipe["max_attempts"] = 1.into();
            recipe["restart_delay_s"] = 0.25.into();
            recipe["health_check"] = json!({});
        }
        let recipe = normalize_recipe(&recipe)?;
        let env = inherited(&serde_json::from_value(recipe["environment"].clone())?);
        let spec = SpawnSpec {
            argv,
            cwd,
            env,
            shell,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        };
        spec.validate()?;
        Ok(Self {
            key: Key::new("process", &identity(args, "process_id", "proc")?)?,
            spec,
            owner: normalize_owner(owner)?,
            recipe,
            terminal: None,
            capabilities: json!({}),
            initial: Vec::new(),
            close_input: bounded,
        })
    }

    pub(super) fn degrade_terminal(&mut self) -> Result<()> {
        ensure!(
            self.terminal.is_some() && self.spec.transport == Transport::Pty,
            "expected a terminal PTY reservation"
        );
        self.spec.transport = Transport::PipeFallback;
        for name in ["true_pty", "ansi", "cursor_motion", "resize"] {
            self.capabilities[name] = false.into();
        }
        self.capabilities["foreground_interrupt"] = cfg!(unix).into();
        self.capabilities["degraded_reason"] = if cfg!(windows) {
            "ConPTY unavailable before launch"
        } else {
            "POSIX PTY unavailable before launch"
        }
        .into();
        Ok(())
    }

    pub(super) fn terminal(owner: &Value, args: &Value) -> Result<Self> {
        let (cols, rows) = dimensions(args, Some((120, 30)))?;
        let (profile, host_kind, argv) = resolve(args)?;
        let cwd = cwd(args)?;
        let delta: BTreeMap<String, String> = if args["environment"].is_null() {
            BTreeMap::new()
        } else {
            serde_json::from_value(args["environment"].clone())?
        };
        let initial = if args["initial_input"].is_null() {
            ""
        } else {
            args["initial_input"]
                .as_str()
                .context("terminal initial_input must be a string")?
        };
        ensure!(
            initial.len() <= MAX_INPUT,
            "one terminal write cannot exceed 1 MiB"
        );
        let fallback = flag(args, "force_pipe_fallback", false)?;
        let mut fingerprint = json!({"profile":profile,"argv":argv,"cwd":cwd,"cols":cols,"rows":rows,
            "environment":delta,"initial_input":initial,"force_pipe_fallback":fallback});
        fingerprint.sort_all_objects();
        let launch_fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&fingerprint)?));
        let initial_write_id = if initial.is_empty() {
            String::new()
        } else {
            new_execution_id("input")?
        };
        let pty = !fallback && Process::pty_available();
        let transport = if pty {
            Transport::Pty
        } else {
            Transport::PipeFallback
        };
        let mut capabilities = json!({
            "true_pty":pty, "ansi":pty, "cursor_motion":pty, "unicode":true, "resize":pty,
            "foreground_interrupt":pty || cfg!(unix), "backend_restart_survival":false,
            "ownership":"rust_backend", "profile_host_kind":host_kind, "reconnect_same_backend":true,
            "durable_output_replay":true,
        });
        if !pty {
            capabilities["degraded_reason"] = if fallback {
                "pipe fallback explicitly requested"
            } else {
                "PTY unavailable on this host"
            }
            .into();
        }
        let spec = SpawnSpec {
            argv,
            cwd: cwd.clone(),
            env: inherited(&delta),
            shell: false,
            transport,
            cols,
            rows,
        };
        spec.validate()?;
        Ok(Self {
            key: Key::new("terminal", &identity(args, "terminal_id", "term")?)?,
            spec,
            owner: normalize_owner(owner)?,
            recipe: json!({}),
            terminal: Some(TerminalLaunch {
                profile,
                cwd,
                cols,
                rows,
                launch_fingerprint,
                initial_write_id,
            }),
            capabilities,
            initial: initial.as_bytes().to_vec(),
            close_input: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn git_bash_never_selects_the_system_wsl_launcher() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = |name: &str| -> Result<PathBuf> {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, b"")?;
            Ok(path)
        };
        let system = file("Windows/System32/bash.exe")?;
        assert!(find_git_bash(Vec::new(), None, Some(&system)).is_none());
        let installed = file("Program Files/Git/bin/bash.exe")?;
        assert_eq!(
            find_git_bash(
                vec![dir.path().join("Program Files/Git")],
                None,
                Some(&system)
            ),
            Some(installed)
        );
        let portable = file("portable/Git/usr/bin/bash.exe")?;
        let git = file("portable/Git/cmd/git.exe")?;
        assert_eq!(
            find_git_bash(Vec::new(), Some(&git), Some(&system)),
            Some(portable.clone())
        );
        assert_eq!(
            find_git_bash(Vec::new(), None, Some(&portable)),
            Some(portable)
        );
        Ok(())
    }
}
