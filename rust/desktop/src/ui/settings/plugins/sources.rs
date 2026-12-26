use super::*;
use std::collections::HashSet;

#[cfg(test)]
mod tests;

pub(super) const SCHEMA: &str = "variant1.plugin-sources.v1";

impl Panel {
    pub(super) fn inspect(&mut self, now: Instant) -> Option<Value> {
        self.expire(now);
        if self.selection.is_some() || self.pending.is_some() || !self.inventory.as_ref()?.inspect {
            return None;
        }
        self.reset("");
        let id = Uuid::new_v4().to_string();
        let cmd = json!({"type":"extension-v2:sources","chat_id":self.viewer,"request_id":id});
        self.pending = Some(Pending {
            id,
            started: now,
            operation: "sources",
            receipt: None,
        });
        Some(cmd)
    }
}

fn folder(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && !s.ends_with([' ', '.'])
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b' ' | b'.' | b'-'))
}

pub(super) struct Stats {
    skipped: u64,
    unchanged: u64,
}

impl Stats {
    pub(super) fn parse(data: &Value, rows: &[Value]) -> Option<Self> {
        let skipped = data["skipped"].as_u64()?;
        let unchanged = data["unchanged"].as_u64()?;
        if skipped
            .checked_add(unchanged)?
            .checked_add(rows.len() as u64)?
            > 100
        {
            return None;
        }
        let mut folders = HashSet::new();
        let (mut files, mut bytes) = (0, 0);
        for row in rows {
            let name = row["folder"].as_str()?;
            let count = row["files"].as_u64().filter(|n| (1..=4096).contains(n))?;
            let size = row["bytes"]
                .as_u64()
                .filter(|n| (1..=67108864).contains(n))?;
            files += count;
            bytes += size;
            if row.as_object()?.len() != 9
                || !folder(name)
                || !folders.insert(name)
                || row["active_digest"] == row["package_digest"]
                || row["active_version"] == row["version"]
                || files > 4096
                || bytes > 67108864
            {
                return None;
            }
        }
        Some(Self { skipped, unchanged })
    }

    pub(super) fn draw(
        &self,
        ui: &mut Ui,
        manager: &mut sidebar::Manager,
        rows: &[Value],
        query: &str,
    ) -> Option<usize> {
        ui.monospace("config/plugins");
        ui.weak(format!(
            "{} available   ·   {} already installed   ·   {} skipped",
            rows.len(),
            self.unchanged,
            self.skipped
        ));
        if self.skipped > 0 {
            ui.weak("Unsupported or ambiguous folders are skipped.");
        }
        let mut selected = None;
        let mut found = false;
        for (index, row) in rows.iter().enumerate() {
            if !matches_filter(row, query) {
                continue;
            }
            found = true;
            ui.separator();
            ui.monospace(string(&row["package_id"]));
            describe(ui, row);
            let button = ui.button("Review install…");
            if index == 0 {
                manager.watch("Review install…", &button);
            }
            if button.clicked() {
                selected = Some(index);
            }
        }
        if !found && !rows.is_empty() {
            ui.weak("No matching packages in config/plugins.");
        }
        selected
    }
}

pub(super) fn describe(ui: &mut Ui, row: &Value) {
    ui.monospace(format!("config/plugins/{}", string(&row["folder"])));
    ui.label(format!(
        "Version {}   ·   {} files   ·   {} bytes",
        string(&row["version"]),
        row["files"],
        row["bytes"]
    ));
    if row["active_version"] != "" {
        ui.weak(format!(
            "Active version {} will remain active.",
            string(&row["active_version"])
        ));
    }
}
