use super::*;
use std::collections::HashSet;

pub(in crate::ui::settings::external) struct Saved {
    pub(super) path: Zeroizing<String>,
    pub(super) bytes: u64,
    pub(super) hash: String,
    pub(super) parts: u64,
    pub(super) omitted: u64,
}

fn omissions(view: &Status, data: &Value, count: u64) -> Option<()> {
    let rows = data["omissions"].as_array()?;
    if rows.len() != count.min(100) as usize || data["omissions_truncated"] != (count > 100) {
        return None;
    }
    let mut seen = HashSet::new();
    let mut cells = HashSet::new();
    let mut sources = HashSet::new();
    for row in rows {
        let id = data::identifier(&row["source_id"], 1024)?;
        let part = row["part"].as_str()?;
        if row.as_object()?.len() != 3
            || row["reason"] != "retained source part unavailable"
            || !seen.insert((id, part))
        {
            return None;
        }
        sources.insert(id);
        match part {
            "result" => (),
            "source" | "output" => {
                cells.insert(id);
            }
            _ => return None,
        }
    }
    (cells.len() as u64 <= view.counts[1] && sources.len() as u64 <= view.total).then_some(())
}

impl Saved {
    fn parse(v: &Value, view: &Status, choice: &Choice) -> Option<Self> {
        let path = v["path"].as_str()?;
        let hash = v["sha256"].as_str()?;
        let bytes = v["bytes"].as_u64()?;
        let parts = v["part_count"].as_u64()?;
        let omitted = v["omission_count"].as_u64()?;
        let expected = view.total.checked_add(view.counts[1].checked_mul(2)?)?;
        if v.as_object()?.len() != 10
            || !destination::matches(&choice.path, path)
            || v["format"] != choice.format.wire()
            || v["view_id"] != view.id
            || bytes == 0
            || !crate::local_models::hex(hash, 64)
            || v["source_count"].as_u64()? != view.total
            || parts.checked_add(omitted)? != expected
        {
            return None;
        }
        omissions(view, v, omitted)?;
        Some(Self {
            path: Zeroizing::new(path.to_owned()),
            bytes,
            hash: hash.to_owned(),
            parts,
            omitted,
        })
    }
}

impl Export {
    pub(in crate::ui::settings::external) fn outcome(
        &self,
        msg: &Value,
        owner: &str,
        now: Instant,
    ) -> Outcome {
        let Stage::Pending {
            choice,
            until,
            sent: true,
            ..
        } = &self.stage
        else {
            return Outcome::Unknown;
        };
        if now >= *until
            || !self.matches(msg)
            || msg.as_object().is_none_or(|fields| fields.len() != 6)
            || msg["type"] != "external-context:result"
            || msg["operation"] != "export"
            || msg["chat_id"] != owner
        {
            return Outcome::Unknown;
        }
        if msg["ok"] == true {
            return Saved::parse(&msg["result"], &self.view, choice)
                .map_or(Outcome::Unknown, Outcome::Saved);
        }
        let error = &msg["error"];
        if msg["ok"] == false
            && error["message"].is_string()
            && error.as_object().is_some_and(|fields| fields.len() == 2)
        {
            return match error["code"].as_str() {
                Some("context_export_exists") => Outcome::Exists,
                Some("context_export_refused") => Outcome::Refused,
                _ => Outcome::Unknown,
            };
        }
        Outcome::Unknown
    }
}
