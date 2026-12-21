use super::*;

fn add(engine: &mut Engine, owner: &str) -> u64 {
    engine.command(owner, Command::Add);
    engine.snapshot(owner).active.unwrap()
}

#[test]
fn manual_navigation_requires_a_web_address() {
    assert_eq!(
        destination(" example.org/a b ").as_deref(),
        Some("https://example.org/a%20b")
    );
    assert_eq!(
        destination("http://127.0.0.1:4555/work#L2").as_deref(),
        Some("http://127.0.0.1:4555/work#L2")
    );
    for input in [
        "",
        "file:///C:/Users/other",
        r"C:\Secrets\local.txt",
        r"\\server\share",
        "javascript:alert(1)",
        "data:text/html,test",
        "about:blank",
        "https://first:second@example.org/",
        "https://example.org/\nother",
        "https://other\\@example.org",
        "mailto:foo@example.org",
        "ms-settings://camera",
        "custom://host",
        "//example.org",
    ] {
        assert_eq!(destination(input), None, "{input:?}");
    }
    assert!(destination(&format!("example.com/{}", "a".repeat(ADDRESS_LIMIT))).is_none());
}

#[test]
fn chat_ids_do_not_delegate_tab_ownership() {
    let mut engine = Engine::new(Path::new("fixture"));
    let a = add(&mut engine, "alpha");
    let b = add(&mut engine, "bravo");
    engine.command(
        "alpha",
        Command::Navigate(a, "https://example.org/one".into()),
    );
    for denied in [
        Command::Navigate(a, "https://example.org/other".into()),
        Command::Select(a),
        Command::Close(a),
        Command::Reload(a),
        Command::Stop(a),
        Command::Forward(a),
        Command::Back(a),
        Command::Cancel(a),
        Command::Save(a),
        Command::Dismiss(a),
    ] {
        engine.command("bravo", denied);
    }
    let first = engine.snapshot("alpha");
    assert_eq!(first.active, Some(a));
    assert_eq!(first.tabs[0].url, "https://example.org/one");
    assert!(first.tabs[0].loading);
    let other = engine.snapshot("bravo");
    assert_eq!(other.active, Some(b));
    assert!(other.tabs[0].url.is_empty() && !other.tabs[0].loading);
    engine.close_deleted(&["alpha".into()]);
    assert!(engine.snapshot("alpha").tabs.is_empty());
    assert_eq!(engine.snapshot("bravo").active, Some(b));
    let fresh = add(&mut engine, "alpha");
    assert_ne!(fresh, a);
    engine.command("alpha", Command::Close(a));
    assert_eq!(engine.snapshot("alpha").active, Some(fresh));
}

#[test]
fn selecting_and_closing_tabs_preserves_the_requested_neighbor() {
    let mut engine = Engine::new(Path::new("fixture"));
    let a = add(&mut engine, "owner");
    let b = add(&mut engine, "owner");
    let c = add(&mut engine, "owner");
    engine.command("owner", Command::Select(b));
    engine.command("owner", Command::Navigate(c, "example.org".into()));
    assert!(
        engine
            .snapshot("owner")
            .tabs
            .iter()
            .all(|t| t.url.is_empty())
    );
    engine.command("owner", Command::Close(b));
    assert_eq!(engine.snapshot("owner").active, Some(c));
    engine.command("owner", Command::Close(c));
    assert_eq!(engine.snapshot("owner").active, Some(a));
    engine.command("owner", Command::Close(a));
    assert!(!engine.groups.contains_key("owner"));
}

#[test]
fn invalid_addresses_never_open_a_guest_or_replace_the_last_valid_request() {
    let mut engine = Engine::new(Path::new("fixture"));
    let id = add(&mut engine, "owner");
    engine.command("owner", Command::Navigate(id, "example.com".into()));
    engine.command(
        "owner",
        Command::Navigate(id, "data:text/html,untrusted".into()),
    );
    let view = engine.snapshot("owner");
    assert!(view.error.is_some());
    assert_eq!(view.tabs[0].url, "https://example.com/");
    let entry = &engine.groups["owner"].tabs[0];
    assert!(entry.guest.is_none());
    assert_eq!(entry.requested.as_deref(), Some("https://example.com/"));
}

#[test]
fn limit_refusal_preserves_selection_and_does_not_evict_other_chats() {
    let mut engine = Engine::new(Path::new("fixture"));
    engine.command("", Command::Add);
    assert_eq!(engine.count(), 0);
    let mut last = 0;
    for _ in 0..TAB_LIMIT {
        last = add(&mut engine, "first")
    }
    assert_eq!(add(&mut engine, "first"), last);
    assert!(engine.snapshot("first").error.is_some());
    for _ in TAB_LIMIT..TOTAL_LIMIT {
        add(&mut engine, "other");
    }
    engine.command("third", Command::Add);
    assert!(engine.snapshot("third").tabs.is_empty());
    assert_eq!(engine.count(), TOTAL_LIMIT);
    engine.close_deleted(&["other".into()]);
    assert_ne!(add(&mut engine, "third"), last);
}
