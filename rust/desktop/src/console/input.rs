use super::{Call, Console, Deck, Duration, Instant, Mode, Value, Zeroizing};
use std::collections::VecDeque;

const LIMIT: usize = 16 * 1024;

struct Pending {
    data: Zeroizing<String>,
    text: bool,
    expires: Instant,
}

#[derive(Default)]
pub(crate) struct Direct {
    pub focused: bool,
    pub selection: Option<[(usize, usize); 2]>,
    queue: VecDeque<Pending>,
}

impl Direct {
    pub fn blur(&mut self) {
        self.focused = false;
        self.queue.clear();
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn pending(&self) -> bool {
        !self.queue.is_empty()
    }
}

pub(super) struct Paste {
    text: Zeroizing<String>,
    bracketed: bool,
}

pub(super) fn invalid(c: char) -> bool {
    c.is_control()
        || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
}

impl Console {
    pub fn can_type(&self) -> bool {
        self.controls()
            && self.output.search.is_none()
            && !self.picking_split
            && self.guarded_input
            && self.output.screen.is_some()
            && self
                .selected()
                .is_some_and(|r| r.running() && r.chat_owned && r.mode == Mode::Pty)
    }

    pub fn type_key(&mut self, deck: &Deck, now: Instant, input: &str, text: bool) {
        if !self.active(deck)
            || !self.can_type()
            || self.confirming()
            || !self.direct.focused
            || self
                .request
                .as_ref()
                .is_some_and(|r| r.call.effect() && !matches!(r.call, Call::Input(_)))
        {
            self.direct.reset();
            return;
        }
        let queue = &mut self.direct.queue;
        if input.is_empty() {
            return;
        }
        if input.len() > LIMIT
            || (text && input.chars().any(invalid))
            || queue.len() >= 64
            || queue.iter().map(|k| k.data.len()).sum::<usize>() + input.len() > LIMIT
        {
            self.direct.reset();
            self.note =
                "Input paused. Unsent keys were discarded. Check the terminal before continuing.";
            return;
        }
        self.note = "";
        self.direct.selection = None;
        if text && let Some(last) = queue.back_mut().filter(|k| k.text) {
            last.data.push_str(input);
        } else {
            queue.push_back(Pending {
                data: Zeroizing::new(input.to_owned()),
                text,
                expires: now + Duration::from_secs(3),
            });
        }
    }

    pub fn flush_keys(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !self.active(deck) || !self.can_type() || self.confirming() || !self.direct.focused {
            self.direct.reset();
            return None;
        }
        if now >= self.direct.queue.front()?.expires {
            self.direct.reset();
            self.note = "Input timed out. Unsent keys were discarded.";
            return None;
        }
        if self.request.is_some() {
            return None;
        }
        let mut item = self.direct.queue.pop_front()?;
        let mut cmd = self.command(Call::Input(self.selection.clone()?), now)?;
        cmd["input_mode"] = "keys".into();
        cmd["data"] = std::mem::take(&mut *item.data).into();
        Some(cmd)
    }

    pub fn review_paste(&mut self, deck: &Deck, now: Instant, text: &str) {
        if !self.active(deck)
            || !self.can_type()
            || self.confirming()
            || !self.direct.focused
            || text.is_empty()
        {
            return;
        }
        if self.writing() || self.direct.pending() {
            self.note = "Wait for the last keys to arrive, then paste again.";
            return;
        }
        if text.len() > LIMIT
            || text
                .chars()
                .any(|c| !matches!(c, '\n' | '\r' | '\t') && invalid(c))
        {
            self.note = "Paste blocked. Use up to 16 KiB of text without control codes.";
            return;
        }
        let bracketed = self.output.screen.as_ref().is_some_and(|s| s.bracketed);
        let mut normalized = Zeroizing::new(String::with_capacity(text.len()));
        let mut skip_lf = false;
        for c in text.chars() {
            if c != '\n' || !skip_lf {
                normalized.push(if c == '\n' { '\r' } else { c });
            }
            skip_lf = c == '\r';
        }
        self.begin_review(None, now);
        if let Some(review) = &mut self.review {
            review.paste = Some(Paste {
                text: normalized,
                bracketed,
            });
            self.note = "";
        }
    }

    pub fn paste(&self) -> Option<(&str, bool)> {
        let draft = self.review.as_ref()?.paste.as_ref()?;
        Some((&draft.text, draft.bracketed))
    }

    pub fn confirm_paste(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        let review = self.review.take()?;
        if !self.active(deck)
            || !self.can_type()
            || self.writing()
            || !self.matches_review(&review, now)
        {
            return None;
        }
        let mut paste = review.paste?;
        if paste.bracketed != self.output.screen.as_ref()?.bracketed {
            self.note = "The terminal paste mode changed. Review the paste again.";
            return None;
        }
        let mut cmd = self.command(Call::Input(review.target), now)?;
        let (mode, data) = if paste.bracketed {
            (
                "bracketed_paste",
                format!("\x1b[200~{}\x1b[201~", paste.text.as_str()),
            )
        } else {
            ("paste", std::mem::take(&mut *paste.text))
        };
        cmd["input_mode"] = mode.into();
        cmd["approved"] = true.into();
        cmd["data"] = data.into();
        Some(cmd)
    }
}
