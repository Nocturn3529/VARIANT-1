use super::{PeerService, Snapshot};
use crate::sessions::hidden_mention_char;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::HashSet;

fn name(raw: &str) -> Result<String> {
    ensure!(
        raw.chars().take(4097).count() <= 4096
            && !raw
                .chars()
                .any(|c| hidden_mention_char(c) && !matches!(c, '\r' | '\n' | '\t')),
        "invalid peer name"
    );
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    ensure!(!normalized.is_empty(), "empty peer name");
    Ok(normalized)
}

impl PeerService {
    pub fn draft_mentions(&self, chat: &str, rows: &[Value]) -> Result<String> {
        ensure!((1..=8).contains(&rows.len()), "invalid peer mention count");
        let db = self.read_db()?;
        let directory = Snapshot::new(db.as_ref(), &self.sessions, &[])?;
        let mut seen = HashSet::new();
        let mut text = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row["peer_id"].as_str().context("peer required")?;
            ensure!(
                row["kind"] == "peer_mention"
                    && row["owner_chat_id"] == chat
                    && row.as_object().is_some_and(|o| o.len() == 4)
                    && !id.is_empty()
                    && id.trim() == id
                    && !id.chars().any(hidden_mention_char)
                    && id.chars().take(513).count() <= 512
                    && seen.insert(id),
                "invalid peer reference"
            );
            let peer = directory.get(id)?;
            let display = name(peer["display_name"].as_str().context("missing peer name")?)?;
            ensure!(
                peer["peer_id"] == id
                    && peer["chat_id"] != chat
                    && row["display_name"] == display
                    && matches!(
                        peer["kind"].as_str(),
                        Some("variant_chat" | "external_harness")
                    ),
                "peer reference changed"
            );
            text.push(format!("@{display} ({id})"));
        }
        Ok(text.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_names_are_unambiguous_single_lines() {
        assert_eq!(name("  Demo\t chat\r\n東京 ").unwrap(), "Demo chat 東京");
        for bad in [
            "\n",
            "source\u{202e}",
            "copy\u{200b}",
            "truncated\u{fffd}",
            "key\0",
        ] {
            assert!(name(bad).is_err());
        }
        assert!(name(&"x".repeat(4097)).is_err());
    }
}
