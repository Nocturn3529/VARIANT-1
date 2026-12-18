use super::{binding, canonical, resolve, state, write, SessionHead, SessionStore};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

const STALE: &str = "project_review_stale";
const INVALID: &str = "invalid_project_root";

fn unix_root(raw: &str) -> bool {
    raw.strip_prefix('/').is_some_and(|tail| {
        tail.is_empty()
            || tail.strip_suffix('/').unwrap_or(tail).split('/').all(|piece| {
                !matches!(piece, "" | "." | "..")
                    && !piece.chars().any(|c| {
                        c.is_control()
                            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
                    })
            })
    })
}

pub(super) fn foreign(value: &Value) -> bool {
    value.as_object().is_some_and(|fields| {
        fields
            .keys()
            .all(|key| matches!(key.as_str(), "root" | "name"))
            && fields.get("name").is_none_or(Value::is_string)
            && value["root"]
                .as_str()
                .is_some_and(SessionStore::foreign_project_root)
    })
}

#[cfg(unix)]
struct Pin(variant1_runtime::artifacts::files::Directory);

#[cfg(unix)]
impl Pin {
    fn open(path: &Path) -> Result<Self> {
        Ok(Self(variant1_runtime::artifacts::files::Directory::open(
            path, false,
        )?))
    }

    fn same(&self, other: &Self) -> Result<bool> {
        self.0.same_directory(&other.0)
    }
}

#[cfg(windows)]
struct Pin(variant1_workbench_files::windows::Node, Vec<std::fs::File>);

#[cfg(windows)]
impl Pin {
    fn open(path: &Path) -> Result<Self> {
        let (node, handles) = variant1_workbench_files::windows::pin_project(path)?;
        Ok(Self(node, handles))
    }

    fn same(&self, other: &Self) -> Result<bool> {
        Ok(!self.1.is_empty() && self.0 == other.0)
    }
}

pub struct ProjectRebind {
    head: SessionHead,
    prior: Value,
    revision: i64,
    input: PathBuf,
    resolved: PathBuf,
    pin: Pin,
}

impl SessionStore {
    pub fn foreign_project_binding(value: &Value) -> bool {
        foreign(value)
    }

    pub fn foreign_project_root(raw: &str) -> bool {
        if cfg!(windows) {
            unix_root(raw) && !raw.contains(['\\', ':'])
        } else {
            variant1_workbench_files::is_windows_project_path(raw)
        }
    }

    pub fn prepare_project_rebind(
        &self,
        chat: &str,
        root: &str,
        revision: i64,
    ) -> Result<ProjectRebind> {
        let (head, prior) = self.read(|snapshot| {
            let head = resolve(snapshot.db, chat)?;
            let (prior, current) = state(snapshot.db, &head)?;
            ensure!(
                current == revision && revision < i64::MAX && foreign(&prior),
                STALE
            );
            Ok((head, prior))
        })?;
        let input = PathBuf::from(root);
        ensure!(
            input.is_absolute() && (cfg!(windows) || unix_root(root)),
            INVALID
        );
        let pin = Pin::open(&input).context(INVALID)?;
        let resolved = canonical(&input);
        ensure!(
            resolved.to_str().is_some() && pin.same(&Pin::open(&resolved)?)?,
            INVALID
        );
        Ok(ProjectRebind {
            head,
            prior,
            revision,
            input,
            resolved,
            pin,
        })
    }

    pub fn commit_project_rebind<T>(
        &self,
        change: ProjectRebind,
        authorize: impl FnOnce() -> Result<T>,
    ) -> Result<(Value, T)> {
        self.mutate(&change.head.session_id, |tx, head| {
            let (prior, revision) = state(tx, head)?;
            ensure!(
                head == &change.head && revision == change.revision && prior == change.prior,
                STALE
            );
            let result = write(tx, head, binding(&change.resolved, None), revision)?;
            let fresh = Pin::open(&change.input).context(STALE)?;
            ensure!(
                change.pin.same(&fresh)? && canonical(&change.input) == change.resolved,
                STALE
            );
            Ok((result, authorize()?))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn foreign_roots_do_not_include_relative_or_device_paths() {
        for foreign in [
            "",
            "../local",
            "./project",
            "C:relative",
            r"\path",
            r"\\.\NUL",
            r"C:\folder\..\project",
            "/project/../other",
            "//host",
            "/a:stream",
            "not\0valid",
        ] {
            assert!(!SessionStore::foreign_project_root(foreign));
        }
        assert_eq!(
            SessionStore::foreign_project_root("/data/東京"),
            cfg!(windows)
        );
        for path in [
            r"C:\data\東京",
            r"\\host\share",
            r"\\?\UNC\host\share",
            "d:/src",
        ] {
            assert_eq!(SessionStore::foreign_project_root(path), cfg!(unix));
        }
    }

    #[test]
    fn foreign_binding_requires_the_exact_saved_shape() {
        let root = if cfg!(windows) {
            "/data/old"
        } else {
            r"C:\Old"
        };
        for valid in [json!({"root":root}), json!({"root":root,"name":"Original"})] {
            assert!(SessionStore::foreign_project_binding(&valid));
        }
        for malformed in [
            Value::Null,
            json!(root),
            json!({"root":root,"name":null}),
            json!({"name":"Original"}),
            json!({"root":root,"other":true}),
            json!({"root":"relative"}),
        ] {
            assert!(!SessionStore::foreign_project_binding(&malformed));
        }
    }

    #[test]
    fn malformed_or_exhausted_revisions_are_never_rebindable() {
        assert!(std::env::var_os("VARIANT1_CONVERSATION_DB").is_none());
        let temp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(temp.path()).unwrap();
        let sid = store.active().unwrap().session_id;
        let path = temp.path().to_str().unwrap();
        store.set_project_snapshot(&sid, Some(path)).unwrap();
        let root = if cfg!(windows) {
            "/data/old"
        } else {
            r"C:\Old"
        };
        let replace = |revision: Value| {
            store.mutate(&sid, |tx, _| {
                let state = json!({"project":{"root":root},"project_revision":revision});
                tx.execute("UPDATE conversation_session_state SET state_json=? WHERE runtime_chat_id=?",
                    rusqlite::params![state.to_string(),sid])?;
                Ok(())
            }).unwrap();
        };
        for invalid in [
            json!(true),
            json!(false),
            Value::Null,
            json!("1"),
            json!(1.5),
            json!(-1),
            json!(i64::MAX),
            json!(u64::MAX),
        ] {
            let expected = i64::from(invalid.as_bool().unwrap_or_default());
            replace(json!(expected));
            let prepared = store.prepare_project_rebind(&sid, path, expected).unwrap();
            replace(invalid.clone());
            for row in [
                store.list().unwrap().remove(0),
                store.get(&sid).unwrap().unwrap(),
            ] {
                assert_eq!(row["project"], Value::Null);
                assert!(row.get("project_rebind_required").is_none(), "{invalid}");
            }
            assert!(store.prepare_project_rebind(&sid, path, expected).is_err());
            assert!(store.commit_project_rebind(prepared, || Ok(())).is_err());
        }
    }

    #[test]
    fn changing_the_record_or_losing_the_window_rolls_back_the_project_update() {
        assert!(std::env::var_os("VARIANT1_CONVERSATION_DB").is_none());
        let temp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(temp.path()).unwrap();
        let sid = store.active().unwrap().session_id;
        let folder = temp.path().join("chosen");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.to_str().unwrap();
        store.set_project_snapshot(&sid, Some(path)).unwrap();
        let root = if cfg!(windows) {
            "/Users/old"
        } else {
            r"C:\Old"
        };
        let set = |label: &str| {
            store.mutate(&sid, |tx, _| {
                let value = json!({"root":root,"name":label});
                tx.execute("UPDATE conversation_session_state SET state_json=json_set(state_json,'$.project',json(?)) WHERE runtime_chat_id=?",
                           rusqlite::params![value.to_string(),sid])?;
                Ok(())
            }).unwrap();
        };
        set("Before");
        let prepare = || store.prepare_project_rebind(&sid, path, 1).unwrap();
        let stale = prepare();
        set("Other");
        assert!(store.commit_project_rebind(stale, || Ok(())).is_err());
        assert!(store
            .commit_project_rebind(prepare(), || -> Result<()> {
                anyhow::bail!("disconnected")
            })
            .is_err());
        assert!(store.get_project(&sid).is_err());
        assert!(store.project_snapshot(&sid).is_err());
        assert!(store.set_project_snapshot(&sid, None).is_err());
        #[cfg(unix)]
        {
            let original = prepare();
            std::fs::rename(&folder, temp.path().join("moved")).unwrap();
            std::fs::create_dir(&folder).unwrap();
            assert!(store.commit_project_rebind(original, || Ok(())).is_err());
        }
        let result = store.commit_project_rebind(prepare(), || Ok(())).unwrap().0;
        assert_eq!(result["project_revision"], 2);
        assert_eq!(result["project"]["name"], "chosen");
    }
}
