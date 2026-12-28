use super::{Console, Deck, Duration, Instant, Kind, Review, Zeroize, Zeroizing, input};
use sha2::{Digest, Sha256};

const LIMIT: usize = 12_000;
const DRAFT_LIMIT: usize = 8 * 1024 * 1024;

pub(super) struct Draft {
    original: [u8; 32],
    append: Zeroizing<String>,
    selected: bool,
    clipped: bool,
}

impl Console {
    pub fn local_terminal(&self) -> bool {
        self.ready()
            && self
                .selected()
                .is_some_and(|row| row.key.kind == Kind::Terminal && row.chat_owned)
    }

    pub fn has_selection(&self) -> bool {
        if self.output.screen.is_some() {
            self.direct.selection.is_some()
        } else {
            self.output.plain_selection.is_some()
        }
    }

    pub fn clear_scrollback(&mut self, deck: &Deck) {
        if !self.active(deck) || !self.local_terminal() || self.writing() || self.confirming() {
            return;
        }
        self.direct.reset();
        self.output.plain_selection = None;
        self.output.search = None;
        self.output.jump_bottom = true;
        self.output.text.zeroize();
        self.output.clipped = false;
        if let Some(screen) = &mut self.output.screen {
            screen.clear_scrollback();
        }
        self.note = "";
    }

    fn draft_text(&self) -> String {
        if let Some(screen) = &self.output.screen {
            return match self.direct.selection {
                Some([a, b]) => screen.selection(a, b),
                None => screen.tail(LIMIT + 1),
            };
        }
        let text = &self.output.text;
        if let Some(range) = &self.output.plain_selection {
            return text.chars().skip(range.start).take(range.len()).collect();
        }
        text.clone()
    }

    pub fn review_output(&mut self, deck: &Deck, now: Instant) {
        if !self.active(deck)
            || !self.local_terminal()
            || self.writing()
            || self.confirming()
            || self.direct.pending()
        {
            return;
        }
        let Some(chat) = deck.current().filter(|chat| !chat.history_unavailable) else {
            self.note = "Reload this chat before adding terminal output.";
            return;
        };
        let text = Zeroizing::new(self.draft_text());
        let offset = text
            .char_indices()
            .rev()
            .nth(LIMIT)
            .map_or(0, |(i, c)| i + c.len_utf8());
        let tail = &text[offset..];
        if tail.trim().is_empty()
            || tail
                .chars()
                .any(|c| !matches!(c, '\n' | '\t') && input::invalid(c))
        {
            self.note = "Select some visible terminal text without control codes.";
            return;
        }
        let separator = if chat.draft.is_empty() { "" } else { "\n\n" };
        if chat.draft.len() + separator.len() + tail.len() > DRAFT_LIMIT {
            self.note = "This draft is too long. Shorten it or select less output.";
            return;
        }
        let Some(row) = self.selected() else { return };
        self.review = Some(Review {
            target: row.key.clone(),
            pid: row.pid,
            revision: row.revision,
            until: now + Duration::from_secs(30),
            resize: None,
            paste: None,
            draft: Some(Draft {
                original: Sha256::digest(chat.draft.as_bytes()).into(),
                append: Zeroizing::new(format!("{separator}{tail}")),
                selected: self.has_selection(),
                clipped: offset > 0,
            }),
        });
        self.direct.reset();
        self.output.plain_selection = None;
        self.note = "";
    }

    pub fn draft_review(&self) -> Option<(&str, bool, bool)> {
        let draft = self.review.as_ref()?.draft.as_ref()?;
        Some((&draft.append, draft.selected, draft.clipped))
    }

    pub fn add_to_draft(&mut self, deck: &mut Deck, now: Instant) {
        if self.draft_review().is_none() {
            return;
        }
        let Some(review) = self.review.take() else {
            return;
        };
        if !self.active(deck)
            || !self.local_terminal()
            || self.writing()
            || !self.matches_review(&review, now)
        {
            return;
        }
        let Some(draft) = review.draft else { return };
        let Some(chat) = deck.chats.get_mut(&self.owner) else {
            return;
        };
        let current: [u8; 32] = Sha256::digest(chat.draft.as_bytes()).into();
        if chat.history_unavailable || current != draft.original {
            self.note = "The draft changed. Review terminal output again.";
            return;
        }
        chat.draft.push_str(&draft.append);
        chat.goals.draft_edited();
        self.note = "Added to this chat’s draft.";
    }
}
