mod actions;
use super::{
    store::{finish, Operation},
    *,
};

const WORKTREE: &str = "SELECT * FROM coding_worktree WHERE worktree_id=?";

fn owns(scope: &Value) -> Result<()> {
    ensure!(
        [
            "chat_id",
            "workspace_id",
            "goal_id",
            "goal_run_id",
            "step_id"
        ]
        .iter()
        .any(|k| !text(scope, k).is_empty()),
        "worktree needs an owner"
    );
    Ok(())
}

fn allowed(row: &Value, requested: &Value) -> bool {
    let mut owner = row["scope"].clone();
    if let Some(map) = owner.as_object_mut() {
        map.remove("worktree_id");
    }
    (requested.get("worktree_id").is_none() || row["worktree_id"] == requested["worktree_id"])
        && visible(&owner, requested)
}

fn slug(value: &str) -> String {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase()
        .chars()
        .take(40)
        .collect()
}

fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn transition(
    db: &Connection,
    record: &Value,
    state: &str,
    updated: &Value,
    error: &str,
) -> Result<Value> {
    let id = required(record, "worktree_id")?;
    let revision = record["revision"]
        .as_u64()
        .context("missing worktree revision")?;
    let head = updated
        .get("head_oid")
        .map_or(text(record, "head_oid"), |_| text(updated, "head_oid"));
    let branch = updated
        .get("branch")
        .map_or(text(record, "branch"), |_| text(updated, "branch"));
    let dirty = updated.get("dirty").unwrap_or(&record["dirty"]) == true;
    let conflicted = updated.get("conflicted").unwrap_or(&record["conflicted"]) == true;
    let n = db.execute(
        "UPDATE coding_worktree SET state=?1,head_oid=?2,branch=?3,dirty=?4,conflicted=?5,last_error=?6,updated_at=?7,revision=revision+1,
        retired_at=CASE WHEN ?1='retired' THEN ?7 ELSE retired_at END WHERE worktree_id=?8 AND revision=?9 AND state=?10",
        params![state, head, branch, dirty, conflicted, error.chars().take(2000).collect::<String>(), now(), id, revision, required(record, "state")?],
    )?;
    ensure!(n == 1, "worktree revision changed");
    event(
        db,
        "worktree",
        id,
        revision + 1,
        state,
        &record["scope"],
        &json!({"head_oid":head,"branch":branch,"dirty":dirty,"conflicted":conflicted}),
    )?;
    one(db, WORKTREE, [id])
}

pub(super) fn slot(managed: &Path, repo: &str, id: &str) -> Result<PathBuf> {
    for name in [repo, id] {
        ensure!(
            (3..=81).contains(&name.len())
                && name.as_bytes()[0].is_ascii_lowercase()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "invalid managed identifier"
        );
    }
    let mut dir = Directory::open(managed, false)?;
    for name in [repo, id] {
        match dir.child(name, false) {
            Ok(child) => dir = child,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                break
            }
            Err(error) => return Err(error),
        }
    }
    Ok(managed.join(repo).join(id))
}

fn registered_path(row: &Value, target: &Path) -> bool {
    let registered = Path::new(text(row, "root"));
    #[cfg(windows)]
    {
        if registered == target {
            return true;
        }
        if let (Ok(a), Ok(b)) = (git::git_path(registered), git::git_path(target)) {
            return Path::new(a) == Path::new(b);
        }
        false
    }
    #[cfg(not(windows))]
    {
        registered == target
    }
}

impl CodingRuntime {
    fn target(&self, repo: &str, id: &str) -> Result<PathBuf> {
        slot(&self.0.managed, repo, id)
    }

    pub fn worktrees(
        &self,
        repo: &str,
        requested: Option<&Value>,
        retired: bool,
    ) -> Result<Vec<Value>> {
        let scope = requested.map(scope).transpose()?;
        let mut rows = self.rows("SELECT * FROM coding_worktree WHERE (?1='' OR repository_id=?1) AND (?2 OR state<>'retired') ORDER BY created_at DESC", params![repo, retired])?;
        if let Some(owner) = scope {
            rows.retain(|row| allowed(row, &owner))
        }
        Ok(rows)
    }
    pub fn worktree(&self, id: &str, requested: &Value) -> Result<Value> {
        let row = self.one(WORKTREE, [id])?;
        ensure!(
            allowed(&row, &owner_scope(requested)?),
            "worktree is outside the current scope"
        );
        Ok(row)
    }

    fn check_slot(&self, row: &Value, must_exist: bool) -> Result<PathBuf> {
        let target = self.target(
            required(row, "repository_id")?,
            required(row, "worktree_id")?,
        )?;
        ensure!(
            key(&target)? == key(Path::new(required(row, "root")?))?,
            "worktree root is outside its managed slot"
        );
        if must_exist {
            Directory::open(&target, false)?;
        }
        Ok(target)
    }

    pub(super) fn verified_tree(&self, row: &Value) -> Result<Value> {
        let root = self.check_slot(row, true)?;
        let repo = required(row, "repository_id")?;
        let main = self.root(repo)?;
        let mut actual = self
            .0
            .git
            .worktrees(&main)?
            .into_iter()
            .find(|v| registered_path(v, &root))
            .context("Git does not register the managed worktree")?;
        ensure!(actual["bare"] != true, "invalid managed worktree");
        let common = root
            .join(self.0.git.read(&root, &["rev-parse", "--git-common-dir"])?)
            .canonicalize()?;
        let recorded = self.repository(repo)?;
        ensure!(
            key(&common)? == key(Path::new(required(&recorded, "common_dir")?))?,
            "managed worktree resolves to a different repository"
        );
        let head = self.0.git.resolve(&root, "HEAD", true)?;
        ensure!(
            head.is_empty() || text(&actual, "head_oid").is_empty() || actual["head_oid"] == head,
            "worktree head changed"
        );
        actual["head_oid"] = head.into();
        let branch = text(&actual, "branch_ref")
            .trim_start_matches("refs/heads/")
            .to_owned();
        actual["branch"] = nullable(&branch).into();
        Ok(actual)
    }

    pub fn reconcile(&self, repo: &str) -> Result<Vec<Value>> {
        let _guard = lock(&self.0.changes)?;
        self.reconcile_inner(repo)
    }

    fn reconcile_inner(&self, repo: &str) -> Result<Vec<Value>> {
        let observed = self.0.git.worktrees(&self.root(repo)?)?;
        let mut out = Vec::new();
        for record in self.worktrees(repo, None, true)? {
            let id = required(&record, "worktree_id")?;
            let previous = required(&record, "state")?;
            let operations = self.rows("SELECT * FROM coding_operation WHERE repository_id=? AND worktree_id=? AND state IN ('running','unknown_effect')", [repo, id])?;
            let target = (previous != "retired")
                .then(|| self.check_slot(&record, false))
                .transpose()?;
            let update = (|| -> Result<(&str, Value)> {
                let Some(target) = target else {
                    return Ok(("retired", json!({})));
                };
                if !observed.iter().any(|v| registered_path(v, &target)) {
                    if previous == "retiring" && !exists(&target)? {
                        return Ok(("retired", json!({})));
                    }
                    bail!("Git registry no longer contains the managed worktree");
                }
                let mut actual = self.verified_tree(&record)?;
                let status = self.0.git.status(&target, repo, &[], false, true)?;
                actual["dirty"] = status["dirty"].clone();
                actual["conflicted"] = status["conflicted"].clone();
                let state = if previous == "retiring"
                    && operations.iter().any(|op| op["kind"] == "worktree.remove")
                {
                    "retiring"
                } else if status["conflicted"] == true {
                    "conflicted"
                } else if actual["detached"] == true {
                    "detached"
                } else {
                    "active"
                };
                Ok((state, actual))
            })();
            let (state, changes, error) = match update {
                Ok((s, c)) => (s, c, String::new()),
                Err(e) => ("orphaned", json!({}), e.to_string()),
            };
            let dirty = previous != state
                || ["head_oid", "branch", "dirty", "conflicted"]
                    .iter()
                    .any(|k| changes.get(*k).is_some_and(|v| v != &record[*k]));
            let row = self.write(|db| {
                let result = if dirty { transition(db, &record, state, &changes, &error)? } else { record.clone() };
                for op in operations {
                    let payload = match (text(&op, "kind"), state) {
                        ("worktree.create", "active" | "detached") => json!({"worktree_id":id,"root":result["root"]}),
                        ("worktree.remove", "retired") => json!({"worktree_id":id,"branch_retained":text(&result,"branch"),"reconciled":true}),
                        _ => continue,
                    };
                    finish(db, required(&op, "operation_id")?, "succeeded", text(&result, "head_oid"), &payload, "")?;
                }
                Ok(result)
            })?;
            if previous != "retired" {
                out.push(row)
            }
        }
        Ok(out)
    }
}
