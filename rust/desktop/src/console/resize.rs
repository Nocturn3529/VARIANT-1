use super::{Call, Console, Deck, Instant, Mode, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dimensions {
    pub cols: u16,
    pub rows: u16,
}

impl Dimensions {
    pub(super) fn valid(self) -> bool {
        (2..=1000).contains(&self.cols) && (1..=500).contains(&self.rows)
    }

    pub(super) fn parse(row: &Value, mode: Mode) -> Option<Self> {
        if mode != Mode::Pty
            || row["owner"]["kind"] != "chat"
            || row["capabilities"]["resize"] != true
            || row["state"] != "running"
        {
            return None;
        }
        Self::reported(row)
    }

    pub(super) fn reported(row: &Value) -> Option<Self> {
        if row
            .get("dimensions_unconfirmed")
            .is_some_and(|v| v != false)
        {
            return None;
        }
        let dims = &row["dimensions"];
        let size = Self {
            cols: dims["cols"].as_u64()?.try_into().ok()?,
            rows: dims["rows"].as_u64()?.try_into().ok()?,
        };
        size.valid().then_some(size)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Resize {
    pub before: Dimensions,
    after: Dimensions,
    fitting: bool,
}

pub(super) fn declined(msg: &Value) -> bool {
    msg["reason_code"] != "ExecutionOutcomeUnconfirmed"
        && msg.get("outcome_unconfirmed").is_none_or(|v| v == false)
        && msg.get("result").is_none()
        && ["error", "reason_code"]
            .iter()
            .all(|key| msg[*key].as_str().is_some_and(|s| !s.trim().is_empty()))
}

impl Console {
    pub fn dimensions(&self) -> Option<Dimensions> {
        let row = self.selected()?;
        (self.controls() && self.guarded_resize && row.running()).then_some(row.size)?
    }

    pub fn review_resize(&mut self, now: Instant) {
        if let Some(before) = self.dimensions() {
            self.begin_review(
                Some(Resize {
                    before,
                    after: before,
                    fitting: false,
                }),
                now,
            );
            if self.reviewing_size() {
                self.note = "";
            }
        }
    }

    pub fn resize_draft(&mut self) -> Option<(Dimensions, &mut Dimensions, &mut bool)> {
        let draft = self.review.as_mut()?.resize.as_mut()?;
        Some((draft.before, &mut draft.after, &mut draft.fitting))
    }

    pub fn reviewing_size(&self) -> bool {
        self.review.as_ref().is_some_and(|r| r.resize.is_some())
    }

    pub fn resize(&mut self, deck: &Deck, now: Instant, fit: Option<Dimensions>) -> Option<Value> {
        let review = self.review.take()?;
        let size = review.resize?;
        if !self.active(deck)
            || self.writing()
            || !self.matches_review(&review, now)
            || (size.fitting && fit != Some(size.after))
        {
            return None;
        }
        self.note = "";
        self.command(Call::Resize(review.target, size.after), now)
    }
}
