use super::{open_read_only, trimmed, Snapshot};
use anyhow::Result;
use rusqlite::Row;
use unicode_casefold::UnicodeCaseFold;

pub(super) const DISPLAY: &str = "
    json_extract(n.metadata_json,'$.origin.kind') AS origin_kind,
    json_extract(n.metadata_json,'$.origin.event') AS origin_event,
    json_extract(n.metadata_json,'$.origin.peer_id') AS origin_peer,
    json_extract(n.metadata_json,'$.origin.message_id') AS origin_message,
    json_type(n.metadata_json,'$.peer_display') IS 'object' AS peer_recorded,
    json_extract(n.metadata_json,'$.peer_display.content') AS peer_content";

pub(super) fn terms(query: &str) -> Vec<&str> {
    query
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '-'))
        .filter(|s| !s.is_empty())
        .take(20)
        .collect()
}

pub(super) fn expression(words: &[&str]) -> String {
    words
        .iter()
        .map(|s| format!("\"{s}\"*"))
        .collect::<Vec<_>>()
        .join(" AND ")
}

pub(super) fn fold(s: &str) -> String {
    s.case_fold().collect()
}

pub(super) fn excerpt(text: &str, query: &str, limit: usize, words: &[&str]) -> (String, usize) {
    if query.is_empty() {
        return (text.chars().take(limit).collect(), 0);
    }
    let folded = fold(text);
    let position = folded
        .find(&fold(query))
        .or_else(|| {
            words
                .iter()
                .filter_map(|word| folded.find(&fold(word)))
                .min()
        })
        .unwrap_or(0);
    let mut remaining = folded[..position].chars().count();
    let first = text
        .chars()
        .take_while(|c| {
            let n = c.case_fold().count();
            if remaining < n {
                return false;
            }
            remaining -= n;
            true
        })
        .count();
    let offset = first.saturating_sub(160.min(limit / 3));
    (text.chars().skip(offset).take(limit).collect(), offset)
}

impl Snapshot<'_> {
    fn peer_message(&self, row: &Row<'_>) -> Option<String> {
        let sender = row.get_ref("origin_peer").ok()?.as_str().ok()?;
        let id = row.get_ref("origin_message").ok()?.as_str().ok()?;
        let db = self
            .peers
            .get_or_init(|| open_read_only(self.peer_path).ok())
            .as_ref()?;
        let (target, text): (String, String) = db.query_row(
            "SELECT target_peer_id,content FROM peer_message WHERE message_id=? AND sender_peer_id=?",
            [id, sender], |row| Ok((row.get(0)?, row.get(1)?)),
        ).ok()?;
        (!trimmed(&target).strip_prefix("chat:")?.is_empty()).then_some(text)
    }

    pub(super) fn display(
        &self,
        row: &Row<'_>,
        role: &str,
    ) -> Result<Option<(&'static str, String)>> {
        if role != "user" {
            return Ok(None);
        }
        Ok(match row.get_ref("origin_kind")?.as_str().ok() {
            Some("goal") if row.get_ref("origin_event")?.as_str().ok() == Some("continuation") => {
                Some(("goal", "Continuing goal".into()))
            }
            Some("peer") => {
                let content = if row.get::<_, bool>("peer_recorded")? {
                    row.get_ref("peer_content")?
                        .as_str()
                        .ok()
                        .map(str::to_owned)
                } else {
                    self.peer_message(row)
                };
                Some((
                    "peer",
                    content
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "Peer message".into()),
                ))
            }
            _ => None,
        })
    }
}
