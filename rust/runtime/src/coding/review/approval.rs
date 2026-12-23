use super::*;
use crate::coding::store::{finish, Operation};

fn transition(db: &Connection, review: &Value, state: &str, payload: &Value) -> Result<Value> {
    let id = required(review, "review_id")?;
    let revision = review["revision"]
        .as_u64()
        .context("invalid review revision")?;
    let approved = if state == "approved" {
        text(review, "head_oid")
    } else {
        text(review, "approved_head_oid")
    };
    ensure!(
        db.execute(
            "UPDATE coding_review SET state=?,approved_head_oid=?,revision=revision+1,updated_at=? WHERE review_id=? AND revision=? AND state=?",
            params![state, approved, now(), id, revision, required(review, "state")?]
        )? == 1,
        "review revision changed"
    );
    event(
        db,
        "review",
        id,
        revision + 1,
        state,
        &review["scope"],
        payload,
    )?;
    one(db, REVIEW, [id])
}

impl CodingRuntime {
    pub(in crate::coding) fn stale(&self, record: &Value) -> Result<()> {
        if matches!(text(record, "state"), "open" | "approved") {
            self.write(|db| transition(db, record, "stale", &json!({})))?;
        }
        Ok(())
    }

    pub fn assert_current(&self, id: &str, requested: &Value) -> Result<Value> {
        let record = self.review(id, requested)?;
        ensure!(record["state"] != "stale", "stale review");
        let repo = required(&record, "repository_id")?;
        let root =
            self.review_root(repo, text(&record, "worktree_id"), &owner_scope(requested)?)?;
        ensure!(
            key(Path::new(required(&record, "root")?))? == key(&root)?,
            "review root changed"
        );
        let same = |name: &str, oid: &str| -> Result<bool> {
            Ok(self.0.git.resolve(&root, required(&record, name)?, true)? == text(&record, oid))
        };
        let valid = match text(&record, "target") {
            "working" | "working_since" | "staged" | "uncommitted" | "base_branch" => {
                let status =
                    self.0
                        .git
                        .status(&root, repo, &paths(&record["summary"])?, false, true)?;
                status["head_oid"] == record["head_oid"]
                    && status["fingerprint"] == record["status_fingerprint"]
            }
            "branch" => same("head_ref", "head_oid")?,
            "custom" | "range" => same("head_ref", "head_oid")? && same("base_ref", "base_oid")?,
            "commit" => true,
            _ => bail!("invalid review target"),
        };
        if !valid {
            self.stale(&record)?;
            bail!("stale review: the head, index or worktree changed");
        }
        Ok(record)
    }

    pub fn approve(
        &self,
        id: &str,
        revision: u64,
        checks: &[String],
        requested: &Value,
    ) -> Result<Value> {
        let _guard = lock(&self.0.changes)?;
        let initial = self.assert_current(id, requested)?;
        ensure!(
            initial["state"] == "open" && initial["revision"] == revision,
            "review revision or state changed"
        );
        let current = self.assert_current(id, requested)?;
        ensure!(
            current["revision"] == revision && current["state"] == "open",
            "review revision changed"
        );
        self.write(|db| {
            for check in checks {
                let latest = rows(db, "SELECT * FROM coding_check_run WHERE review_id=? AND recipe=? ORDER BY created_at DESC,rowid DESC LIMIT 1", [id, check])?.pop();
                ensure!(
                    latest.is_some_and(|row| row["state"] == "passed" && text(&row, "head_oid") == text(&current, "head_oid") && row["status_fingerprint"] == current["status_fingerprint"]),
                    "required checks are not passing: {check}"
                );
            }
            transition(db, &current, "approved", &json!({"approved_head_oid":current["head_oid"]}))
        })?;
        self.assert_current(id, requested)
    }

    pub fn integrate_fast_forward(
        &self,
        id: &str,
        args: &Value,
        requested: &Value,
    ) -> Result<Value> {
        let _guard = lock(&self.0.changes)?;
        let owner = owner_scope(requested)?;
        let review = self.review(id, &owner)?;
        let repo = required(&review, "repository_id")?;
        let oid = required(&review, "head_oid")?;
        let expected = required(args, "expected_target_oid")?;
        let target = Path::new(required(args, "integration_root")?).canonicalize()?;
        let branch = required(args, "target_branch")?;
        let revision = args["expected_revision"]
            .as_u64()
            .context("missing review revision")?;
        let key = text(args, "idempotency_key").trim();
        let git = &self.0.git;
        let observed = git.repository(&target)?;
        ensure!(
            observed["repository_id"] == repo
                && observed["branch"] == branch
                && Path::new(required(&observed, "root")?) == target,
            "integration root or branch does not match"
        );
        let signature = fingerprint(
            "coding.review.integrate.ff",
            &json!({"review_id":id,"target_head_oid":expected,"review_head_oid":oid}),
        )?;
        let prior = self.prior(repo, key, &signature)?;
        if let Some(operation) = &prior {
            ensure!(
                operation["kind"] == "review.integrate.ff" && operation["scope"] == owner,
                "integration identity changed"
            );
            if review["state"] == "integrated"
                && operation["state"] == "succeeded"
                && review["revision"].as_u64() == revision.checked_add(1)
                && operation["after_oid"] == oid
                && operation["result"]["target_branch"] == branch
                && observed["head_oid"] == oid
            {
                return Ok(review);
            }
        }
        ensure!(
            review["state"] == "approved"
                && review["revision"] == revision
                && review["approved_head_oid"] == oid,
            "review is not the expected approved revision"
        );
        let complete = |op: &str, reconciled: bool| -> Result<Value> {
            ensure!(
                git.resolve(&target, "HEAD", false)? == oid && git.branch(&target)? == branch,
                "integration did not produce the reviewed head"
            );
            let payload = json!({"review_id":id,"target_branch":branch,"reconciled":reconciled});
            self.write(|db| {
                let operation = one(
                    db,
                    "SELECT * FROM coding_operation WHERE operation_id=?",
                    [op],
                )?;
                if operation["state"] == "succeeded" {
                    ensure!(operation["after_oid"] == oid, "integration result mismatch");
                } else {
                    finish(db, op, "succeeded", oid, &payload, "")?
                }
                transition(db, &review, "integrated", &payload)
            })
        };
        if let Some(operation) = prior {
            ensure!(
                matches!(
                    text(&operation, "state"),
                    "running" | "succeeded" | "unknown_effect"
                ) && observed["head_oid"] == oid,
                "prior integration requires reconciliation"
            );
            return complete(required(&operation, "operation_id")?, true);
        }
        let current = self.assert_current(id, &owner)?;
        ensure!(current["revision"] == revision, "review revision changed");
        let reviewed = Path::new(required(&review, "root")?);
        ensure!(
            git.status(reviewed, repo, &[], false, true)?["dirty"] == false,
            "review worktree is dirty"
        );
        let status = git.status(&target, repo, &[], false, true)?;
        ensure!(
            status["dirty"] == false
                && status["head_oid"] == expected
                && status["branch"] == branch,
            "target branch, head or worktree changed"
        );
        ensure!(
            text(&review, "base_oid").is_empty() || review["base_oid"] == expected,
            "target must equal the reviewed base"
        );
        ensure!(
            git.predicate(&target, &["merge-base", "--is-ancestor", expected, oid])?,
            "reviewed head cannot fast-forward the target"
        );
        let operation = Operation {
            repository: repo,
            worktree: text(&review, "worktree_id"),
            kind: "review.integrate.ff",
            key,
            fingerprint: &signature,
            before: expected,
            owner: &owner,
        };
        let op = self.write(|db| {
            ensure!(
                one(db, REVIEW, [id])?["revision"] == revision,
                "review revision changed"
            );
            operation.reserve(db)
        })?;
        let execute = (|| -> Result<Value> {
            ensure!(
                git.branch(&target)? == branch && git.resolve(&target, "HEAD", false)? == expected,
                "integration target changed"
            );
            git.checked(
                &target,
                &[
                    "merge",
                    "--ff-only",
                    "--no-edit",
                    "--no-overwrite-ignore",
                    "--",
                    oid,
                ],
                true,
            )?;
            complete(&op, false)
        })();
        match execute {
            Ok(record) => Ok(record),
            Err(err) => {
                let after = git.resolve(&target, "HEAD", true).unwrap_or_default();
                if after == oid {
                    return complete(&op, true);
                }
                self.write(|db| {
                    finish(
                        db,
                        &op,
                        if after == expected {
                            "failed"
                        } else {
                            "unknown_effect"
                        },
                        &after,
                        &json!({}),
                        &err.to_string(),
                    )
                })?;
                Err(err)
            }
        }
    }
}
