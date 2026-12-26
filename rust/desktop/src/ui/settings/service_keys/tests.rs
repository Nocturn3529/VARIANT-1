use super::super::tests::render;
use super::*;

fn deck() -> Deck {
    let mut deck = Deck::default();
    deck.online(11);
    deck.active = "chat".into();
    deck.chats.entry("chat".into()).or_default().loaded = true;
    deck.service_key_review = true;
    deck
}

fn inventory(read: &Value) -> Value {
    let rows = DESTINATIONS
        .iter()
        .map(|(service, provider, _, url)| {
            json!({"service":service,"provider":provider,"destination":url,
       "stored":provider==&"firecrawl","active":provider==&"exa"})
        })
        .rev()
        .collect::<Vec<_>>();
    json!({"type":"service-keys:result","schema":SCHEMA,"session_id":"chat","request_id":read["request_id"],
        "operation":"get","ok":true,"review_id":"a".repeat(64),"expires_in_ms":120000,"access":true,"items":rows})
}

fn load(now: Instant) -> Panel {
    let (mut p, req) = Panel::open(&deck(), now).unwrap();
    assert_eq!(
        req,
        json!({"type":"service-keys:get","request_id":req["request_id"],"session_id":"chat"})
    );
    p.receive(&inventory(&req), now);
    assert_eq!(p.review.as_ref().unwrap().rows.len(), 11);
    p
}
fn result(cmd: &Value) -> Value {
    json!({"type":"service-keys:result","schema":SCHEMA,"request_id":cmd["request_id"],"session_id":"chat","operation":if cmd["key"].is_string(){"set"}else{"clear"},
     "ok":true,"service":cmd["service"],"provider":cmd["provider"],"destination":cmd["destination"]})
}

#[test]
fn requires_main_capability_loaded_owner_and_fresh_review() {
    let now = Instant::now();
    let p = load(now);
    let mut d = deck();
    assert!(p.current(&d));
    d.active = "other".into();
    assert!(!p.current(&d));
    assert!(Panel::open(&d, now).is_none());
    d = deck();
    d.service_key_review = false;
    assert!(Panel::open(&d, now).is_none());
    d = deck();
    d.navigate(Some("other")).unwrap();
    assert!(!p.current(&d));
    d.offline();
    assert!(!d.service_key_review);
    assert!(Panel::open(&d, now).is_none());
}

#[test]
fn fixed_rows_and_access_require_exact_labels_and_unique_identity() {
    let now = Instant::now();
    for (field, value) in [
        ("/access", json!(false)),
        ("/items/0/active", json!(true)),
        ("/items/0/provider", json!("other")),
        (
            "/items/1/destination",
            json!("https://api.browser-use.com/"),
        ),
        ("/items/1/stored", json!("true")),
        ("/items/10/active", json!(true)),
        ("/expires_in_ms", json!(121000)),
        ("/review_id", json!("A".repeat(64))),
    ] {
        let (mut panel, read) = Panel::open(&deck(), now).unwrap();
        let mut page = inventory(&read);
        *page.pointer_mut(field).unwrap() = value;
        panel.receive(&page, now);
        assert!(
            panel.review.is_none() && panel.act(Action::Confirm, now).is_none(),
            "{field}"
        );
    }
    let (mut panel, read) = Panel::open(&deck(), now).unwrap();
    let mut page = inventory(&read);
    page["items"][1] = page["items"][0].clone();
    assert!(Review::parse(&page, now).is_none());
    page["items"] = json!([]);
    page["access"] = false.into();
    panel.receive(&page, now);
    panel.act(Action::Edit(0, false), now);
    assert!(panel.edit.is_none());
    assert!(!panel.review.as_ref().unwrap().access);
}

#[test]
fn browser_web_and_model_rows_are_distinct_one_use_requests() {
    let now = Instant::now();
    for (index, (service, provider, _, destination)) in DESTINATIONS.iter().enumerate() {
        let mut p = load(now);
        assert!(!p.editing() && !p.saving());
        p.act(Action::Edit(index, false), now);
        p.edit.as_mut().unwrap().key.push_str("Synthetic-key!");
        assert!(p.editing() && !p.saving());
        assert!(p.act(Action::Confirm, now).is_none());
        p.act(Action::Review, now);
        let cmd = p.act(Action::Confirm, now).unwrap();
        let expected = json!({"type":"service-keys:set","session_id":"chat","request_id":cmd["request_id"],"review_id":"a".repeat(64),
            "confirmed":true,"service":service,"provider":provider,"destination":destination,"key":"Synthetic-key!"});
        assert_eq!(cmd, expected);
        assert!(p.review.is_none() && p.edit.is_none());
        assert!(!p.editing() && p.saving());
        assert!(p.act(Action::Confirm, now).is_none());
        let mut wrong = result(&cmd);
        wrong["request_id"] = "old".into();
        p.receive(&wrong, now);
        assert!(p.pending.is_some());
        p.receive(&result(&cmd), now);
        assert!(p.pending.is_none() && p.notice.starts_with("Service key saved"));
        assert!(!p.editing() && !p.saving());
        assert!(p.act(Action::Confirm, now).is_none());
    }
}

#[test]
fn clearing_only_stored_rows_has_no_key_and_receipts_check_the_service() {
    let now = Instant::now();
    for matched in [true, false] {
        let mut p = load(now);
        p.act(Action::Edit(0, true), now);
        assert!(p.edit.is_none());
        p.act(Action::Edit(10, true), now);
        let cmd = p.act(Action::Confirm, now).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"service-keys:clear","session_id":"chat","request_id":cmd["request_id"],"review_id":"a".repeat(64),
            "confirmed":true,"service":"browser","provider":"firecrawl","destination":"https://api.firecrawl.dev"})
        );
        let mut receipt = result(&cmd);
        if !matched {
            receipt["service"] = "web".into();
        }
        p.receive(&receipt, now);
        assert_eq!(p.notice.starts_with("Service key cleared"), matched);
        assert!(p.edit.is_none() && p.review.is_none());
    }
}

#[test]
fn expiry_cancel_refresh_and_search_changes_forget_secret_inputs() {
    let now = Instant::now();
    let mut p = load(now);
    p.act(Action::Edit(2, false), now);
    for invalid in [
        String::new(),
        "key with spaces".into(),
        "🗝".into(),
        "a".repeat(8193),
    ] {
        *p.edit.as_mut().unwrap().key = invalid;
        p.act(Action::Review, now);
        assert!(!p.edit.as_ref().unwrap().reviewed);
    }
    *p.edit.as_mut().unwrap().key = "a".repeat(8192);
    p.act(Action::Review, now);
    assert!(p.edit.as_ref().unwrap().reviewed);
    p.act(Action::Cancel, now);
    assert!(p.edit.is_none());
    p.act(Action::Edit(2, false), now);
    assert!(p.edit.as_ref().unwrap().key.is_empty());
    let read = p.act(Action::Refresh, now).unwrap();
    assert!(p.edit.is_none() && p.review.is_none());
    p.receive(&inventory(&read), now);
    p.act(Action::Edit(2, false), now);
    p.changed();
    assert!(p.edit.is_none() && p.review.is_none());
    let mut p = load(now);
    p.act(Action::Edit(3, true), now);
    assert!(
        p.act(Action::Confirm, now + Duration::from_secs(120))
            .is_none()
    );
    assert!(p.review.is_none() && p.edit.is_none());
}

#[test]
fn review_names_exact_destination_and_effects_without_showing_secrets() {
    for width in [270., 540.] {
        let now = Instant::now();
        let mut p = load(now);
        p.act(Action::Edit(2, false), now);
        p.edit.as_mut().unwrap().key.push_str("Synthetic-Key-001");
        let ctx = Context::default();
        for ready in [false, true] {
            if ready {
                p.act(Action::Review, now);
            }
            let (labels, cmd) = render(&ctx, None, width, |ui| {
                p.draw(ui, &mut sidebar::Manager::default(), now)
            });
            assert!(cmd.is_none());
            assert!(labels.contains_key("https://api.exa.ai"));
            assert!(
                labels
                    .keys()
                    .any(|s| s.contains("cancels ongoing searches"))
            );
            assert!(labels.contains_key(if ready { "Save key" } else { "Review key…" }));
            assert!(
                !labels
                    .keys()
                    .any(|s| s.contains("Synthetic-Key") || s.contains(&"a".repeat(64)))
            );
        }
    }
}

#[test]
fn complete_settings_list_fits_the_standard_sidebar_and_respects_ownership() {
    let mut deck = deck();
    deck.web_search_choices = true;
    for (owned, supported) in [(true, true), (false, true), (true, false)] {
        deck.service_key_review = supported;
        let ctx = Context::default();
        let (labels, cmd) = render(&ctx, None, 780., |ui| {
            ui.set_height(480.);
            navigation::sections(
                ui,
                Page::General,
                owned,
                &deck,
                &mut sidebar::Manager::default(),
            );
            None
        });
        assert!(cmd.is_none());
        assert_eq!(labels.contains_key("Service keys"), owned && supported);
        if owned && supported {
            assert!(labels["Desktop control"].y + 12. <= 480.);
        }
    }
}

#[test]
fn service_list_keeps_actions_in_reach_on_small_and_wide_panels() {
    for width in [268., 420., 580.] {
        let ctx = Context::default();
        let now = Instant::now();
        let mut p = load(now);
        p.review.as_mut().unwrap().rows.truncate(4);
        let (labels, cmd) = render(&ctx, None, width, |ui| {
            p.draw(ui, &mut sidebar::Manager::default(), now)
        });
        assert!(cmd.is_none());
        for label in [
            "Refresh",
            "Add…",
            "Clear…",
            "Replace…",
            "https://api.firecrawl.dev",
        ] {
            assert!(labels.contains_key(label), "{width} {label}");
        }
        if width >= 420. {
            assert!(labels["Add…"].x > width - 90.);
            assert!(labels["Clear…"].x > labels["Replace…"].x);
        }
    }
}

#[test]
fn stale_reads_and_uncertain_writes_require_a_new_operator_request() {
    let now = Instant::now();
    let (mut p, cmd) = Panel::open(&deck(), now).unwrap();
    p.changed();
    p.receive(&inventory(&cmd), now);
    assert!(p.review.is_none() && p.pending.is_none());
    let cmd = p.act(Action::Refresh, now).unwrap();
    let mut received = inventory(&cmd);
    received["session_id"] = "other".into();
    p.receive(&received, now);
    assert!(p.review.is_none() && p.pending.is_some());
    p.receive(&inventory(&cmd), now);
    p.act(Action::Edit(3, true), now);
    let write = p.act(Action::Confirm, now).unwrap();
    p.changed();
    assert!(p.pending.is_some() && p.review.is_none());
    p.receive(&result(&write), now + Duration::from_secs(20));
    assert_eq!(p.notice, UNCONFIRMED);
    assert!(p.pending.is_none() && p.review.is_none());
    assert!(p.act(Action::Confirm, now).is_none());
}

#[test]
fn service_filter_preserves_destination_and_review_scope() {
    let now = Instant::now();
    let mut panel = load(now);
    panel.filter = "EXA".into();
    let ctx = Context::default();
    let (labels, command) = render(&ctx, None, 400., |ui| {
        panel.draw(ui, &mut sidebar::Manager::default(), now)
    });
    assert!(command.is_none() && labels.contains_key("https://api.exa.ai"));
    assert!(!labels.contains_key("https://huggingface.co"));
    assert!(labels.contains_key("No saved key"));
    let (_, cmd) = render(&ctx, Some(labels["Add…"]), 400., |ui| {
        panel.draw(ui, &mut sidebar::Manager::default(), now)
    });
    assert!(cmd.is_none());
    assert_eq!(panel.edit.as_ref().unwrap().index, 2);
}
