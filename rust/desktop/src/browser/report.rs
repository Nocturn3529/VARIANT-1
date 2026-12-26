use crate::deck::Deck;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const PREFIX: &str = "Browser diagnostics\n";
const LIMIT: usize = 12_000;
const LIFETIME: Duration = Duration::from_secs(30);

pub(super) struct Report {
    owner: String,
    tab: String,
    document: u64,
    created: Instant,
    text: Zeroizing<String>,
}

fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' |
            '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

fn contains_address(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "//",
        "http:",
        "https:",
        "file:",
        "data:",
        "blob:",
        "javascript:",
        "mailto:",
    ]
    .into_iter()
    .any(|marker| lower.contains(marker))
}

impl Report {
    pub(super) fn new(
        owner: &str,
        tab: &str,
        document: u64,
        body: &str,
        now: Instant,
    ) -> Option<Self> {
        if document == 0
            || [owner, tab]
                .into_iter()
                .any(|id| id.is_empty() || id.trim() != id || id.chars().any(hidden))
            || body.len() > LIMIT * 4
            || body.trim().is_empty()
            || PREFIX.len() + body.chars().count() > LIMIT
            || body.chars().any(|c| c != '\n' && hidden(c))
            || contains_address(body)
        {
            return None;
        }
        Some(Self {
            owner: owner.into(),
            tab: tab.into(),
            document,
            created: now,
            text: Zeroizing::new(format!("{PREFIX}{body}")),
        })
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn current(&self, owner: &str, tab: &str, document: u64, now: Instant) -> bool {
        self.owner == owner
            && self.tab == tab
            && self.document == document
            && now
                .checked_duration_since(self.created)
                .is_some_and(|age| age < LIFETIME)
    }

    pub(super) fn append(self, deck: &mut Deck, tab: &str, document: u64, now: Instant) -> bool {
        if !deck.ready() || !self.current(&deck.active, tab, document, now) {
            return false;
        }
        let Some(chat) = deck.chats.get_mut(&self.owner) else {
            return false;
        };
        let separator = if chat.draft.is_empty() { "" } else { "\n\n" };
        if chat.history_unavailable
            || chat.draft.len() + separator.len() + self.text.len() > 8 * 1024 * 1024
        {
            return false;
        }
        chat.draft.push_str(separator);
        chat.draft.push_str(self.text());
        chat.goals.draft_edited();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deck() -> Deck {
        let mut deck = Deck::default();
        deck.online(7);
        deck.active = "chat".into();
        for name in ["chat", "other"] {
            deck.chats.entry(name.into()).or_default().loaded = true;
        }
        deck
    }

    #[test]
    fn only_the_visible_snapshot_is_added_without_submitting() {
        for before in ["", "Existing text\n"] {
            let mut deck = deck();
            deck.chats.get_mut("chat").unwrap().draft = before.into();
            let now = Instant::now();
            let mut body = String::from("Page ready\nDownloads saved · 2");
            let report = Report::new("chat", "tab", 42, &body, now).unwrap();
            body.clear();
            let preview = "Browser diagnostics\nPage ready\nDownloads saved · 2";
            assert_eq!(report.text(), preview);
            assert_eq!(deck.chats["chat"].draft, before);
            assert!(report.append(&mut deck, "tab", 42, now + Duration::from_millis(29_999)));
            let expected = if before.is_empty() {
                preview.into()
            } else {
                format!("{before}\n\n{preview}")
            };
            assert_eq!(deck.chats["chat"].draft, expected);
            assert!(deck.chats["chat"].pending.is_none() && deck.chats["other"].draft.is_empty());
        }
    }

    #[test]
    fn stale_or_unavailable_targets_leave_both_drafts_untouched() {
        let now = Instant::now();
        for case in 0..9 {
            let mut deck = deck();
            deck.chats.get_mut("chat").unwrap().draft = "Keep".into();
            let report = Report::new("chat", "tab", 42, "Ready", now).unwrap();
            let (mut tab, mut document, mut time) = ("tab", 42, now);
            match case {
                0 => deck.active = "other".into(),
                1 => tab = "other-tab",
                2 => document += 1,
                3 => time += Duration::from_secs(30),
                4 => time -= Duration::from_millis(1),
                5 => deck.epoch = 0,
                6 => deck.chats.get_mut("chat").unwrap().loaded = false,
                7 => deck.chats.get_mut("chat").unwrap().history_unavailable = true,
                _ => document = 0,
            }
            assert!(!report.append(&mut deck, tab, document, time));
            assert_eq!(deck.chats["chat"].draft, "Keep");
            assert!(deck.chats["other"].draft.is_empty());
        }
    }

    #[test]
    fn invalid_identity_control_text_and_addresses_are_refused_without_rewriting() {
        let now = Instant::now();
        for id in ["", "  ", "tab\n", "a\u{202e}b"] {
            assert!(Report::new(id, "tab", 1, "Ready", now).is_none());
            assert!(Report::new("chat", id, 1, "Ready", now).is_none());
        }
        assert!(Report::new("chat", "tab", 0, "Ready", now).is_none());
        for body in [
            "",
            " \n ",
            "line\rbreak",
            "tab\tname",
            "\x1b[31m",
            "x\u{2066}y",
            "Page · HTTPS://example.invalid/path?a=b",
            "file:///tmp/file",
            "data:text/plain,text",
        ] {
            assert!(Report::new("chat", "tab", 1, body, now).is_none());
        }
    }

    #[test]
    fn unicode_limit_includes_the_heading_and_the_draft_byte_limit_includes_the_separator() {
        let now = Instant::now();
        let body = "字".repeat(LIMIT - PREFIX.len());
        let report = Report::new("chat", "tab", 1, &body, now).unwrap();
        assert_eq!(report.text().chars().count(), LIMIT);
        assert!(Report::new("chat", "tab", 1, &format!("{body}字"), now).is_none());
        let mut deck = deck();
        let used = 8 * 1024 * 1024 - report.text().len() - 1;
        deck.chats.get_mut("chat").unwrap().draft = "x".repeat(used);
        assert!(!report.append(&mut deck, "tab", 1, now));
        assert_eq!(deck.chats["chat"].draft.len(), used);
        assert!(deck.chats["chat"].draft.ends_with('x'));
    }
}
