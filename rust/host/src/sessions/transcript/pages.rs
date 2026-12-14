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
            let mut len = size(&row)?;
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
