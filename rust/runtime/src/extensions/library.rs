use super::{
    catalog,
    manifest::{public_manifest, Manifest, MANIFEST},
    source::{check, Snapshot},
    Extensions,
};
use crate::artifacts::files::Directory;
use anyhow::{ensure, Result};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use unicode_casefold::UnicodeCaseFold;

fn fold(text: &str) -> String {
    text.case_fold().collect()
}

impl Extensions {
    fn rows(
        &self,
        query: &str,
        active: bool,
        kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        let db = catalog::connect(&self.root, false)?;
        let mut stmt=db.prepare(
           "WITH ranked AS (SELECT p.*,row_number() OVER(PARTITION BY p.package_id ORDER BY p.installed_at DESC,p.version DESC) AS n
             FROM extension_package_v2 AS p WHERE p.status='ready')
            SELECT p.package_id,p.name,p.version,p.package_digest,coalesce(a.package_digest,''),coalesce(a.catalog_revision,''),
             p.manifest_json,p.installed_at,(SELECT count(*) FROM extension_contribution_v2 c
             WHERE c.package_digest=p.package_digest AND (?2='' OR c.kind=?2)) AS contribution_count
            FROM ranked p LEFT JOIN extension_activation_v2 a ON a.package_id=p.package_id
            WHERE ((?1 AND a.package_digest=p.package_digest) OR (NOT ?1 AND p.n=1))
            AND (?2='' OR contribution_count>0)
            AND (lower(p.package_id) LIKE ?3 OR lower(p.name) LIKE ?3 OR
             (?4 AND EXISTS(SELECT 1 FROM extension_contribution_v2 c
                 WHERE c.package_digest=p.package_digest AND (lower(c.contribution_id) LIKE ?3 OR
                   (c.kind!='mcp_server' AND lower(c.descriptor_json) LIKE ?3)))))
            ORDER BY p.name,p.package_id LIMIT ?5")?;
        let mut rows = stmt.query(params![
            active,
            kind.unwrap_or(""),
            format!("%{}%", fold(query)),
            kind.is_some(),
            limit
        ])?;
        let mut results = Vec::new();
        while let Some(row) = rows.next()? {
            let text = |i: usize| row.get::<_, String>(i);
            let hash = text(3)?;
            let current = text(4)?;
            let mut item = json!({"package_id":text(0)?,"name":text(1)?,"version":text(2)?,
                "package_digest":hash,"active_digest":current,"active":hash==current,
                "catalog_revision":text(5)?,"manifest":public_manifest(serde_json::from_str(&text(6)?)?),
                "installed_at":row.get::<_,f64>(7)?});
            if kind.is_some() {
                item["contribution_count"] = row.get::<_, u64>(8)?.into();
            }
            results.push(item);
        }
        Ok(results)
    }

    pub fn list_packages(
        &self,
        query: &str,
        active_only: bool,
        limit: usize,
    ) -> Result<Vec<Value>> {
        self.rows(query, active_only, None, limit.clamp(1, 5000))
    }

    pub fn search(&self, query: &str, kind: &str, limit: usize) -> Result<Vec<Value>> {
        self.rows(query, true, Some(kind), limit.clamp(1, 500))
    }

    pub fn plugins(&self, query: &str, limit: usize) -> Result<Vec<Value>> {
        let limit = limit.clamp(1, 5000);
        let mut output = self.list_packages(query, false, limit)?;
        let db = catalog::connect(&self.root, false)?;
        let mut stmt = db.prepare(
            "SELECT kind FROM extension_contribution_v2 WHERE package_digest=? ORDER BY kind",
        )?;
        for row in &mut output {
            let kinds = stmt
                .query_map([row["package_digest"].as_str().unwrap()], |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            row["description"] = row["manifest"]["description"]
                .as_str()
                .unwrap_or_default()
                .into();
            row["contribution_count"] = kinds.len().into();
            row["contribution_kinds"] = json!(kinds.into_iter().collect::<BTreeSet<_>>());
            row["status"] = "ready".into();
        }
        let needle = fold(query);
        let errors = self
            .scan_errors
            .lock()
            .map_err(|_| anyhow::anyhow!("extension scan unavailable"))?;
        for (path, message) in errors.iter() {
            if output.len() >= limit {
                break;
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if !fold(&name).contains(&needle) && !fold(message).contains(&needle) {
                continue;
            }
            output.push(json!({"package_id":format!("invalid:{name}"),"name":name,"version":"","package_digest":"",
                "catalog_revision":"","active":false,"description":"Plugin could not be loaded.","contribution_count":0,
                "contribution_kinds":[],"status":"error","error":message,"source_path":path}));
        }
        Ok(output)
    }

    fn discover(&self, path: &Path, cancelled: &dyn Fn() -> bool) -> Result<&'static str> {
        let snapshot = Snapshot::read(path, cancelled)?;
        let manifest = Manifest::read(path, &snapshot)?;
        let db = catalog::connect(&self.root, false)?;
        let previous: Option<String> = db
            .query_row(
                "SELECT package_digest FROM extension_package_v2 WHERE package_id=? AND version=?",
                params![manifest.id, manifest.version.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(hash) = previous {
            ensure!(
                hash == snapshot.digest,
                "this plugin version changed; increment its version before rescanning"
            );
            return Ok("unchanged");
        }
        let active:Option<bool>=db.query_row("SELECT a.package_digest IS NOT NULL FROM extension_package_v2 p LEFT JOIN extension_activation_v2 a USING(package_id) WHERE p.package_id=? LIMIT 1",
            [&manifest.id],|r|r.get(0)).optional()?;
        self.install_checked(
            path,
            active.unwrap_or(true),
            cancelled,
            Some(&snapshot.digest),
            false,
        )?;
        Ok(if active.is_some() {
            "updated"
        } else {
            "installed"
        })
    }

    pub fn rescan(&self) -> Result<Value> {
        self.rescan_cancellable(&|| false)
    }

    pub fn rescan_cancellable(&self, cancelled: &dyn Fn() -> bool) -> Result<Value> {
        let mut result =
            json!({"discovered":0,"installed":0,"updated":0,"unchanged":0,"errors":[]});
        let mut errors = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for root in &self.plugin_sources {
            check(cancelled)?;
            if !root.is_dir() {
                continue;
            }
            let root = Directory::open(root, false)?.path;
            if !seen.insert(fold(&root.to_string_lossy())) {
                continue;
            }
            let mut sources = fs::read_dir(&root)?
                .map(|entry| entry.map(|f| f.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            sources.sort_by_cached_key(|path| fold(&path.to_string_lossy()));
            for source in sources {
                check(cancelled)?;
                if !source.join(MANIFEST).is_file() {
                    continue;
                }
                result["discovered"] = json!(result["discovered"].as_u64().unwrap() + 1);
                match self.discover(&source, cancelled) {
                    Ok(field) => result[field] = json!(result[field].as_u64().unwrap() + 1),
                    Err(e) => {
                        check(cancelled)?;
                        errors.insert(source, e.to_string());
                    }
                }
            }
        }
        result["errors"] = Value::Array(
            errors
                .iter()
                .map(|(path, error)| json!({"source_path":path,"error":error}))
                .collect(),
        );
        *self
            .scan_errors
            .lock()
            .map_err(|_| anyhow::anyhow!("extension scan unavailable"))? = errors;
        Ok(result)
    }
}
