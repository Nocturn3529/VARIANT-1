use super::*;
use regex::{Captures, Regex};
use std::env;
use std::fmt::Write;
use std::sync::LazyLock;

pub(super) fn repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut result = String::with_capacity(text.len() + 2);
    result.push(quote);
    for c in text.chars() {
        match c {
            '\t' => result.push_str("\\t"),
            '\r' => result.push_str("\\r"),
            '\n' => result.push_str("\\n"),
            c if c == quote || c == '\\' => {
                result.push('\\');
                result.push(c);
            }
            c if c.is_control() || c != ' ' && c.is_whitespace() => {
                let n = u32::from(c);
                if n <= 255 {
                    let _ = write!(&mut result, "\\x{n:02x}");
                } else {
                    let _ = write!(&mut result, "\\u{n:04x}");
                }
            }
            c => result.push(c),
        }
    }
    result.push(quote);
    result
}

fn stringify(value: &Value, quoted: bool) -> String {
    match value {
        Value::String(s) if quoted => repr(s),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Array(items) => {
            let values = items.iter().map(|v| stringify(v, true)).collect::<Vec<_>>();
            format!("[{}]", values.join(", "))
        }
        Value::Object(items) => {
            let pairs = items
                .iter()
                .map(|(k, v)| format!("{}: {}", repr(k), stringify(v, true)))
                .collect::<Vec<_>>();
            format!("{{{}}}", pairs.join(", "))
        }
    }
}

fn boolean(raw: &Value) -> Option<bool> {
    if let Some(n) = raw.as_f64() {
        return (n == 1.0 || n == 0.0).then_some(n == 1.0);
    }
    if let Some(flag) = raw.as_bool() {
        return Some(flag);
    }
    match raw.as_str()?.trim().to_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "y" => Some(true),
        "0" | "false" | "no" | "off" | "n" => Some(false),
        _ => None,
    }
}

fn number(raw: &Value) -> Option<f64> {
    raw.as_f64()
        .or_else(|| raw.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}

fn coerce(key: &str, raw: &Value, spec: &Value) -> Result<Value> {
    ensure!(!raw.is_null(), "run_command.{key}: null is not allowed");
    let value = match spec["type"].as_str() {
        Some("string") if raw.is_array() => raw
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| stringify(v, false))
            .collect::<String>()
            .into(),
        Some("string") if !raw.is_object() => stringify(raw, false).into(),
        Some("boolean") => boolean(raw)
            .with_context(|| format!("run_command.{key}: must be a boolean"))?
            .into(),
        Some("integer") => {
            let n = if let Some(s) = raw.as_str() {
                s.trim().parse().ok()
            } else {
                raw.as_i64().or_else(|| number(raw).map(|n| n as i64))
            };
            Value::from(n.with_context(|| format!("run_command.{key}: must be an integer"))?)
        }
        Some("number") => number(raw)
            .with_context(|| format!("run_command.{key}: must be a finite number"))?
            .into(),
        Some("object") if raw.is_object() => raw.clone(),
        Some("array")
            if raw
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string)) =>
        {
            raw.clone()
        }
        _ => bail!("run_command.{key}: invalid argument type"),
    };
    if let Some(options) = spec["enum"].as_array() {
        ensure!(
            options.contains(&value),
            "run_command.{key}: unsupported value {value}"
        );
    }
    if let Some(n) = value.as_f64() {
        if let Some(min) = spec["minimum"].as_f64() {
            ensure!(n >= min, "run_command.{key}: violates minimum={min}");
        }
        if let Some(max) = spec["maximum"].as_f64() {
            ensure!(n <= max, "run_command.{key}: violates maximum={max}");
        }
    }
    Ok(value)
}

pub(super) fn validate(args: &Value) -> Result<Value> {
    let mut result = json!({});
    for (key, raw) in args
        .as_object()
        .context("run_command: arguments must be an object")?
    {
        let spec = RUN_COMMAND["params"]
            .get(key)
            .with_context(|| format!("run_command: unknown argument: {key}"))?;
        result[key] = coerce(key, raw, spec)?;
    }
    Ok(result)
}

pub(super) fn environment(args: &Value, project: &Value, noninteractive: bool) -> Value {
    let mut vars = if noninteractive {
        json!({
            "NO_COLOR": "1", "TERM": "dumb", "CLICOLOR": "0", "FORCE_COLOR": "0",
            "GIT_TERMINAL_PROMPT": "0", "GIT_PAGER": "cat", "GIT_EDITOR": "true",
            "GIT_SEQUENCE_EDITOR": "true", "GIT_ASKPASS": "true", "SSH_ASKPASS_REQUIRE": "never",
            "EDITOR": "true", "VISUAL": "true", "PAGER": "cat", "DEBIAN_FRONTEND": "noninteractive",
        })
    } else {
        json!({})
    };
    for delta in [&project["variables"], &args["environment"]]
        .into_iter()
        .filter_map(Value::as_object)
    {
        for (key, value) in delta {
            vars[key] = stringify(value, false).into();
        }
    }
    vars
}

fn expand(raw: &str) -> String {
    static ENV: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(if cfg!(windows) {
            r"\$(?:\{([^}]+)\}|([a-zA-Z_0-9-]+))|%([^%]+)%"
        } else {
            r"\$(?:\{([^}]+)\}|([a-zA-Z_0-9]+))"
        })
        .expect("environment expansion pattern")
    });
    let mut value = raw.to_owned();
    if raw == "~" || raw.starts_with("~/") || cfg!(windows) && raw.starts_with("~\\") {
        if let Some(home) = env::home_dir() {
            value = format!("{}{}", home.display(), &raw[1..]);
        }
    }
    ENV.replace_all(&value, |groups: &Captures<'_>| {
        groups
            .iter()
            .skip(1)
            .flatten()
            .next()
            .filter(|key| variant1_execution_hosts::child_variable(key.as_str()))
            .and_then(|key| env::var(key.as_str()).ok())
            .unwrap_or_else(|| groups[0].to_owned())
    })
    .into_owned()
}

pub(super) fn resolve_cwd(root: &Path, raw: &str) -> Result<PathBuf> {
    let mut path = if raw.is_empty() {
        root.to_owned()
    } else if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        let relative = PathBuf::from(expand(raw));
        let mut joined = root.join(&relative);
        if !relative.is_absolute() && joined.symlink_metadata().is_err() {
            let mut parts = relative
                .components()
                .filter(|part| *part != std::path::Component::CurDir);
            if let (Some(name), Some(first)) = (root.file_name(), parts.next()) {
                if name.eq_ignore_ascii_case(first.as_os_str()) {
                    joined = root.join(parts.collect::<PathBuf>());
                }
            }
        }
        joined
    };
    path = std::fs::canonicalize(&path)
        .with_context(|| format!("cwd is not a directory: {}", path.display()))?;
    ensure!(path.is_dir(), "cwd is not a directory: {}", path.display());
    let text = path.to_str().context("cwd is not Unicode")?;
    if cfg!(windows) {
        if let Some(tail) = text.strip_prefix(r"\\?\") {
            return Ok(match tail.strip_prefix(r"UNC\") {
                Some(unc) => PathBuf::from(format!(r"\\{unc}")),
                None => PathBuf::from(tail),
            });
        }
    }
    Ok(path)
}

#[cfg(not(windows))]
pub(super) fn shell(command: &str) -> (Vec<Value>, &'static str) {
    (
        vec!["/bin/sh".into(), "-lc".into(), command.into()],
        "/bin/sh",
    )
}

#[cfg(windows)]
pub(super) fn shell(command: &str) -> (Vec<Value>, &'static str) {
    let root = env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let exe = root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let script = format!("[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new(); $OutputEncoding=[System.Text.UTF8Encoding]::new(); $ErrorActionPreference='Stop'; {command}");
    (
        vec![
            exe.to_string_lossy().into_owned().into(),
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            script.into(),
        ],
        "PowerShell",
    )
}
