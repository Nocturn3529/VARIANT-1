use super::*;

pub(in crate::coding) struct Operation<'a> {
    pub repository: &'a str,
    pub worktree: &'a str,
    pub kind: &'a str,
    pub key: &'a str,
    pub fingerprint: &'a str,
    pub before: &'a str,
    pub owner: &'a Value,
}

impl Operation<'_> {
    pub fn reserve(&self, db: &Connection) -> Result<String> {
        let id = new_execution_id("cop")?;
        db.execute(
            "INSERT INTO coding_operation(operation_id,repository_id,worktree_id,kind,idempotency_key,request_fingerprint,state,before_oid,after_oid,scope_json,result_json,diagnostic,created_at,updated_at)
            VALUES(?1,?2,?3,?4,?5,?6,'running',?7,'',?8,'{}','',?9,?9)",
            params![id, self.repository, self.worktree, self.kind, nullable(self.key), self.fingerprint, self.before, full_scope(self.owner).to_string(), now()],
        )?;
        Ok(id)
    }
}

pub(in crate::coding) fn finish(
    db: &Connection,
    id: &str,
    state: &str,
    after: &str,
    result: &Value,
    diagnostic: &str,
) -> Result<()> {
    let n = db.execute(
        "UPDATE coding_operation SET state=?,after_oid=?,result_json=?,diagnostic=?,updated_at=? WHERE operation_id=? AND state IN ('running','unknown_effect')",
        params![state, after, result.to_string(), diagnostic.chars().take(4000).collect::<String>(), now(), id],
    )?;
    ensure!(n == 1, "coding operation completion lost its state fence");
    Ok(())
}

impl CodingRuntime {
    pub(in crate::coding) fn prior(
        &self,
        repo: &str,
        key: &str,
        hash: &str,
    ) -> Result<Option<Value>> {
        if key.is_empty() {
            return Ok(None);
        }
        let previous = self
            .rows(
                "SELECT * FROM coding_operation WHERE repository_id=? AND idempotency_key=?",
                [repo, key],
            )?
            .pop();
        if let Some(op) = &previous {
            ensure!(
                op["request_fingerprint"] == hash,
                "idempotency key was used for a different operation"
            );
        }
        Ok(previous)
    }
    pub fn operations(&self, repository: &str, worktree: &str, limit: usize) -> Result<Vec<Value>> {
        self.rows(
            "SELECT * FROM coding_operation WHERE (?1='' OR repository_id=?1) AND (?2='' OR worktree_id=?2) ORDER BY created_at DESC LIMIT ?3",
            params![repository, worktree, limit.clamp(1, 1000)],
        )
    }
}
