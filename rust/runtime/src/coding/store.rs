mod operations;
use super::*;
pub(super) use operations::{finish, Operation};
use rusqlite::types::ValueRef;

pub(super) fn rows(db: &Connection, sql: &str, params: impl Params) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let mut result = stmt.query(params)?;
    let mut values = Vec::new();
    while let Some(row) = result.next()? {
        let mut value = json!({});
        for (i, name) in row.as_ref().column_names().into_iter().enumerate() {
            let raw = match row.get_ref(i)? {
                ValueRef::Integer(n) => n.into(),
                ValueRef::Real(n) => n.into(),
                ValueRef::Text(bytes) => std::str::from_utf8(bytes)?.into(),
                ValueRef::Null => Value::Null,
                _ => bail!("unexpected coding BLOB"),
            };
            if let Some(base) = name.strip_suffix("_json") {
                let decoded: Value =
                    serde_json::from_str(raw.as_str().context("missing coding JSON")?)?;
                if base == "scope" {
                    value[base] = scope(&decoded)?
                } else {
                    ensure!(
                        if matches!(base, "argv" | "remotes") {
                            decoded.is_array()
                        } else {
                            decoded.is_object()
                        },
                        "corrupt coding {base}"
                    );
                    value[base] = decoded;
                }
            } else {
                match name {
                    "root_key" | "common_key" | "position" => (),
                    "dirty" | "conflicted" | "binary" => value[name] = json!(raw == 1),
                    "line" | "score" | "started_at" | "completed_at" | "lease_expires_at"
                    | "retired_at"
                        if raw.as_f64() == Some(0.) =>
                    {
                        value[name] = Value::Null
                    }
                    "default_branch" | "branch" | "last_error" | "lease_owner" | "worktree_id"
                    | "patch_ref" | "approved_head_oid" | "original_path" | "old_mode"
                    | "new_mode" | "old_oid" | "new_oid" | "log_ref" | "diagnostic"
                    | "head_ref" | "base_ref" | "base_oid" | "head_oid"
                        if raw == "" =>
                    {
                        value[name] = Value::Null
                    }
                    key => value[key] = raw,
                }
            }
        }
        let kind = if value.get("common_dir").is_some() {
            Some("repository")
        } else if value.get("lease_owner").is_some() {
            Some("worktree")
        } else if value.get("approved_head_oid").is_some() {
            Some("review")
        } else if value.get("check_run_id").is_some() {
            Some("check-run")
        } else {
            None
        };
        if let Some(name) = kind {
            value["schema"] = format!("variant1.coding-{name}.v1").into()
        }
        values.push(value)
    }
    Ok(values)
}

pub(super) fn one(db: &Connection, sql: &str, params: impl Params) -> Result<Value> {
    let mut items = rows(db, sql, params)?;
    ensure!(items.len() == 1, "coding record not found or ambiguous");
    Ok(items.pop().unwrap())
}

pub(super) fn event(
    db: &Connection,
    kind: &str,
    id: &str,
    revision: u64,
    action: &str,
    scope: &Value,
    payload: &Value,
) -> Result<()> {
    db.execute(
        "INSERT INTO coding_event VALUES(NULL,?,?,?,?,?,?,?,?)",
        params![
            new_execution_id("cevt")?,
            kind,
            id,
            revision,
            format!("coding.{kind}.{action}"),
            full_scope(scope).to_string(),
            payload.to_string(),
            now()
        ],
    )?;
    Ok(())
}

impl CodingRuntime {
    pub fn discover(&self, location: &Path, requested: &Value) -> Result<Value> {
        let _guard = lock(&self.0.changes)?;
        self.discover_inner(location, requested, None, None)
    }

    pub(super) fn discover_inner(
        &self,
        location: &Path,
        requested: &Value,
        expected: Option<(&str, u64)>,
        admitted: Option<&Path>,
    ) -> Result<Value> {
        let mut seen = self.0.git.repository_at(location, admitted)?;
        let id = required(&seen, "repository_id")?.to_string();
        let common = key(Path::new(required(&seen, "common_dir")?))?;
        let mut owner = scope(requested)?;
        let old = self
            .rows(
                "SELECT * FROM coding_repository WHERE common_key=? AND object_format=?",
                params![common, text(&seen, "object_format")],
            )?
            .pop();
        if let Some(previous) = &old {
            ensure!(
                previous["repository_id"] == id,
                "repository identity changed"
            );
            let primary = Path::new(required(previous, "root")?);
            if previous["root"] != seen["root"] && primary.is_dir() {
                let candidate = self.0.git.repository(primary)?;
                if candidate["repository_id"] == id {
                    seen = candidate
                }
            }
            if owner == json!({}) {
                owner = previous["scope"].clone()
            }
        }
        let root = required(&seen, "root")?;
        ensure!(
            admitted.is_none_or(|dir| dir == Path::new(root)),
            "primary repository outside admitted root"
        );
        let timestamp = now();
        self.write(|db| {
            let previous = rows(db, "SELECT revision FROM coding_repository WHERE repository_id=?", [&id])?.pop();
            let revision = previous.as_ref().and_then(|v| v["revision"].as_u64()).unwrap_or_default();
            if let Some((expected_id, n)) = expected {
                ensure!(expected_id == id && n == revision, "repository revision or identity changed");
            }
            db.execute(
                "INSERT INTO coding_repository(repository_id,root,root_key,git_dir,common_dir,common_key,object_format,default_branch,head_oid,branch,remotes_json,scope_json,revision,created_at,updated_at)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,1,?13,?13)
                ON CONFLICT(repository_id) DO UPDATE SET root=?2,root_key=?3,git_dir=?4,common_dir=?5,common_key=?6,
                object_format=?7,default_branch=?8,head_oid=?9,branch=?10,remotes_json=?11,scope_json=?12,revision=revision+1,updated_at=?13,last_error=''",
                params![
                    id,
                    root,
                    key(Path::new(root))?,
                    text(&seen, "git_dir"),
                    text(&seen, "common_dir"),
                    common,
                    text(&seen, "object_format"),
                    text(&seen, "default_branch"),
                    text(&seen, "head_oid"),
                    text(&seen, "branch"),
                    seen["remotes"].to_string(),
                    full_scope(&owner).to_string(),
                    timestamp
                ],
            )?;
            event(db, "repository", &id, revision + 1, if revision == 0 { "discovered" } else { "refreshed" }, &owner, &json!({"head_oid":text(&seen,"head_oid"),"branch":text(&seen,"branch")}))?;
            one(db, "SELECT * FROM coding_repository WHERE repository_id=?", [id])
        })
    }

    pub fn refresh(&self, id: &str, revision: u64) -> Result<Value> {
        let _guard = lock(&self.0.changes)?;
        let old = self.repository(id)?;
        self.discover_inner(
            Path::new(required(&old, "root")?),
            &old["scope"],
            Some((id, revision)),
            None,
        )
    }
    pub fn repository(&self, id: &str) -> Result<Value> {
        self.one(
            "SELECT * FROM coding_repository WHERE repository_id=?",
            [id],
        )
    }
    pub fn repositories(&self) -> Result<Vec<Value>> {
        self.rows(
            "SELECT * FROM coding_repository ORDER BY updated_at DESC,repository_id",
            [],
        )
    }
    pub(super) fn root(&self, id: &str) -> Result<PathBuf> {
        let row = self.repository(id)?;
        let root = PathBuf::from(required(&row, "root")?);
        ensure!(
            root.is_absolute() && root.is_dir(),
            "repository root missing"
        );
        let current = self.0.git.read(&root, &["rev-parse", "--show-toplevel"])?;
        let common = root
            .join(self.0.git.read(&root, &["rev-parse", "--git-common-dir"])?)
            .canonicalize()?;
        ensure!(
            key(&Path::new(&current).canonicalize()?)? == key(&root)?
                && key(&common)? == key(Path::new(required(&row, "common_dir")?))?,
            "repository no longer matches its recorded root"
        );
        Ok(root)
    }
    pub fn status(&self, id: &str, paths: &[String]) -> Result<Value> {
        self.0.git.status(&self.root(id)?, id, paths, false, true)
    }
    pub fn branches(&self, id: &str, remote: bool) -> Result<Vec<Value>> {
        self.0.git.branches(&self.root(id)?, remote)
    }
    pub fn commits(&self, id: &str, reference: &str, limit: usize) -> Result<Vec<Value>> {
        self.0.git.commits(&self.root(id)?, reference, limit)
    }

    pub fn events(&self, after: u64, limit: usize) -> Result<Vec<Value>> {
        Ok(self
            .rows("SELECT * FROM coding_event WHERE sequence>? ORDER BY sequence LIMIT ?", params![after, limit.clamp(1, 1000)])?
            .into_iter()
            .map(|row| {
                json!({
                    "sequence":row["sequence"],"event_id":row["event_id"],"created_at":row["created_at"],"type":row["event_type"],
                    "aggregate":{"kind":row["aggregate_kind"],"id":row["aggregate_id"],"revision":row["aggregate_revision"]},
                    "scope":full_scope(&row["scope"]),"payload":row["payload"]
                })
            })
            .collect())
    }
}
