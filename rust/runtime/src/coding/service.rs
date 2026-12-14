use super::*;
use std::collections::HashSet;

fn token(repo: &str, tree: &str, root: &Path, status: &Value, owner: &Value) -> Value {
    json!({"repository_id":repo,"worktree_id":tree,"root":root,"head_oid":text(status,"head_oid"),"status_fingerprint":status["fingerprint"],"scope":full_scope(owner)})
}

impl CodingRuntime {
    pub fn begin_review_observation(
        &self,
        path: &Path,
        requested: &Value,
        admitted_root: &Path,
    ) -> Result<Option<Value>> {
        let owner = scope(requested)?;
        if owner == json!({}) {
            return Ok(None);
        }
        let tree = text(&owner, "worktree_id");
        let admitted = if admitted_root.as_os_str().is_empty() {
            None
        } else {
            Some(admitted_root.canonicalize()?)
        };
        let (id, root) = if tree.is_empty() {
            let _guard = lock(&self.0.changes)?;
            let Ok(repo) = self.discover_inner(path, &owner, None, admitted.as_deref()) else {
                return Ok(None);
            };
            (
                required(&repo, "repository_id")?.to_owned(),
                PathBuf::from(required(&repo, "root")?),
            )
        } else {
            let record = self.worktree(tree, &owner)?;
            self.verified_tree(&record)?;
            (
                required(&record, "repository_id")?.to_owned(),
                PathBuf::from(required(&record, "root")?),
            )
        };
        if admitted.is_some_and(|dir| dir != root) {
            return Ok(None);
        }
        Ok(self
            .0
            .git
            .status(&root, &id, &[], false, true)
            .ok()
            .map(|status| token(&id, tree, &root, &status, &owner)))
    }

    pub fn finish_review_observation(
        &self,
        before: &Value,
        tool: &str,
        args: &Value,
    ) -> Result<Value> {
        if !before.is_object() {
            return Ok(json!({"review":null,"token":null}));
        }
        let repo = required(before, "repository_id")?;
        let root = Path::new(required(before, "root")?);
        let tree = text(before, "worktree_id");
        let owner = owner_scope(&before["scope"])?;
        let known = if tree.is_empty() {
            self.root(repo)?
        } else {
            let row = self.worktree(tree, &owner)?;
            ensure!(row["repository_id"] == repo, "worktree identity changed");
            self.verified_tree(&row)?;
            PathBuf::from(required(&row, "root")?)
        };
        ensure!(root == known, "review observation root changed");
        let status = self.0.git.status(root, repo, &[], false, true)?;
        let next = token(repo, tree, root, &status, &owner);
        let mut review = Value::Null;
        if next["head_oid"] != before["head_oid"]
            || next["status_fingerprint"] != before["status_fingerprint"]
        {
            let mut paths = Vec::new();
            if tool == "apply_patch" {
                let mut seen = HashSet::new();
                let changes = args["changes"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(args));
                for change in changes {
                    let Some(name) = change["path"].as_str().filter(|v| !v.is_empty()) else {
                        continue;
                    };
                    let candidate = root.join(name);
                    let Ok(relative) = candidate.strip_prefix(root) else {
                        continue;
                    };
                    if !relative.as_os_str().is_empty()
                        && relative
                            .components()
                            .all(|c| matches!(c, std::path::Component::Normal(_)))
                    {
                        let literal = format!(
                            ":(literal){}",
                            path(relative)?.replace(std::path::MAIN_SEPARATOR, "/")
                        );
                        if seen.insert(literal.clone()) {
                            paths.push(literal)
                        }
                    }
                }
            }
            let base = text(before, "head_oid");
            let target = if !base.is_empty() && before["head_oid"] != next["head_oid"] {
                "working_since"
            } else {
                "working"
            };
            review = self.start_review(repo, &json!({"target":target,"worktree_id":tree,"paths":paths,"base":base,"origin":nullable(tool).unwrap_or("seed")}), &owner)?;
        }
        Ok(json!({"review":review,"token":next}))
    }

    pub fn startup(&self) -> Result<Value> {
        let mut reconciled = 0;
        let mut checks = 0;
        let mut errors = Vec::new();
        for check in self.running_checks()? {
            let mut update = check.clone();
            update["diagnostic"] = "check interrupted before a terminal receipt".into();
            match self.finish_check(&check, "unknown_effect", &update) {
                Ok(_) => checks += 1,
                Err(e) => {
                    errors.push(json!({"check_run_id":check["check_run_id"],"error":e.to_string()}))
                }
            }
        }
        let repositories = self.repositories()?;
        for row in &repositories {
            let id = required(row, "repository_id")?;
            match self.reconcile(id) {
                Ok(items) => reconciled += items.len(),
                Err(e) => errors.push(json!({"repository_id":id,"error":e.to_string()})),
            }
        }
        Ok(
            json!({"repositories":repositories.len(),"worktrees_reconciled":reconciled,"checks_reconciled":checks,"errors":errors}),
        )
    }

    pub fn health(&self) -> Result<Value> {
        let version = self.0.git.version(&self.0.managed);
        let counts = self.one(
            "SELECT (SELECT COUNT(*) FROM coding_repository) AS repositories,
                    COUNT(*) AS worktrees, COUNT(CASE WHEN state='orphaned' THEN 1 END) AS orphaned_worktrees
             FROM coding_worktree WHERE state<>'retired'",
            [],
        )?;
        Ok(json!({
            "status":if version.is_ok() && counts["orphaned_worktrees"] == 0 {"ok"} else {"degraded"},
            "git_available":version.is_ok(), "git":version.unwrap_or_default(),
            "database":self.0.database, "managed_root":self.0.managed,
            "repositories":counts["repositories"], "worktrees":counts["worktrees"],
            "orphaned_worktrees":counts["orphaned_worktrees"],
        }))
    }

    fn cancel_checks(&self, chat: &str, message: &str) -> Result<usize> {
        ensure!(!chat.trim().is_empty(), "missing coding chat");
        let mut count = 0;
        for check in self
            .running_checks()?
            .iter()
            .filter(|v| v["scope"]["chat_id"] == chat)
        {
            let mut update = check.clone();
            update["diagnostic"] = message.into();
            self.finish_check(check, "cancelled", &update)?;
            count += 1;
        }
        Ok(count)
    }
    pub fn stop_chat(&self, chat: &str) -> Result<Value> {
        let checks = self.cancel_checks(chat, "chat owner tombstoned")?;
        let count = self
            .worktrees("", None, false)?
            .iter()
            .filter(|v| v["scope"]["chat_id"] == chat)
            .count();
        Ok(json!({"checks_cancelled":checks,"worktrees_preserved":count}))
    }
    pub fn delete_chat(&self, chat: &str) -> Result<Value> {
        let checks = self.cancel_checks(chat, "chat deleted")?;
        let mut count = 0;
        let mut refused = Vec::new();
        for row in self
            .worktrees("", None, false)?
            .iter()
            .filter(|v| v["scope"]["chat_id"] == chat && v["state"] != "retiring")
        {
            let id = required(row, "worktree_id")?;
            let args = json!({"expected_revision":row["revision"],"expected_head_oid":row["head_oid"],"idempotency_key":format!("chat-delete:{chat}:{id}")});
            match self.remove_worktree(id, &args, &row["scope"]) {
                Ok(_) => count += 1,
                Err(error) => refused.push(json!({"worktree_id":id,"error":error.to_string()})),
            }
        }
        Ok(
            json!({"checks_cancelled":checks,"worktrees_retired":count,"worktrees_preserved":refused.len(),"refusals":refused}),
        )
    }
}
