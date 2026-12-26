mod rebind;

use super::{now, store::resolve, trimmed, SessionHead, SessionStore};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};

fn input_path(raw: &str) -> PathBuf {
    if Path::new(raw).is_absolute() {
        return PathBuf::from(raw);
    }
    let input = trimmed(raw);
    let input = match (Path::new(input).strip_prefix("~"), std::env::home_dir()) {
        (Ok(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => input.to_owned(),
    };
    let mut path = String::new();
    let mut rest = input.as_str();
    while let Some(index) = rest.find(|c| c == '$' || (cfg!(windows) && c == '%')) {
        path.push_str(&rest[..index]);
        rest = &rest[index..];
        let tail = &rest[1..];
        let variable = if rest.starts_with('%') {
            tail.find('%').map(|n| (&tail[..n], n + 2))
        } else if let Some(inner) = tail.strip_prefix('{') {
            inner.find('}').map(|n| (&inner[..n], n + 3))
        } else {
            let n = tail
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
                .count();
            (n > 0).then_some((&tail[..n], n + 1))
        };
        let (key, used) = variable.unwrap_or(("", 1));
        let value = variant1_execution_hosts::directory_variable(key);
        path.push_str(value.as_deref().unwrap_or(&rest[..used]));
        rest = &rest[used..];
    }
    path.push_str(rest);
    PathBuf::from(path)
}

fn canonical(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            part => clean.push(part),
        }
    }
    for parent in clean.ancestors() {
        if let Ok(mut resolved) = parent.canonicalize() {
            if let Ok(suffix) = clean.strip_prefix(parent) {
                if !suffix.as_os_str().is_empty() {
                    resolved.push(suffix);
                }
            }
            #[cfg(windows)]
            if !path.as_os_str().to_string_lossy().starts_with(r"\\?\") {
                let text = resolved.to_string_lossy();
                if let Some(tail) = text.strip_prefix(r"\\?\UNC\") {
                    return PathBuf::from(format!(r"\\{tail}"));
                }
                if let Some(tail) = text.strip_prefix(r"\\?\") {
                    return PathBuf::from(tail);
                }
            }
            return resolved;
        }
    }
    clean
}

fn binding(path: &Path, name: Option<&str>) -> Value {
    let name = name
        .filter(|s| !s.is_empty())
        .or_else(|| path.file_name().and_then(|p| p.to_str()))
        .or_else(|| path.to_str())
        .unwrap_or_default();
    json!({"root":path,"name":name})
}

pub(super) fn stored(value: &Value) -> Value {
    let Some(root) = value["root"]
        .as_str()
        .map(Path::new)
        .filter(|p| p.is_absolute())
    else {
        return Value::Null;
    };
    binding(root, value["name"].as_str())
}

#[cfg(windows)]
fn local_folder(path: &Path) -> Result<Vec<std::fs::File>> {
    let raw = path.to_str().context("invalid project path")?;
    let drive = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let (_, handles) = variant1_workbench_files::windows::pin_project(Path::new(drive))?;
    Ok(handles)
}

fn saved_directory(root: &Path) -> Result<PathBuf> {
    #[cfg(unix)]
    let _folder = variant1_runtime::artifacts::files::Directory::open(root, false)?;
    #[cfg(windows)]
    let _folder = local_folder(root)?;
    let resolved = root.canonicalize()?;
    #[cfg(unix)]
    ensure!(resolved == root, "project folder changed");
    Ok(resolved)
}

pub(super) fn project_fields(target: &mut Value, raw: &Value, revision: Option<&Value>) {
    let revision = revision.map_or(Some(0), Value::as_i64);
    if rebind::foreign(raw) {
        target["project"] = Value::Null;
        target["project_revision"] = json!(revision);
        if revision.is_some_and(|n| (0..i64::MAX).contains(&n)) {
            target["project_rebind_required"] = true.into();
        }
    } else {
        target["project"] = stored(raw);
        target["project_revision"] = revision.unwrap_or_default().into();
    }
}

fn write(tx: &Connection, head: &SessionHead, project: Value, revision: i64) -> Result<Value> {
    let revision = revision
        .checked_add(1)
        .context("project revision exhausted")?;
    let changed = tx.execute(
                    "INSERT INTO conversation_session_state(runtime_chat_id,branch_id,state_json,updated_at)
                     VALUES(?1,?2,json_object('project',json(?3),'project_revision',?4),?5)
                     ON CONFLICT(runtime_chat_id) DO UPDATE SET
                       state_json=CASE WHEN ?3='null' THEN json_remove(json_set(state_json,'$.project_revision',?4),'$.project')
                            ELSE json_set(state_json,'$.project',json(?3),'$.project_revision',?4) END,
                       version=version+1,updated_at=?5
                     WHERE branch_id=?2 AND json_type(state_json)='object'",
                    params![head.session_id, head.branch_id, project.to_string(), revision, now()?],
                )?;
    ensure!(changed == 1, "invalid session state");
    Ok(json!({"project":project,"project_revision":revision}))
}

fn selected(raw: Option<&str>) -> Result<Value> {
    let path = input_path(raw.unwrap_or_default());
    if path.as_os_str().is_empty() {
        return Ok(Value::Null);
    }
    ensure!(path.is_absolute(), "project_root_not_absolute");
    #[cfg(windows)]
    let _folder = local_folder(&path).context("project_root_not_directory")?;
    let path = canonical(&path);
    ensure!(
        path.is_dir() && path.to_str().is_some(),
        "project_root_not_directory"
    );
    Ok(binding(&path, None))
}

pub(super) fn state(db: &Connection, head: &SessionHead) -> Result<(Value, i64)> {
    let current = db
        .query_row(
            "SELECT branch_id, json_type(state_json), state_json -> '$.project',
                coalesce(json_extract(state_json,'$.project_revision'),0), json_type(state_json,'$.project_revision')
         FROM conversation_session_state WHERE runtime_chat_id=?",
            [&head.session_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((branch, kind, data, revision, revision_type)) = current else {
        return Ok((Value::Null, 0));
    };
    ensure!(
        branch == head.branch_id && kind == "object" && revision >= 0,
        "invalid session state"
    );
    let value: Value = serde_json::from_str(data.as_deref().unwrap_or("null"))?;
    ensure!(
        matches!(revision_type.as_deref(), None | Some("integer")) || !rebind::foreign(&value),
        "invalid project revision"
    );
    Ok((value, revision))
}

impl SessionStore {
    pub fn validate_project(root: Option<&str>) -> Result<Option<Value>> {
        let project = selected(root)?;
        Ok(project.is_object().then_some(project))
    }

    pub fn project_snapshot(&self, sid: &str) -> Result<Value> {
        self.project_workspace(sid).map(|(binding, _)| binding)
    }

    pub fn project_workspace(&self, sid: &str) -> Result<(Value, Option<PathBuf>)> {
        self.project_workspace_at_head(sid)
            .map(|(_, binding, root)| (binding, root))
    }

    pub fn project_workspace_at_head(
        &self,
        sid: &str,
    ) -> Result<(SessionHead, Value, Option<PathBuf>)> {
        self.read(|snapshot| {
            let head = resolve(snapshot.db, sid)?;
            let (raw, revision) = state(snapshot.db, &head)?;
            ensure!(
                !Self::foreign_project_binding(&raw) || !(0..i64::MAX).contains(&revision),
                "project_rebind_required"
            );
            let project = stored(&raw);
            let location = if raw.is_null() {
                None
            } else {
                let root = project["root"]
                    .as_str()
                    .context("project_binding_corrupt")?;
                Some(saved_directory(Path::new(root)).context("project_root_unavailable")?)
            };
            Ok((
                head,
                json!({"project":project, "project_revision":revision}),
                location,
            ))
        })
    }

    pub fn get_project(&self, sid: &str) -> Result<Option<Value>> {
        self.read(|snapshot| {
            let encoded = snapshot.db.query_row(
                "SELECT CASE WHEN json_valid(s.state_json) THEN s.state_json -> '$.project' END
                 FROM conversation_branch b JOIN conversation c ON c.conversation_id=b.conversation_id
                 JOIN conversation_session_state s ON s.runtime_chat_id=b.runtime_chat_id AND s.branch_id=b.branch_id
                 WHERE b.runtime_chat_id=? AND b.tombstoned_at IS NULL AND c.tombstoned_at IS NULL",
                [trimmed(sid)], |row|row.get::<_, Option<String>>(0),
            ).optional()?.flatten();
            let raw: Value = serde_json::from_str(encoded.as_deref().unwrap_or("null"))?;
            if raw.is_null() {
                return Ok(None);
            }
            let project = stored(&raw);
            ensure!(project.is_object(), "project_binding_corrupt");
            Ok(Some(project))
        })
    }

    pub fn set_project_snapshot(&self, sid: &str, root: Option<&str>) -> Result<Value> {
        let project = Self::validate_project(root)?.unwrap_or_default();
        self.mutate(sid, |tx, head| {
            let (raw, revision) = state(tx, head)?;
            ensure!(!rebind::foreign(&raw), "project_review_stale");
            if stored(&raw) == project {
                return Ok(json!({"project":project,"project_revision":revision}));
            }
            write(tx, head, project, revision)
        })
    }
}
