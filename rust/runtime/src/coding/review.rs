mod approval;
mod projection;

use super::*;

const REVIEW: &str = "SELECT * FROM coding_review WHERE review_id=?";

pub(super) fn paths(args: &Value) -> Result<Vec<String>> {
    if args["paths"].is_null() {
        return Ok(Vec::new());
    }
    let names: Vec<String> = serde_json::from_value(args["paths"].clone())?;
    ensure!(
        names.len() <= 4096 && names.iter().all(|s| !s.is_empty() && !s.contains('\0')),
        "invalid path list"
    );
    Ok(names)
}

fn grant(repo: &str, scope: &Value) -> String {
    nullable(text(scope, "chat_id"))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("coding:{repo}"))
}

impl CodingRuntime {
    fn review_root(&self, repo: &str, tree: &str, owner: &Value) -> Result<PathBuf> {
        if tree.is_empty() {
            ensure!(
                text(owner, "worktree_id").is_empty(),
                "review omitted its pinned worktree"
            );
            return self.root(repo);
        }
        let row = self.worktree(tree, owner)?;
        ensure!(
            row["repository_id"] == repo
                && matches!(text(&row, "state"), "active" | "detached" | "conflicted"),
            "worktree is unavailable or outside the repository"
        );
        self.verified_tree(&row)?;
        Ok(PathBuf::from(required(&row, "root")?))
    }

    pub fn observe_diff(&self, repo: &str, args: &Value, requested: &Value) -> Result<Value> {
        let owner = owner_scope(requested)?;
        let tree = text(args, "worktree_id");
        let root = self.review_root(repo, tree, &owner)?;
        let record = self.repository(repo)?;
        let git = &self.0.git;
        let target = nullable(text(args, "target").trim())
            .unwrap_or("working")
            .to_lowercase();
        let base = text(args, "base");
        let head = text(args, "head");
        let mut head_oid = git.resolve(&root, "HEAD", true)?;
        let branch = git.branch(&root)?;
        let mut head_ref = nullable(&branch).unwrap_or("HEAD");
        let mut base_ref = String::new();
        let mut base_oid = String::new();
        let empty = || git.read(&root, &["hash-object", "-t", "tree", "--stdin"]);
        let selector = match target.as_str() {
            "working" => vec![],
            "staged" => vec!["--cached".into()],
            "uncommitted" => {
                if head_oid.is_empty() {
                    base_ref = "empty-tree".into();
                    base_oid = empty()?
                } else {
                    base_ref = "HEAD".into();
                    base_oid = head_oid.clone()
                }
                vec![base_oid.clone()]
            }
            "working_since" => {
                ensure!(!base.is_empty(), "working_since requires a base ref");
                base_ref = base.into();
                base_oid = git.resolve(&root, base, false)?;
                vec![base_oid.clone()]
            }
            "base_branch" | "branch" => {
                if target == "branch" {
                    head_ref = nullable(head).unwrap_or(head_ref);
                    head_oid = git.resolve(&root, head_ref, false)?
                }
                base_ref = nullable(base)
                    .or_else(|| nullable(text(&record, "default_branch")))
                    .unwrap_or("main")
                    .into();
                let tip = git.resolve(&root, &base_ref, false)?;
                base_oid = if head_oid.is_empty() {
                    tip
                } else {
                    git.read(&root, &["merge-base", &tip, &head_oid])?
                };
                let mut range = vec![base_oid.clone()];
                if target == "branch" {
                    range.push(head_oid.clone())
                }
                range
            }
            "commit" => {
                head_ref = nullable(head).unwrap_or("HEAD");
                head_oid = git.resolve(&root, head_ref, false)?;
                base_oid = git.resolve(&root, &format!("{head_oid}^"), true)?;
                if base_oid.is_empty() {
                    base_oid = empty()?
                }
                base_ref = base_oid.clone();
                vec![base_oid.clone(), head_oid.clone()]
            }
            "custom" | "range" => {
                ensure!(
                    !base.is_empty() && !head.is_empty(),
                    "review range needs both refs"
                );
                head_ref = head;
                head_oid = git.resolve(&root, head_ref, false)?;
                base_ref = base.into();
                base_oid = git.resolve(&root, base, false)?;
                vec![base_oid.clone(), head_oid.clone()]
            }
            _ => bail!("unsupported review target"),
        };
        let paths = paths(args)?;
        let status = git.status(&root, repo, &paths, false, true)?;
        let (mut files, patch) = git.diff(
            &root,
            &selector,
            &paths,
            args["context"].as_u64().unwrap_or(3),
        )?;
        let access = grant(repo, &owner);
        let patch_ref = if patch.is_empty() {
            None
        } else {
            Some(self.0.artifacts.put_bytes(
                &patch,
                "application/vnd.git.patch",
                "coding_review_patch",
                &access,
            )?)
        };
        if matches!(
            target.as_str(),
            "uncommitted" | "base_branch" | "working" | "working_since"
        ) {
            let present = files
                .iter()
                .map(|f| text(f, "path").to_owned())
                .collect::<std::collections::HashSet<_>>();
            let mut remaining = git::MAX_BYTES;
            for file in status["entries"]
                .as_array()
                .context("missing status entries")?
            {
                let relative = text(file, "path");
                if file["record_type"] != "untracked" || present.contains(relative) {
                    continue;
                }
                let (data, mime) = Git::untracked(&root, relative, &mut remaining)?;
                let content = self.0.artifacts.put_bytes(
                    &data,
                    mime,
                    "coding_review_untracked_content",
                    &access,
                )?;
                files.push(json!({"path":relative,"original_path":null,"status":"?","score":null,"old_mode":null,"new_mode":null,"old_oid":null,"new_oid":null,
                    "additions":null,"deletions":null,"binary":false,"content_ref":content}));
            }
        }
        if matches!(
            target.as_str(),
            "working" | "working_since" | "uncommitted" | "base_branch" | "staged"
        ) {
            ensure!(
                text(&status, "head_oid") == head_oid
                    && git.status(&root, repo, &paths, false, true)?["fingerprint"]
                        == status["fingerprint"],
                "repository changed during observation"
            );
        }
        Ok(
            json!({"schema":"variant1.git-diff.v1","repository_id":repo,"root":path(&root)?,"target":target,
            "base_ref":nullable(&base_ref),"base_oid":nullable(&base_oid),"head_ref":nullable(head_ref),"head_oid":nullable(&head_oid),
            "status_fingerprint":status["fingerprint"],"patch_ref":patch_ref,"patch_sha256":sha(&patch),"patch_bytes":patch.len(),"files":files,"observed_at":now()}),
        )
    }

    pub fn start_review(&self, repo: &str, args: &Value, requested: &Value) -> Result<Value> {
        let _guard = lock(&self.0.changes)?;
        let mut owner = owner_scope(requested)?;
        let diff = self.observe_diff(repo, args, &owner)?;
        let tree = text(args, "worktree_id");
        if !tree.is_empty() {
            owner["worktree_id"] = tree.into()
        }
        let id = new_execution_id("review")?;
        let files = diff["files"].as_array().context("missing review files")?;
        let sum = |key: &str| {
            files
                .iter()
                .map(|f| f[key].as_u64().unwrap_or_default())
                .sum::<u64>()
        };
        let mut summary = json!({"files":files.len(),"additions":sum("additions"),"deletions":sum("deletions"),
            "binary_files":files.iter().filter(|f|f["binary"]==true).count(),"untracked_files":files.iter().filter(|f|f["status"]=="?").count(),
            "patch_bytes":diff["patch_bytes"],"patch_available":true,"origin":nullable(text(args,"origin")).unwrap_or("manual").chars().take(100).collect::<String>()});
        if args["paths"].as_array().is_some_and(|v| !v.is_empty()) {
            summary["paths"] = args["paths"].clone()
        }
        self.write(|db| {
            db.execute(
                "INSERT INTO coding_review(review_id,repository_id,worktree_id,root,target,base_ref,base_oid,head_ref,head_oid,status_fingerprint,patch_ref,patch_sha256,summary_json,state,approved_head_oid,scope_json,revision,created_at,updated_at)
              VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'open','',?14,1,?15,?15)",
                params![
                    id,
                    repo,
                    tree,
                    text(&diff, "root"),
                    text(&diff, "target"),
                    text(&diff, "base_ref"),
                    text(&diff, "base_oid"),
                    text(&diff, "head_ref"),
                    text(&diff, "head_oid"),
                    text(&diff, "status_fingerprint"),
                    text(&diff, "patch_ref"),
                    text(&diff, "patch_sha256"),
                    summary.to_string(),
                    full_scope(&owner).to_string(),
                    now()
                ],
            )?;
            let mut insert = db.prepare("INSERT INTO coding_review_file(review_id,position,path,original_path,status,score,old_mode,new_mode,old_oid,new_oid,additions,deletions,binary,patch_ref) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)")?;
            for (index, file) in files.iter().enumerate() {
                insert.execute(params![
                    id,
                    index,
                    text(file, "path"),
                    text(file, "original_path"),
                    text(file, "status"),
                    file["score"].as_u64().unwrap_or_default(),
                    text(file, "old_mode"),
                    text(file, "new_mode"),
                    text(file, "old_oid"),
                    text(file, "new_oid"),
                    file["additions"].as_u64(),
                    file["deletions"].as_u64(),
                    file["binary"] == true,
                    file["content_ref"].as_str().unwrap_or(text(&diff, "patch_ref"))
                ])?;
            }
            event(db, "review", &id, 1, "created", &owner, &summary)?;
            one(db, REVIEW, [id])
        })
    }

    pub fn review(&self, id: &str, requested: &Value) -> Result<Value> {
        let row = self.one(REVIEW, [id])?;
        let owner = owner_scope(requested)?;
        let mut pinned = row["scope"].clone();
        if let Some(map) = pinned.as_object_mut() {
            map.remove("worktree_id");
        }
        ensure!(
            (owner.get("worktree_id").is_none() || owner["worktree_id"] == row["worktree_id"])
                && visible(&pinned, &owner),
            "review outside work scope"
        );
        Ok(row)
    }
    pub fn reviews(&self, repo: &str, requested: &Value, limit: usize) -> Result<Vec<Value>> {
        let owner = full_scope(&owner_scope(requested)?);
        let filters = IDS
            .iter()
            .chain(NUMBERS.iter())
            .map(|key| {
                let default = if IDS.contains(key) { "''" } else { "0" };
                format!("COALESCE(json_extract(scope_json,'$.{key}'),{default}) IN ({default},json_extract(?2,'$.{key}'))")
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        self.rows(&format!("SELECT * FROM coding_review WHERE (?1='' OR repository_id=?1) AND {filters} ORDER BY created_at DESC LIMIT ?3"), params![repo, owner.to_string(), limit.clamp(1, 500)])
    }

    pub fn add_finding(&self, review_id: &str, args: &Value, requested: &Value) -> Result<Value> {
        let owner = owner_scope(requested)?;
        let row = self.review(review_id, &owner)?;
        let path = required(args, "path")?.replace(std::path::MAIN_SEPARATOR, "/");
        let line = args["line"].as_u64().unwrap_or_default();
        let side = nullable(text(args, "side")).unwrap_or("new").to_lowercase();
        let level = nullable(text(args, "severity"))
            .unwrap_or("note")
            .to_lowercase();
        ensure!(
            matches!(side.as_str(), "old" | "new")
                && matches!(level.as_str(), "note" | "warning" | "error" | "blocker"),
            "invalid review finding"
        );
        let body = required(args, "body")?.trim();
        ensure!(!body.is_empty(), "missing finding body");
        let id = new_execution_id("finding")?;
        self.write(|db| {
            ensure!(
                db.query_row("SELECT EXISTS(SELECT 1 FROM coding_review_file WHERE review_id=? AND path=?)", params![review_id, path], |r| r.get::<_, bool>(0))?,
                "finding path is not part of this review"
            );
            db.execute(
                "INSERT INTO coding_review_finding VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'open',?9,?10,?10)",
                params![
                    id,
                    review_id,
                    path,
                    line,
                    side,
                    level,
                    text(args, "title").chars().take(500).collect::<String>(),
                    body.chars().take(20000).collect::<String>(),
                    full_scope(&owner).to_string(),
                    now()
                ],
            )?;
            event(db, "review", review_id, row["revision"].as_u64().unwrap_or(1), "finding_added", &owner, &json!({"finding_id":id,"path":path,"severity":level}))?;
            one(db, "SELECT * FROM coding_review_finding WHERE finding_id=?", [id])
        })
    }
    pub fn findings(&self, id: &str, requested: &Value) -> Result<Vec<Value>> {
        self.review(id, requested)?;
        self.rows(
            "SELECT * FROM coding_review_finding WHERE review_id=? ORDER BY created_at,finding_id",
            [id],
        )
    }
}
