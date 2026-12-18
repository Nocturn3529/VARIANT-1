use super::{child, stores::require, Check, Directory, Entry, FileLock};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

impl Check {
    pub(super) fn browser_inventory(&mut self, data: &Directory) -> Result<Option<Value>> {
        self.step = "profile_busy_or_unsafe";
        let Some(root) = child(data, "browser")? else {
            return Ok(None);
        };
        let pin = Entry::read(&root, "operations.identity")?;
        let pin_size = pin.size();
        self.entries.push(pin);
        let dir = child(&root, "operations")?;
        if dir.is_none() && pin_size.is_none() {
            return Ok(None);
        }
        let mut private_key = false;
        if let Some(folder) = &dir {
            let key = Entry::read(folder, "profile.key")?;
            if let Some((file, size, _)) = &key.observed {
                self.locks.push(FileLock::acquire(file.try_clone()?)?);
                private_key = *size == 32;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    private_key &= file.metadata()?.permissions().mode() & 0o077 == 0;
                }
            }
            self.entries.push(key);
        }
        let inventory = dir.as_ref().context("missing journal").and_then(|folder| {
            ensure!(
                pin_size == Some(64) && private_key,
                "invalid browser identity"
            );
            self.browser_counts(folder)
        });
        match inventory {
            Ok((operations, pending)) => {
                if pending != 0 {
                    self.warnings.push("pending_browser_operations");
                }
                Ok(Some(json!({"status":"inventory", "operations":operations,
                    "pending":pending, "authenticated":false})))
            }
            Err(_) => {
                self.warnings.push("browser_journal_unavailable");
                Ok(Some(json!({"status":"unavailable"})))
            }
        }
    }

    fn browser_counts(&mut self, dir: &Directory) -> Result<(i64, i64)> {
        let db = self
            .open_inventory(dir, "journal.sqlite3")?
            .context("missing browser journal")?;
        require(&db, &["profile", "operations", "events", "retired"])?;
        let valid: bool = db.query_row(
            "SELECT (SELECT count(*)=1 AND length(marker)=64 FROM profile)
             AND NOT EXISTS (SELECT 1 FROM operations o LEFT JOIN events e ON e.id=o.id
                WHERE o.pending NOT IN (0,1) OR o.pending IS NULL
                  OR (e.seq IS NULL) != o.pending OR (o.pending=0 AND e.audience IS NOT o.audience))
             AND NOT EXISTS (SELECT 1 FROM events e LEFT JOIN operations o ON e.id=o.id WHERE o.seq IS NULL)",
            [], |row| row.get(0),
        )?;
        ensure!(valid, "inconsistent browser journal");
        Ok(db.query_row(
            "SELECT count(*),count(*) FILTER (WHERE pending=1) FROM operations",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }
}
