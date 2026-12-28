use super::*;
use std::collections::HashSet;

const SCHEMA: &str = "variant1.session-context-result.v1";
pub(super) const CHUNK: u64 = 12_000;
pub(super) const LIMIT: usize = 25;

fn safe(c: char) -> bool {
    !c.is_control()
        && !matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
}

pub(super) fn identifier(v: &Value, limit: usize) -> Option<&str> {
    v.as_str().filter(|s| {
        !s.is_empty() && s.trim() == *s && s.chars().count() <= limit && s.chars().all(safe)
    })
}

pub(super) fn valid_query(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && s.chars().count() <= 1000 && s.chars().all(safe)
}

fn plain(v: &Value, limit: usize) -> Option<String> {
    let raw = v.as_str().filter(|s| s.chars().count() <= limit)?;
    Some(
        raw.chars()
            .map(|c| {
                if safe(c) || matches!(c, '\n' | '\t') {
                    c
                } else {
                    '\u{fffd}'
                }
            })
            .collect(),
    )
}

fn owned(row: &Value, chat: &str) -> bool {
    row["source_chat_id"] == chat
        && row.get("child_id").is_none_or(|id| id == "")
        && row.get("chat_id").is_none_or(|id| id == chat)
}

fn items(v: &Value) -> Option<&[Value]> {
    (v["schema"] == SCHEMA).then_some(())?;
    v["items"]
        .as_array()
        .filter(|a| a.len() <= LIMIT)
        .map(Vec::as_slice)
}

pub(super) struct Views {
    pub rows: Vec<(String, f64)>,
    source: Option<String>,
    pub cursor: Option<String>,
}

impl Views {
    pub fn parse(
        v: &Value,
        chat: &str,
        child: Option<&owners::Child>,
        prior: Option<&Views>,
    ) -> Option<Self> {
        let mut source = prior.and_then(|p| p.source.clone());
        let mut rows = Vec::new();
        let mut ids = HashSet::new();
        let mut last = prior
            .and_then(|p| p.rows.last())
            .map(|(id, at)| (*at, id.as_str()));
        for row in items(v)? {
            let id = identifier(&row["view_id"], 512)?;
            let at = row["created_at"]
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.)?;
            if let Some(agent) = child {
                let owner = child_source(&row["source_chat_id"], chat)?;
                if row["child_id"] != agent.id
                    || row.get("chat_id").is_some_and(|id| id != chat)
                    || source.as_deref().is_some_and(|prior| prior != owner)
                {
                    return None;
                }
                source = Some(owner.to_owned());
            } else if !owned(row, chat) || row["child_id"] != "" {
                return None;
            }
            if !ids.insert(id)
                || last.is_some_and(|pair| pair <= (at, id))
                || prior.is_some_and(|p| p.rows.iter().any(|(old, _)| old == id))
            {
                return None;
            }
            rows.push((id.to_owned(), at));
            last = Some((at, id));
        }
        let cursor = match (v["has_more"].as_bool()?, v.get("next_cursor")?) {
            (false, Value::Null) => None,
            (true, value) if !rows.is_empty() => {
                let key = identifier(value, 8192)?;
                if prior.is_some_and(|p| p.cursor.as_deref() == Some(key)) {
                    return None;
                }
                Some(key.to_owned())
            }
            _ => return None,
        };
        Some(Self {
            rows,
            cursor,
            source,
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Status {
    pub id: String,
    pub source: String,
    pub child: Option<owners::Child>,
    pub counts: [u64; 3],
    pub total: u64,
}

pub(super) const KINDS: [&str; 3] = ["message", "cell", "snapshot"];

fn child_source<'a>(v: &'a Value, owner: &str) -> Option<&'a str> {
    identifier(v, 512).filter(|s| {
        *s != owner
            && s.strip_prefix("childchat_")
                .is_some_and(|id| !id.is_empty())
    })
}

impl Panel {
    pub(super) fn parse_status(&self, v: &Value, id: &str) -> Option<Status> {
        if v["schema"] != SCHEMA || v["view_id"] != id {
            return None;
        }
        let marked = v["watermarks"].get("source_chat_id");
        let source = if self.child.is_some() {
            let source = child_source(marked?, &self.owner)?;
            if self
                .views
                .as_ref()?
                .source
                .as_deref()
                .is_some_and(|s| s != source)
                || self.selected.as_ref().is_some_and(|s| s.source != source)
            {
                return None;
            }
            source.to_owned()
        } else {
            if marked.is_some_and(|s| s != &self.owner) {
                return None;
            }
            self.owner.clone()
        };
        let mut counts = [0; 3];
        let mut total = 0u64;
        for (name, value) in v["counts"].as_object()? {
            let i = KINDS.iter().position(|k| *k == name)?;
            counts[i] = value.as_u64()?;
            total = total.checked_add(counts[i])?;
        }
        Some(Status {
            id: id.into(),
            source,
            child: self.child.clone(),
            counts,
            total,
        })
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Filter {
    pub kind: &'static str,
    pub query: Option<String>,
}

pub(super) struct Record {
    pub kind: &'static str,
    pub key: String,
    pub ordinal: u64,
    pub preview: String,
    pub offset: Option<u64>,
}

pub(super) struct Page {
    pub start: u64,
    pub filter: Filter,
    pub records: Vec<Record>,
    pub cursor: Option<u64>,
    pub incomplete: u64,
}

impl Page {
    pub fn parse(v: &Value, chat: &str, view: &Status, filter: Filter, after: u64) -> Option<Self> {
        if v["view_id"] != view.id {
            return None;
        }
        let search = filter.query.is_some();
        let mut records = Vec::new();
        let mut ids = HashSet::new();
        let mut cursor = after;
        for row in items(v)? {
            let ordinal = row["ordinal"].as_u64()?;
            let key = identifier(&row["source_id"], 1024)?;
            let kind = KINDS.into_iter().find(|k| row["kind"] == *k)?;
            if !owned(row, chat)
                || ordinal < cursor
                || ordinal >= view.total
                || !ids.insert(key)
                || (!filter.kind.is_empty() && kind != filter.kind)
            {
                return None;
            }
            let (preview, offset) = if search {
                if row
                    .get("offset_unit")
                    .is_some_and(|unit| unit != "Unicode characters")
                {
                    return None;
                }
                (
                    plain(&row["snippet"], 600)?,
                    Some(row["match_offset"].as_u64()?),
                )
            } else {
                (plain(&row["preview"], 600)?, None)
            };
            records.push(Record {
                kind,
                key: key.into(),
                ordinal,
                preview,
                offset,
            });
            cursor = ordinal.checked_add(1)?;
        }
        let next = match (v["has_more"].as_bool()?, v.get("next_cursor")?) {
            (false, Value::Null) => None,
            (true, n)
                if !records.is_empty() && n.as_u64() == Some(cursor) && cursor < view.total =>
            {
                Some(cursor)
            }
            _ => return None,
        };
        let incomplete = if search {
            v["cell_search_incomplete_count"].as_u64()?
        } else {
            0
        };
        Some(Self {
            start: after,
            filter,
            records,
            cursor: next,
            incomplete,
        })
    }
}

pub(super) struct Detail {
    pub row: usize,
    pub part: &'static str,
    pub offset: u64,
    pub total: u64,
    pub next: Option<u64>,
    pub text: String,
}

impl Detail {
    pub fn parse(
        v: &Value,
        chat: &str,
        view: &Status,
        record: &Record,
        request: Expansion,
    ) -> Option<Self> {
        let source = &v["source"];
        if v["schema"] != SCHEMA
            || v["view_id"] != view.id
            || !owned(source, chat)
            || source["source_id"] != record.key
            || source["kind"] != record.kind
            || v["offset"].as_u64() != Some(request.offset)
            || v["offset_unit"] != "Unicode characters"
        {
            return None;
        }
        let total = v["total_chars"].as_u64()?;
        let length = total.checked_sub(request.offset)?.min(CHUNK);
        let text = plain(&v["text"], CHUNK as usize)?;
        if request.total.is_some_and(|n| n != total) || text.chars().count() as u64 != length {
            return None;
        }
        let end = request.offset.checked_add(length)?;
        let next = (end < total).then_some(end);
        if v["has_more"] != next.is_some() || v.get("next_offset")? != &json!(next) {
            return None;
        }
        Some(Self {
            row: request.row,
            part: request.part,
            offset: request.offset,
            total,
            next,
            text,
        })
    }
}
