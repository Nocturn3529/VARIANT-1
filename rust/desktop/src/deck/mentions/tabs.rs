use super::*;

impl Reference {
    pub(crate) fn tab(
        owner: &str,
        id: &str,
        title: &str,
        url: &str,
        document: u64,
    ) -> Option<Self> {
        let suffix = id
            .strip_prefix("url:")
            .or_else(|| id.strip_prefix("popup:"))
            .unwrap_or(id);
        if owner.is_empty() || document==0 || suffix.is_empty() || id.len()>200
          || !suffix.bytes().all(|c|c.is_ascii_alphanumeric() || matches!(c,b'.'|b'-'|b'_'))
          || title.chars().take(161).count()>160
          || title.chars().any(|c| c.is_control() || matches!(c,
            '\u{ad}'|'\u{61c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'|'\u{fffd}'))
          || !crate::browser::manual::mention_url(url) {
            return None;
        }
        Some(Self {
            wire: json!({"kind":"embedded_tab","owner_chat_id":owner,"tab_id":id,"title":title,"url":url,"document_epoch":document}),
            label: format!(
                "Tab · {}",
                if title.trim().is_empty() {
                    "Untitled"
                } else {
                    title
                }
            ),
            detail: format!("{url}\n{id}"),
        })
    }
}

impl Draft {
    pub(crate) fn has_tabs(&self) -> bool {
        self.items
            .iter()
            .any(|row| row.wire["kind"] == "embedded_tab")
    }
    pub(crate) fn tabs_current(&self, live: &[Reference]) -> bool {
        self.items
            .iter()
            .filter(|row| row.wire["kind"] == "embedded_tab")
            .all(|row| live.iter().filter(|item| item.same(row)).count() == 1 && live.contains(row))
    }
}

#[cfg(test)]
mod checks {
    use super::*;
    use crate::deck::attachments::File;
    const PAGE: &str = "https://example.invalid/notes?topic=green";
    fn tab(owner: &str, id: &str, epoch: u64) -> Reference {
        Reference::tab(owner, id, "Notes 東京", PAGE, epoch).unwrap()
    }

    #[test]
    fn exact_browser_document_required_without_truncation_or_unsafe_links() {
        for address in [
            "",
            "about:blank",
            "file:///capture",
            "http://user@example.invalid/",
            "https://example.invalid/#private",
            "https://example.invalid/?ToKen=test",
            "https://example.invalid/?a%73sertion=test",
            "https://example.invalid/?credential_id=hidden",
            "https://example.invalid/?code=x",
            "https://example.invalid",
            "https://EXAMPLE.invalid/",
        ] {
            assert!(Reference::tab("a", "url:one", "Notes", address, 1).is_none());
        }
        for title in ["Notes\n", "Notes\u{202e}", "Edited�", &"東".repeat(161)] {
            assert!(Reference::tab("a", "url:one", title, PAGE, 1).is_none());
        }
        for id in [
            "",
            "url:",
            "popup:",
            "not allowed",
            "bad:key",
            "url:hello/there",
            &"x".repeat(201),
        ] {
            assert!(Reference::tab("a", id, "Notes", PAGE, 1).is_none());
        }
        let base = "https://example.invalid/";
        let maximum = base.to_owned() + &"x".repeat(2000 - base.len());
        assert!(Reference::tab("a", "popup:1", &"東".repeat(160), &maximum, 1).is_some());
        assert!(Reference::tab("a", "popup:1", "title", &format!("{maximum}x"), 1).is_none());
        assert!(Reference::tab("a", "one", "Notes", PAGE, 0).is_none());
    }

    #[test]
    fn changed_closed_or_reloaded_documents_fail_even_with_the_same_tab_id() {
        let item = tab("a", "url:one", 3);
        let mut d = Draft::default();
        d.items.push(item.clone());
        assert!(d.has_tabs() && d.tabs_current(std::slice::from_ref(&item)));
        assert!(!d.tabs_current(&[]));
        for row in [
            tab("b", "url:one", 3),
            tab("a", "url:two", 3),
            tab("a", "url:one", 4),
            Reference::tab("a", "url:one", "Changed", PAGE, 3).unwrap(),
            Reference::tab("a", "url:one", "Notes 東京", "https://example.invalid/", 3).unwrap(),
        ] {
            assert!(!d.tabs_current(&[row]));
        }
        assert!(!d.tabs_current(&[item.clone(), item]));
    }

    #[test]
    fn peer_and_tab_references_mix_only_with_inline_files_and_share_one_limit() {
        let mut d = super::super::tests::ready();
        assert!(d.add_mention(tab("a", "url:one", 3), 1));
        assert!(!d.add_mention(tab("a", "url:one", 4), 1));
        assert!(d.add_mention(Reference::peer("a", "chat:b", "Design").unwrap(), 1));
        for i in 1..=6 {
            assert!(d.add_mention(tab("a", &format!("popup:{i}"), 3), 1));
        }
        assert!(!d.can_mention() && !d.add_mention(tab("a", "url:extra", 3), 1));
        d.chats
            .get_mut("a")
            .unwrap()
            .files
            .add(vec![
                File::from_bytes("draft.txt", b"note".to_vec()).unwrap(),
            ])
            .unwrap();
        let cmd = d.submit().unwrap();
        assert_eq!(cmd["attachments"][0]["inline_only"], true);
        assert_eq!(cmd["references"].as_array().unwrap().len(), 8);
        assert_eq!(
            cmd["references"][0],
            json!({"kind":"embedded_tab","owner_chat_id":"a","tab_id":"url:one",
            "title":"Notes 東京","url":PAGE,"document_epoch":3})
        );
        assert_eq!(cmd["references"][1]["kind"], "peer_mention");
        assert!(cmd.get("delivery").is_none() && cmd["text"] == "");
        d.ingest(json!({"type":"chat:rejected","error":"draft_mention_changed","session_id":"a","ticket_id":cmd["ticket_id"]}));
        assert!(d.chats["a"].mentions.stale() && !d.chats["a"].files.is_empty());
        assert!(d.submit().is_none());
    }
}
