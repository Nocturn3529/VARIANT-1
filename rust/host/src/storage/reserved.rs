use super::{sidecar, BAD, SIDECARS};
use anyhow::{ensure, Context, Result};
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "macos")]
fn normalized(text: &str) -> Result<String> {
    use objc2_core_foundation::{CFMutableString, CFString, CFStringNormalizationForm};
    if text.is_ascii() {
        return Ok(text.to_owned());
    }
    let copy = CFMutableString::new_copy(None, 0, Some(&CFString::from_str(text))).context(BAD)?;
    unsafe { CFMutableString::normalize(Some(&copy), CFStringNormalizationForm::D) };
    Ok(copy.to_string())
}

fn key(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        BAD
    );
    let path = std::path::absolute(path)?;
    #[cfg(target_os = "macos")]
    let path = ["/var", "/etc", "/tmp"]
        .iter()
        .find_map(|name| {
            path.strip_prefix(name)
                .ok()
                .map(|tail| Path::new("/private").join(&name[1..]).join(tail))
        })
        .unwrap_or(path);
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(text) = path.to_str() {
        use unicode_casefold::UnicodeCaseFold;
        #[cfg(target_os = "macos")]
        let text = normalized(text)?;
        #[cfg(windows)]
        let text = text.trim_start_matches(r"\\?\");
        return Ok(PathBuf::from(text.case_fold().collect::<String>()));
    }
    Ok(path)
}

#[derive(Default)]
struct Files(Vec<PathBuf>);

impl Files {
    fn insert(&mut self, path: PathBuf) -> Result<()> {
        let path = key(&path)?;
        ensure!(
            self.0
                .iter()
                .all(|other| !path.starts_with(other) && !other.starts_with(&path)),
            BAD
        );
        self.0.push(path);
        Ok(())
    }

    fn database(&mut self, path: PathBuf, owned: bool) -> Result<()> {
        if owned {
            self.insert(sidecar(&path, ".owner.lock"))?;
        }
        for suffix in SIDECARS {
            self.insert(sidecar(&path, suffix))?;
        }
        self.insert(path)
    }

    fn pair(&mut self, default: PathBuf, selected: PathBuf, owned: bool) -> Result<()> {
        if key(&selected)? != key(&default)? {
            self.database(default, owned)?;
        }
        self.database(selected, owned)
    }
}

pub(super) fn check(
    root: &Path,
    record: &Path,
    packaged: bool,
    chat: PathBuf,
    work: PathBuf,
    snapshots: PathBuf,
) -> Result<()> {
    let data = root.join("data");
    let mut files = Files::default();
    files.insert(record.to_owned())?;
    if key(record)? != key(&root.join("backend.json"))? {
        files.insert(root.join("backend.json"))?;
    }
    files.database(root.join("config/messaging.sqlite3"), false)?;
    for name in variant1_workbench_files::activation::files() {
        files.insert(root.join(name))?;
    }
    for name in [
        "desktop.lock",
        "desktop.python.ready.lock",
        "desktop.python.focus.lock",
        "desktop.adapter.ready.lock",
        "desktop.adapter.focus.lock",
        "config/llm_config.json",
        "config/llm_config.json.lock",
        "config/tools.json",
        "config/tools.json.lock",
        "config/messaging.json",
        "config/.native-messaging.lock",
        "config/automations.json",
        "private/secretstore.key",
        "private/secretstore.issued",
        "private/credential-access",
    ] {
        files.insert(root.join(name))?;
    }
    for name in [
        ".host-lifecycle.lock",
        ".host-writer.lock",
        "astb/kernels.owner.lock",
        "astb/kernels",
        "astb/mutation-workers",
        "astb/kernel-cells.sqlite3.owner.lock",
        "browser/operations/profile.key",
        "browser/operations.identity",
    ] {
        files.insert(data.join(name))?;
    }
    for name in [
        "astb/astb.sqlite3",
        "astb/kernel-cells.sqlite3",
        "astb/kernel-mounts.sqlite3",
        "astb/artifacts/artifact-grants.sqlite3",
        "astb/catalog-releases/artifact-grants.sqlite3",
        "session-context.sqlite3",
        "extensions/mcp-requests.sqlite3",
        "extensions/extensions.sqlite3",
        "browser/operations/journal.sqlite3",
        "model-usage.sqlite3",
    ] {
        files.database(data.join(name), false)?;
    }
    let receipts = super::location(root, &data.join("astb/kernel-tool-receipts.sqlite3"), false)?;
    files.database(receipts, true)?;
    let work_dir = work.parent().context(BAD)?;
    files.insert(work_dir.join(".native-work.lock"))?;
    if key(work_dir)? != key(&data.join("work"))? {
        files.insert(data.join("work/.native-work.lock"))?;
    }
    files.pair(
        data.join("conversations/conversations.sqlite3"),
        chat,
        false,
    )?;
    files.pair(data.join("agent/snapshots.sqlite3"), snapshots, false)?;
    files.pair(data.join("work/work.sqlite3"), work, false)?;
    let selected = |name: &str, default: &Path| {
        if packaged {
            return default.to_owned();
        }
        std::env::var_os(name)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default.to_owned())
    };
    for (var, name, owned) in [
        ("VARIANT1_EXECUTION_DB", "execution/execution.sqlite3", true),
        ("VARIANT1_CODING_DB", "coding/coding.sqlite3", true),
        (
            "VARIANT1_BROWSER_FABRIC_DB",
            "browser/browser-fabric.sqlite3",
            false,
        ),
    ] {
        let path = data.join(name);
        let current = selected(var, &path);
        files.pair(path, current, owned)?;
    }
    for (var, name) in [
        ("VARIANT1_CODING_WORKTREE_ROOT", "coding/worktrees"),
        ("VARIANT1_BROWSER_PROFILE_ROOT", "browser/profiles"),
    ] {
        let dir = data.join(name);
        let current = selected(var, &dir);
        if !key(&current)?.starts_with(key(&dir)?) {
            files.insert(current)?;
        }
        files.insert(dir)?;
    }
    Ok(())
}
