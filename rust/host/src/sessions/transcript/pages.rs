use super::{history, Snapshot, Transcript};
use crate::sessions::{store, SessionHead};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::io;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const PAGE: usize = 100;
const LATEST: usize = 1000;

#[derive(Clone)]
pub struct HistoryCursor {
    owner: SessionHead,
    end: usize,
    total: usize,
    boundary: String,
}

pub struct HistoryPage {
    pub session: Value,
    pub start: usize,
    pub end: usize,
    pub total: usize,
    pub earlier: Option<HistoryCursor>,
}

#[derive(Default)]
struct Encoded(usize);

impl io::Write for Encoded {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0 += data.len();
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn size(row: &Value) -> Result<usize> {
    let mut out = Encoded::default();
    serde_json::to_writer(&mut out, row)?;
    Ok(out.0)
}

fn page_size(row: &mut Value) -> Result<usize> {
    let bytes = size(row)?;
    // display::merge already placed the full passages in ordered steps.
    // Avoid losing the reply to the page limit just because those passages
    // also have a second representation for older transcript readers.
    if bytes > MAX_BYTES - 2 && row["provider_summaries"].is_array() && row["steps"].is_array() {
        row.as_object_mut().unwrap().remove("provider_summaries");
        return size(row);
    }
    Ok(bytes)
}

impl store::SessionStore {
    pub fn saved_assistant_text(&self, sid: &str, node: &str) -> Result<String> {
        self.read(|snapshot| {
            let Some(Transcript {
                cid, head, state, ..
            }) = snapshot.header(sid)?
            else {
                anyhow::bail!("Missing chat");
            };
            let ids = history::ordered(snapshot.db, &cid, &head)?;
            let mut matches = ids.iter().filter(|id| id.as_str() == node);
            let Some(id) = matches.next() else {
                anyhow::bail!("Missing reply");
            };
            ensure!(
                !id.is_empty() && matches.next().is_none(),
                "Ambiguous reply"
            );
            let rows = snapshot.visible_messages(&cid, &state, std::slice::from_ref(id))?;
            saved_text(&rows, node)
        })
    }
}

fn saved_text(rows: &[Value], node: &str) -> Result<String> {
    let [row] = rows else {
        anyhow::bail!("Missing reply");
    };
    ensure!(
        row["role"] == "assistant"
            && row["node_id"] == node
            && row.get("content_omitted").is_none()
            && size(row)? <= MAX_BYTES - 2,
        "Unavailable reply"
    );
    let Some(text) = row["text"].as_str() else {
        anyhow::bail!("Missing text");
    };
    ensure!(
        !text.trim().is_empty() && text.chars().take(12001).count() <= 12000,
        "Unavailable text"
    );
    Ok(text.to_owned())
}

impl Snapshot<'_> {
    pub(in crate::sessions) fn page(
        &self,
        sid: &str,
        before: Option<&HistoryCursor>,
    ) -> Result<Option<HistoryPage>> {
        let Some(Transcript {
            mut entry,
            cid,
            head,
            state,
        }) = self.header(sid)?
        else {
            return Ok(None);
        };
        let owner = store::resolve(self.db, sid)?;
        if entry["project"].is_object() {
            entry["branch_id"] = json!(owner.branch_id);
        }
        let ids = history::ordered(self.db, &cid, &head)?;
        let total = ids.len();
        let (end, limit) = match before {
            None => (total, LATEST),
            Some(prior)
                if prior.owner == owner
                    && total == prior.total
                    && ids.get(prior.end) == Some(&prior.boundary) =>
            {
                (prior.end, PAGE)
            }
            Some(_) => return Ok(None),
        };
        let mut bytes = 2;
        let mut messages = Vec::new();
        for id in ids[..end].iter().rev().take(limit) {
            ensure!(!id.is_empty(), "missing node id");
            let mut row = self
                .visible_messages(&cid, &state, std::slice::from_ref(id))?
                .remove(0);
            let mut len = page_size(&mut row)?;
            if len > MAX_BYTES - 2 {
                row = json!({"node_id":id,"role":row["role"],"ts":row["ts"],
                    "text":"Message too large for this view.","content_omitted":true});
                len = size(&row)?;
                ensure!(len <= MAX_BYTES - 2, "message identity too large");
            }
            bytes += len + usize::from(!messages.is_empty());
            if bytes > MAX_BYTES {
                break;
            }
            messages.push(row);
        }
        messages.reverse();
        let start = end - messages.len();
        let earlier = (start > 0).then(|| HistoryCursor {
            owner,
            end: start,
            total,
            boundary: ids[start].clone(),
        });
        entry["messages"] = Value::Array(messages);
        Ok(Some(HistoryPage {
            session: entry,
            start,
            end,
            total,
            earlier,
        }))
    }
}

#[test]
fn long_passages_can_fit_alongside_the_reply_after_deduplicating_history() {
    let pages: Vec<_> = (1..=48)
        .map(|n| {
            json!({"kind":"thinking","label":"Reasoning",
        "id":format!("thought_{n:032x}"),"source":"provider_reasoning","status":"done",
        "segment":1,"summary_page":n,"summary_revision":2,"detail":"範".repeat(16_000)})
        })
        .collect();
    let mut row = json!({"role":"assistant","text":"answer","provider_summaries":pages});
    super::display::merge(&mut row);
    assert!(size(&row).unwrap() > MAX_BYTES);
    assert!(page_size(&mut row).unwrap() <= MAX_BYTES - 2);
    assert_eq!(row["steps"].as_array().unwrap().len(), 48);
    assert_eq!(row["steps"][47]["summary_page"], 48);
    assert_eq!(row["steps"][47]["detail"], "範".repeat(16_000));
    assert_eq!(row["text"], "answer");
}
