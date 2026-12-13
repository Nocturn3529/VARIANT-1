use super::Snapshot;
use anyhow::Result;
use rusqlite::Row;
use unicode_casefold::UnicodeCaseFold;

pub(super) const DISPLAY: &str = "
    json_extract(n.metadata_json,'$.origin.kind') AS origin_kind,
    json_extract(n.metadata_json,'$.origin.event') AS origin_event,
    json_extract(n.metadata_json,'$.origin.peer_id') AS origin_peer,
    json_extract(n.metadata_json,'$.origin.message_id') AS origin_message,
    CASE WHEN json_extract(n.metadata_json,'$.origin.kind')='peer' THEN
        (SELECT source.runtime_chat_id FROM conversation_turn original
         JOIN conversation_branch source ON source.branch_id=original.branch_id
         WHERE original.turn_id=n.turn_id AND source.conversation_id=n.conversation_id)
    END AS origin_owner,
    CASE WHEN json_extract(n.metadata_json,'$.origin.kind')='peer'
      AND substr(n.content_text,1,14)='[Peer message]' THEN n.content_text END AS origin_wire,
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
                    self.received_display(row)
                        .and_then(|record| record["content"].as_str().map(str::to_owned))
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
