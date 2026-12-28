use super::{identity, safe_text, single_link, Directory, MAX_TEXT};
use crate::files::{directory, hash, missing, name, signature};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Component, Path};

fn descriptor(dir: &Directory) -> Result<Value> {
    let (device, inode) = identity(dir)?;
    Ok(json!({"device":device.to_string(),"inode":inode.to_string()}))
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    let local = path.strip_prefix(root)?;
    let text = local.to_str().context("invalid output")?;
    ensure!(
        root.is_absolute()
            && (1..=1024).contains(&text.len())
            && safe_text(text, true)
            && crate::display::redact(text) == text,
        "unsafe output path"
    );
    let mut names = Vec::new();
    for component in local.components() {
        let Component::Normal(name) = component else {
            anyhow::bail!("invalid output component")
        };
        let name = name.to_str().context("invalid output name")?;
        ensure!(
            !name.eq_ignore_ascii_case(".git")
                && !name.starts_with(".variant1-patch-")
                && !name.contains([':', '\\']),
            "invalid output name"
        );
        names.push(name);
    }
    ensure!(!names.is_empty(), "empty output name");
    Ok(names.join("/"))
}

pub(crate) fn output_identity(root: &Path, path: &Path) -> Result<Value> {
    relative(root, path)?;
    Ok(
        json!({"project_identity":descriptor(&Directory::open(root,false)?)?,
        "parent":descriptor(&directory(path,false)?)?}),
    )
}

fn verify(
    root: &Path,
    path: &Path,
    project: &Value,
    file: &Value,
    budget: &mut usize,
) -> Result<&'static str> {
    let project_dir = Directory::open(root, false)?;
    ensure!(*project == descriptor(&project_dir)?, "project replaced");
    let dir = directory(path, false)?;
    ensure!(file["parent"] == descriptor(&dir)?, "parent replaced");
    let parent_current = || -> Result<()> {
        ensure!(
            *project == descriptor(&Directory::open(root, false)?)?
                && file["parent"] == descriptor(&directory(path, false)?)?,
            "workspace changed"
        );
        Ok(())
    };
    let expected = &file["after_sha256"];
    let filename = name(path)?;
    let handle = match dir.read(filename) {
        Ok(f) => f,
        Err(e) if missing(&e) => {
            parent_current()?;
            return Ok(if expected.is_null() {
                "current"
            } else {
                "missing"
            });
        }
        Err(e) => return Err(e),
    };
    let start = signature(&handle)?;
    ensure!(
        single_link(&handle)? && start.1 <= MAX_TEXT as u64 && start.1 <= *budget as u64,
        "unverified output"
    );
    *budget -= start.1 as usize;
    let mut bytes = Vec::new();
    (&handle).take(start.1 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == start.1
            && signature(&handle)? == start
            && single_link(&handle)?
            && signature(&dir.read(filename)?)? == start,
        "unstable output"
    );
    parent_current()?;
    Ok(if *expected == hash(&bytes) {
        "current"
    } else {
        "changed"
    })
}

pub(crate) fn verify_output(
    root: &Path,
    project: &Value,
    file: &Value,
    recheck: bool,
    budget: &mut usize,
) -> Option<(String, &'static str)> {
    let path = Path::new(file["path"].as_str()?);
    let text = relative(root, path).ok()?;
    let status = if !recheck {
        "earlier"
    } else if project.is_object() && file["parent"].is_object() {
        verify(root, path, project, file, budget).unwrap_or("unverified")
    } else {
        "unverified"
    };
    Some((text, status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn turn_changes_require_proof_and_read_budget_even_if_the_bytes_match() -> Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path().canonicalize()?;
        let path = cwd.join("result.csv");
        fs::write(&path, "value")?;
        let identity = output_identity(&cwd, &path)?;
        let project = &identity["project_identity"];
        let file = json!({"path":path,"after_sha256":hash(b"value"),"parent":identity["parent"]});
        let check = |proof: &Value, file: &Value, latest, mut budget| {
            verify_output(&cwd, proof, file, latest, &mut budget)
                .unwrap()
                .1
        };
        assert_eq!(check(project, &file, true, 5), "current");
        assert_eq!(check(project, &file, true, 4), "unverified");
        assert_eq!(check(&Value::Null, &file, true, 5), "unverified");
        assert_eq!(check(project, &file, false, 5), "earlier");
        let legacy = json!({"path":path,"after_sha256":hash(b"value")});
        assert_eq!(check(project, &legacy, true, 5), "unverified");
        for invalid in [
            "../foreign",
            "a/.git/b",
            ".variant1-patch-0",
            "hidden\u{202e}file",
            "password=fixture",
        ] {
            assert!(relative(&cwd, &cwd.join(invalid)).is_err());
        }
        Ok(())
    }

    #[test]
    fn turn_changes_do_not_accept_a_replaced_parent_with_identical_contents() -> Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path().canonicalize()?;
        let parent = cwd.join("exports");
        fs::create_dir(&parent)?;
        let path = parent.join("report");
        fs::write(&path, "same")?;
        let proof = output_identity(&cwd, &path)?;
        let file = json!({"path":path,"after_sha256":hash(b"same"),"parent":proof["parent"]});
        fs::rename(&parent, cwd.join("earlier"))?;
        fs::create_dir(&parent)?;
        fs::write(&path, "same")?;
        let mut budget = 1024;
        let row =
            verify_output(&cwd, &proof["project_identity"], &file, true, &mut budget).unwrap();
        assert_eq!(row, ("exports/report".into(), "unverified"));
        assert_eq!(budget, 1024);
        Ok(())
    }
}
