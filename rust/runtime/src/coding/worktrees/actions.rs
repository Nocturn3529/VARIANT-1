use super::*;

impl CodingRuntime {
    pub fn create_worktree(&self, repo: &str, args: &Value, requested: &Value) -> Result<Value> {
        let owner = owner_scope(requested)?;
        owns(&owner)?;
        ensure!(
            owner["worktree_id"].is_null(),
            "a scoped worktree cannot be reused"
        );
        let _guard = lock(&self.0.changes)?;
        let row = self.repository(repo)?;
        if let Some(revision) = args
            .get("expected_repository_revision")
            .filter(|v| !v.is_null())
        {
            ensure!(row["revision"] == *revision, "repository revision changed");
        }
        let root = self.root(repo)?;
        let git = &self.0.git;
        let head = git.resolve(&root, "HEAD", true)?;
        if let Some(expected) = nullable(text(args, "expected_head_oid")) {
            ensure!(
                row["head_oid"] == expected && head == expected,
                "repository head changed"
            );
        }
        let base = nullable(text(args, "base_ref").trim()).unwrap_or("HEAD");
        let oid = git.resolve(&root, base, false)?;
        let request_id = text(args, "idempotency_key").trim();
        let id = if request_id.is_empty() {
            new_execution_id("wt")?
        } else {
            format!(
                "wt_{}",
                &sha(format!("{repo}\0{request_id}").as_bytes())[..24]
            )
        };
        let detach = args["detach"] == true;
        let purpose = nullable(text(args, "purpose")).unwrap_or("coding");
        let branch = if detach {
            String::new()
        } else if let Some(s) = nullable(text(args, "branch").trim()) {
            s.to_owned()
        } else {
            format!(
                "variant1/{}-{}",
                nullable(&slug(purpose)).unwrap_or("coding"),
                &id[id.len() - 8..]
            )
        };
        if !branch.is_empty() {
            ensure!(
                !branch.starts_with('-')
                    && !branch.starts_with("@{")
                    && git.read(&root, &["check-ref-format", "--branch", &branch])? == branch,
                "invalid Git branch"
            );
        }
        let target = self.target(repo, &id)?;
        let request = json!({"base_ref":base,"base_oid":oid,"branch":branch,"detach":detach,"purpose":purpose,"scope":full_scope(&owner)});
        let hash = fingerprint("coding.worktree.create", &request)?;
        let prior = self.prior(repo, request_id, &hash)?;
        if let Some(op) = &prior {
            ensure!(
                op["worktree_id"] == id && op["scope"] == owner,
                "worktree owner changed"
            );
            if op["state"] == "succeeded" {
                let record = self.worktree(&id, &owner)?;
                ensure!(
                    matches!(text(&record, "state"), "active" | "detached"),
                    "worktree is not active"
                );
                self.verified_tree(&record)?;
                return Ok(record);
            }
            let registered = git
                .worktrees(&root)?
                .iter()
                .any(|v| Path::new(text(v, "root")) == target);
            if registered || exists(&target)? {
                let record = self
                    .reconcile_inner(repo)?
                    .into_iter()
                    .find(|v| v["worktree_id"] == id)
                    .context("ambiguous worktree creation")?;
                ensure!(
                    matches!(text(&record, "state"), "active" | "detached"),
                    "ambiguous worktree creation"
                );
                return Ok(record);
            }
            ensure!(
                op["state"] == "running",
                "prior worktree creation requires reconciliation"
            );
        }
        Directory::open(&self.0.managed, false)?.child(repo, true)?;
        ensure!(!exists(&target)?, "managed worktree target already exists");
        let mut tree_owner = owner.clone();
        tree_owner["worktree_id"] = id.clone().into();
        let (operation, reserved) = self.write(|db| {
            let operation = if let Some(op) = prior {
                required(&op, "operation_id")?.to_owned()
            } else {
                Operation {
                    repository: repo,
                    worktree: &id,
                    kind: "worktree.create",
                    key: request_id,
                    fingerprint: &hash,
                    before: &head,
                    owner: &owner,
                }
                .reserve(db)?
            };
            if let Some(previous) = rows(db, WORKTREE, [&id])?.pop() {
                ensure!(
                    previous["scope"] == tree_owner && required(&previous, "root")? == path(&target)? && matches!(text(&previous, "state"), "orphaned" | "creating"),
                    "invalid previous worktree reservation"
                );
                let item = transition(db, &previous, "creating", &json!({}), "")?;
                return Ok((operation, item));
            }
            let time = now();
            let expires = args["lease_seconds"].as_f64().filter(|n| n.is_finite() && *n > 0.).map_or(0., |v| time + v);
            db.execute(
                "INSERT INTO coding_worktree(worktree_id,repository_id,root,root_key,branch,base_ref,base_oid,head_oid,purpose,state,dirty,conflicted,scope_json,lease_owner,lease_expires_at,revision,created_at,updated_at,retired_at,last_error)
                VALUES(?1,?2,?3,?4,?5,?6,?7,'',?8,'creating',0,0,?9,?10,?11,1,?12,?12,0,'')",
                params![
                    id,
                    repo,
                    path(&target)?,
                    key(&target)?,
                    branch,
                    base,
                    oid,
                    purpose.chars().take(200).collect::<String>(),
                    full_scope(&tree_owner).to_string(),
                    text(args, "lease_owner").chars().take(512).collect::<String>(),
                    expires,
                    time
                ],
            )?;
            event(db, "worktree", &id, 1, "creating", &tree_owner, &json!({"repository_id":repo,"root":target,"base_oid":oid}))?;
            Ok((operation, one(db, WORKTREE, [&id])?))
        })?;
        let execute = (|| -> Result<Value> {
            let mut cmd = vec!["worktree", "add"];
            if detach {
                cmd.push("--detach")
            } else {
                cmd.extend(["-b", &branch])
            }
            cmd.extend(["--", git::git_path(&target)?, &oid]);
            git.checked(&root, &cmd, true)?;
            let actual = self.verified_tree(&reserved)?;
            ensure!(
                actual["head_oid"] == oid
                    && actual["detached"] == detach
                    && text(&actual, "branch") == branch,
                "worktree creation produced unexpected Git identity"
            );
            self.write(|db| {
                let record = transition(
                    db,
                    &reserved,
                    if detach { "detached" } else { "active" },
                    &actual,
                    "",
                )?;
                finish(
                    db,
                    &operation,
                    "succeeded",
                    &oid,
                    &json!({"worktree_id":id,"root":target}),
                    "",
                )?;
                Ok(record)
            })
        })();
        if let Err(error) = &execute {
            let uncertain = exists(&target).unwrap_or(true)
                || git.worktrees(&root).map_or(true, |items| {
                    items.iter().any(|v| Path::new(text(v, "root")) == target)
                });
            self.write(|db| {
                transition(db, &reserved, "orphaned", &json!({}), &error.to_string())?;
                finish(
                    db,
                    &operation,
                    if uncertain {
                        "unknown_effect"
                    } else {
                        "failed"
                    },
                    "",
                    &json!({"worktree_id":id}),
                    &error.to_string(),
                )
            })?;
        }
        execute
    }

    fn unpushed(&self, row: &Value, root: &Path, head: &str) -> Result<bool> {
        if head.is_empty() || text(row, "base_oid").is_empty() {
            return Ok(false);
        }
        let git = &self.0.git;
        let base = git.resolve(root, required(row, "base_oid")?, false)?;
        if git
            .read(root, &["rev-list", "--count", head, "--not", &base, "--"])?
            .parse::<u64>()?
            == 0
        {
            return Ok(false);
        }
        let upstream = git.resolve(root, "@{upstream}", true)?;
        Ok(upstream.is_empty()
            || !git.predicate(root, &["merge-base", "--is-ancestor", head, &upstream])?)
    }

    pub fn remove_worktree(&self, id: &str, args: &Value, requested: &Value) -> Result<Value> {
        let owner = owner_scope(requested)?;
        owns(&owner)?;
        let _guard = lock(&self.0.changes)?;
        let row = self.worktree(id, &owner)?;
        let repo = required(&row, "repository_id")?;
        let expected = args["expected_revision"]
            .as_u64()
            .context("missing worktree revision")?;
        let expected_head = text(args, "expected_head_oid");
        let allow_unpushed = args["allow_unpushed"] == true;
        let request_id = text(args, "idempotency_key").trim();
        let hash = fingerprint(
            "coding.worktree.remove",
            &json!({"worktree_id":id,"revision":expected,"expected_head_oid":expected_head,"allow_unpushed":allow_unpushed}),
        )?;
        let target = self.check_slot(&row, false)?;
        let previous = self.prior(repo, request_id, &hash)?;
        if let Some(prior) = &previous {
            ensure!(
                prior["worktree_id"] == id && prior["kind"] == "worktree.remove",
                "invalid removal operation"
            );
            match text(prior, "state") {
                "succeeded" if row["state"] == "retired" => return Ok(row),
                "running" | "unknown_effect" if row["state"] == "retiring" => {
                    if !exists(&target)? {
                        self.reconcile_inner(repo)?;
                        let current = self.worktree(id, &owner)?;
                        ensure!(current["state"] == "retired", "ambiguous worktree removal");
                        return Ok(current);
                    }
                }
                "failed"
                    if prior["result"]["retry_revision"] == row["revision"]
                        || row["state"] == "retiring" => {}
                _ => bail!("prior removal requires reconciliation"),
            }
        } else {
            ensure!(
                row["revision"] == expected
                    && matches!(text(&row, "state"), "active" | "detached" | "orphaned"),
                "worktree revision or state changed"
            );
        }
        let root = self.root(repo)?;
        let actual = self.verified_tree(&row)?;
        let head = required(&actual, "head_oid")?;
        ensure!(
            expected_head.is_empty() || expected_head == head,
            "worktree head changed"
        );
        let status = self.0.git.status(&target, repo, &[], true, true)?;
        let mut blockers = Vec::new();
        if status["dirty"] == true {
            blockers.push("dirty")
        }
        if status["conflicted"] == true {
            blockers.push("conflicted")
        }
        if !text(&actual, "locked").is_empty() {
            blockers.push("git-locked")
        }
        if self.0.execution.store().has_live_worktree_owner(id)? {
            blockers.push("process-owned")
        }
        if !allow_unpushed && self.unpushed(&row, &target, head)? {
            blockers.push("unpushed")
        }
        ensure!(
            blockers.is_empty(),
            "worktree removal refused: {}",
            blockers.join(", ")
        );
        let (operation, retiring) = self.write(|db| {
            let operation = if let Some(op) = previous {
                let opid = required(&op, "operation_id")?;
                let count = db.execute(
                    "UPDATE coding_operation SET state='running',result_json='{}',diagnostic='',updated_at=? WHERE operation_id=? AND state IN ('running','unknown_effect','failed')",
                    params![now(), opid],
                )?;
                ensure!(count == 1, "worktree removal operation changed");
                opid.to_owned()
            } else {
                Operation {
                    repository: repo,
                    worktree: id,
                    kind: "worktree.remove",
                    key: request_id,
                    fingerprint: &hash,
                    before: head,
                    owner: &owner,
                }
                .reserve(db)?
            };
            Ok((operation, transition(db, &row, "retiring", &json!({"head_oid":head,"dirty":false,"conflicted":false}), "")?))
        })?;
        let execute = (|| -> Result<Value> {
            self.check_slot(&retiring, true)?;
            ensure!(
                self.0.git.resolve(&target, "HEAD", false)? == head
                    && !self.0.execution.store().has_live_worktree_owner(id)?,
                "worktree ownership or head changed"
            );
            self.0.git.checked(
                &root,
                &["worktree", "remove", "--", git::git_path(&target)?],
                true,
            )?;
            ensure!(!exists(&target)?, "worktree still exists after Git removal");
            self.write(|db| {
                let updated = transition(db, &retiring, "retired", &json!({}), "")?;
                finish(
                    db,
                    &operation,
                    "succeeded",
                    head,
                    &json!({"worktree_id":id,"branch_retained":text(&row,"branch")}),
                    "",
                )?;
                Ok(updated)
            })
        })();
        if let Err(error) = &execute {
            let uncertain =
                !exists(&target).unwrap_or(false) || self.verified_tree(&retiring).is_err();
            self.write(|db| {
                let mut result = json!({"worktree_id":id});
                if !uncertain {
                    let restored = transition(
                        db,
                        &retiring,
                        if actual["detached"] == true {
                            "detached"
                        } else {
                            "active"
                        },
                        &actual,
                        &error.to_string(),
                    )?;
                    result["retry_revision"] = restored["revision"].clone();
                }
                finish(
                    db,
                    &operation,
                    if uncertain {
                        "unknown_effect"
                    } else {
                        "failed"
                    },
                    head,
                    &result,
                    &error.to_string(),
                )
            })?;
        }
        execute
    }
}
