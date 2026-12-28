use super::*;
use crate::deck::Summary;

struct Harness {
    browser: Browser,
    deck: Deck,
    ctx: Context,
    _profile: tempfile::TempDir,
}

impl Harness {
    fn new() -> Self {
        let profile = tempfile::tempdir().unwrap();
        let mut browser = Browser::new(profile.path());
        let mut deck = Deck::default();
        deck.active = "a".into();
        deck.sessions.push(Summary {
            id: "b".into(),
            ..Default::default()
        });
        browser.register(false);
        browser.receive(&json!({"type":"browser:host:registered","available":true}));
        Self {
            browser,
            deck,
            ctx: Context::default(),
            _profile: profile,
        }
    }
    fn step(&mut self) -> Vec<Value> {
        self.browser
            .prepare(&self.ctx, &eframe::Frame::_new_kittest(), &self.deck);
        self.browser.finish(&self.ctx)
    }
    fn call(&mut self, owner: &str, mut cmd: Value) -> Value {
        let id = Uuid::new_v4().to_string();
        cmd["owner_chat_id"] = json!(owner);
        if cmd.get("run_id").is_none() {
            cmd["run_id"] = json!("r")
        }
        self.browser
            .receive(&json!({"id":id,"type":"browser:host:command","command":cmd}));
        let replies = self.step();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["type"], "browser:host:result");
        assert_eq!(replies[0]["id"], id);
        replies[0]["result"].clone()
    }
}

#[test]
fn stalled_browser_hint_is_owner_scoped_and_ignores_inventory() {
    let mut h = Harness::new();
    for (id, owner, action) in [
        ("1", "a", "tabs"),
        ("2", "b", "read"),
        ("3", "c", "downloads"),
    ] {
        h.browser
            .receive(&json!({"type":"browser:host:command","id":id,
            "command":{"owner_chat_id":owner,"action":action}}));
    }
    let received = h.browser.bridge.queue[1].received;
    assert!(!h.browser.slow_action("b", received));
    let later = received + Duration::from_millis(2500);
    assert!(h.browser.slow_action("b", later));
    for other in ["", "a", "c"] {
        assert!(!h.browser.slow_action(other, later));
    }
    assert_eq!(h.browser.bridge.queue.len(), 3);
    h.browser.disconnect();
    assert!(!h.browser.slow_action("b", later));
}

#[test]
fn reject_cross_chat_ids_and_conflicting_targets_before_navigation() {
    let mut h = Harness::new();
    let create = json!({"action":"new_page","tab_id":"url:one"});
    assert_eq!(h.call("a", create.clone())["ok"], true);
    assert!(h.browser.open);
    h.browser.open = false;
    for owner in ["b", "", "other"] {
        assert_eq!(h.call(owner, create.clone())["code"], "TAB_NOT_FOUND");
        assert_eq!(
            h.call(owner, json!({"action":"read","target_id":"url:one"}))["code"],
            "TAB_NOT_FOUND"
        );
    }
    assert_eq!(
        h.call(
            "a",
            json!({"action":"read","target_id":"url:one","tab_id":"x"})
        )["code"],
        "TAB_NOT_FOUND"
    );
    assert_eq!(
        h.call("a", json!({"action":"read","tab_id":true}))["code"],
        "TAB_NOT_FOUND"
    );
    assert_eq!(
        h.call("a", json!({"action":"navigate","url":"file:///invalid"}))["code"],
        "INVALID_URL"
    );
    assert_eq!(
        h.call("a", json!({"action":"evaluate","expression":"1"}))["code"],
        "UNSUPPORTED_BROWSER_COMMAND"
    );
    let row = h.call("a", json!({"action":"read","target_id":"url:one"}));
    assert_eq!(row["state"]["tab_id"], "url:one");
    assert_eq!(row["state"]["owner_chat_id"], "a");
    assert_eq!(row["state"]["storage_scope"], "chat_until_quit");
    assert_eq!(row["text"], "");
    assert_eq!(h.call("a", create)["tabs"].as_array().unwrap().len(), 1);
    assert!(!h.browser.open);
}

#[test]
fn hidden_cleanup_retains_shown_marked_and_user_pages_and_original_openers() {
    let mut h = Harness::new();
    h.call("b", json!({"action":"new_page","tab_id":"marked"}));
    h.call(
        "b",
        json!({"action":"new_page","tab_id":"temp","internal":true}),
    );
    h.call("b", json!({"action":"new_page","tab_id":"kept"}));
    assert!(!h.browser.open);
    let group = h.browser.groups.get_mut("b").unwrap();
    group.tabs[2].meta.shown = true;
    group.add();
    let selected = group.tabs[group.current].meta.id.clone();
    let mark = h.call(
        "b",
        json!({"action":"mark_page","tab_id":"marked","mark":"handoff","run_id":"next"}),
    );
    assert_eq!(mark["target"]["opened_run_id"], "r");
    assert_eq!(mark["target"]["kept"], "handoff");
    let activation = h.call(
        "b",
        json!({"action":"activate_page","tab_id":"kept","visible":true}),
    );
    assert_eq!(activation["target"]["active"], false);
    assert_eq!(activation["target"]["shown"], false);
    assert_eq!(activation["target"]["kept"], "shown");
    assert!(!h.browser.open);
    let receipt = h.call("b", json!({"action":"cleanup_run"}));
    assert_eq!(receipt["closed"], json!(["temp"]));
    assert_eq!(receipt["tabs"][2]["tab_id"], selected);
    assert_eq!(receipt["tabs"][2]["active"], true);
    assert_eq!(receipt["tabs"][2]["opened_by"], "user");
    assert_eq!(
        h.call("b", json!({"action":"state"}))["state"]["tab_id"],
        "kept"
    );
    assert_eq!(
        h.call("b", json!({"action":"close_page","tab_id":"kept"}))["ok"],
        true
    );
    assert_eq!(
        h.call("b", json!({"action":"state"}))["state"]["tab_id"],
        selected
    );
    assert_eq!(
        h.call("b", json!({"action":"close_page","tab_id":"kept"}))["code"],
        "TAB_NOT_FOUND"
    );
}

#[test]
fn run_cleanup_requires_an_untargeted_command_and_exact_chat_and_run() {
    let mut h = Harness::new();
    for (owner, run, name) in [
        ("a", "r", "ephemeral"),
        ("a", "r2", "other-run"),
        ("b", "r", "other-chat"),
    ] {
        let opened = h.call(
            owner,
            json!({
                "action":"new_page","tab_id":name,"run_id":run,"internal":true
            }),
        );
        assert_eq!(opened["ok"], true);
    }
    let group = h.browser.groups.get_mut("a").unwrap();
    group.add();
    let selected = group.tabs[group.current].meta.id.clone();
    for (id, owner, fields) in [
        ("missing", "a", json!({})),
        ("null", "a", json!({"run_id":null})),
        ("wrong-type", "a", json!({"run_id":7})),
        ("empty", "a", json!({"run_id":""})),
        ("space", "a", json!({"run_id":" r"})),
        ("control", "a", json!({"run_id":"r\n"})),
        ("long", "a", json!({"run_id":"r".repeat(257)})),
        ("bad\nid", "a", json!({"run_id":"r"})),
        ("target", "a", json!({"run_id":"r","tab_id":"ephemeral"})),
        (
            "foreign",
            "a",
            json!({"run_id":"r","target_id":"other-chat"}),
        ),
        ("empty-owner", "", json!({"run_id":"r"})),
        ("unknown", "unknown", json!({"run_id":"r"})),
    ] {
        let mut cmd = fields;
        cmd["owner_chat_id"] = json!(owner);
        cmd["action"] = json!("cleanup_run");
        h.browser
            .receive(&json!({"id":id,"type":"browser:host:command","command":cmd}));
        assert_eq!(h.step()[0]["result"]["ok"], false, "{id}");
        assert_eq!(h.browser.groups["a"].tabs.len(), 3);
        assert_eq!(h.browser.groups["b"].tabs.len(), 1);
    }
    let reply = h.call("a", json!({"action":"cleanup_run"}));
    assert_eq!(reply["closed"], json!(["ephemeral"]));
    assert_eq!(reply["tabs"][0]["id"], "other-run");
    assert_eq!(reply["tabs"][1]["id"], selected);
    assert_eq!(reply["tabs"][1]["active"], true);
    assert_eq!(h.browser.groups["b"].tabs[0].meta.id, "other-chat");
    assert_eq!(
        h.call("a", json!({"action":"cleanup_run"}))["closed"],
        json!([])
    );
}

#[test]
fn ignore_duplicates_disconnected_and_expired_requests_without_replay() {
    let mut h = Harness::new();
    let msg = json!({"type":"browser:host:command","id":"new","command":{"action":"new_page","owner_chat_id":"a","internal":true,"run_id":"one"}});
    h.browser.receive(&msg);
    h.browser.receive(&msg);
    assert_eq!(h.step().len(), 1);
    assert_eq!(h.browser.groups["a"].tabs.len(), 1);
    assert!(!h.browser.open);
    h.browser.receive(&msg);
    assert!(h.step().is_empty());
    let mut next = msg.clone();
    next["id"] = json!("late");
    h.browser.receive(&next);
    h.browser.bridge.queue[0].received = Instant::now() - Duration::from_secs(26);
    assert_eq!(h.step()[0]["result"]["code"], "HOST_TIMEOUT");
    next["id"] = json!("pending");
    h.browser.receive(&next);
    h.browser.disconnect();
    h.browser.receive(&msg);
    assert!(h.step().is_empty());
    let req = h.browser.register(false);
    let mut error = json!({"type":"error","error":"unsupported_operation","request_id":"not-ours"});
    assert!(!h.browser.registration_unavailable(&error));
    error["request_id"] = req["request_id"].clone();
    assert!(h.browser.registration_unavailable(&error));
    h.browser.register(false);
    h.browser.receive(&json!({"type":"browser:host:registered","available":true,"active_runs":[{"owner_chat_id":"a","run_id":"one"}]}));
    assert_eq!(h.browser.groups["a"].tabs.len(), 1);
    h.browser.receive(&json!({"type":"browser:host:registered","available":true,"active_runs":[{"owner_chat_id":"b","run_id":"one"}]}));
    assert!(h.browser.groups["a"].tabs.is_empty());
}

#[test]
fn serialize_within_a_chat_without_blocking_another_owner() {
    let mut h = Harness::new();
    h.call("a", json!({"action":"new_page","tab_id":"one"}));
    h.browser.groups["a"].tabs[0].loading.set(true);
    for (owner, id, action) in [("a", "r", "read"), ("a", "t", "tabs"), ("b", "u", "tabs")] {
        h.browser.receive(&json!({"type":"browser:host:command","id":id,"command":{"owner_chat_id":owner,"action":action}}));
    }
    let replies = h.step();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["id"], "u");
    h.browser.groups["a"].tabs[0].loading.set(false);
    assert_eq!(h.step()[0]["id"], "r");
    assert_eq!(h.step()[0]["id"], "t");
    assert!(h.step().is_empty());
}

#[test]
fn capture_requires_an_explicit_open_target_from_the_right_chat() {
    let mut h = Harness::new();
    h.call("a", json!({"action":"new_page","tab_id":"one"}));
    h.call("a", json!({"action":"new_page","tab_id":"two"}));
    h.browser.open = false;
    for (owner, command, expected) in [
        ("b", json!({"tab_id":"one"}), "TAB_NOT_FOUND"),
        ("a", json!({}), "TAB_NOT_FOUND"),
        ("a", json!({"tab_id":"missing"}), "TAB_NOT_FOUND"),
        (
            "a",
            json!({"tab_id":"one","target_id":"two"}),
            "TAB_NOT_FOUND",
        ),
        ("a", json!({"tab_id":"one"}), "GUEST_NOT_READY"),
    ] {
        let mut message = command;
        message["action"] = "screenshot".into();
        let receipt = h.call(owner, message);
        assert_eq!(receipt["code"], expected);
        assert!(receipt.get("image").is_none());
    }
    let group = &h.browser.groups["a"];
    assert!(!h.browser.open);
    assert_eq!(group.bound, "two");
    assert_eq!(group.tabs[group.current].meta.id, "two");
    assert!(group.tabs.iter().all(|tab| tab.view.is_none()));
}

#[test]
fn read_rejects_a_changed_document_and_limits_unicode_by_character() {
    let mut h = Harness::new();
    h.call("a", json!({"action":"new_page","tab_id":"one"}));
    let group = h.browser.groups.get_mut("a").unwrap();
    let job = |document, url: &str| Job {
        envelope: Envelope {
            id: "observation".into(),
            owner: "a".into(),
            body: json!({"action":"read","max_chars":3}),
            received: Instant::now(),
        },
        tab: "one".into(),
        movement: None,
        navigation_serial: None,
        capture: None,
        page: Some(document::Operation::fixture(
            document,
            json!({"url":url,"title":"Title","text":"東京🪴 entry","elements":[]}),
        )),
        navigated: false,
    };
    let current = group.tabs[0].document.get();
    assert_eq!(
        job(current, "about:blank").poll(group, &h.ctx).unwrap()["text"],
        "東京🪴"
    );
    for mut stale in [
        job(current + 1, "about:blank"),
        job(current, "https://example.org/"),
    ] {
        let error = stale.poll(group, &h.ctx).unwrap();
        assert_eq!(error["code"], "STALE_DOCUMENT");
        assert!(!error.to_string().contains("東京"));
    }
}

#[test]
fn only_retained_and_user_tabs_are_restored_without_loading_them() {
    let mut h = Harness::new();
    h.call("b", json!({"action":"new_page","tab_id":"scratch"}));
    h.call("b", json!({"action":"new_page","tab_id":"retained"}));
    let group = h.browser.groups.get_mut("b").unwrap();
    group.tabs[0].loaded = "https://example.org/scratch".into();
    group.tabs[1].loaded = "https://example.org/report".into();
    group.add();
    h.call(
        "b",
        json!({"action":"mark_page","tab_id":"retained","mark":"deliverable"}),
    );
    let saved = Saved::load(&h.browser.profile, "b").unwrap();
    assert_eq!(saved.addresses, ["https://example.org/report", ""]);
    assert_eq!(saved.current, 1);
    h.browser.groups.clear();
    let ids = h.call("b", json!({"action":"tabs"}));
    let first = &ids["tabs"][0];
    assert_eq!(first["document_ready"], false);
    assert_eq!(first["shown"], false);
    let read = h.call("b", json!({"action":"read","tab_id":first["id"]}));
    assert_eq!(read["code"], "GUEST_NOT_READY");
    assert!(h.browser.groups["b"].tabs[0].view.is_none());
}

#[test]
fn input_is_scoped_to_the_chat_tab_and_current_document_without_switching() {
    let mut h = Harness::new();
    for (chat, id) in [("a", "first"), ("a", "selected"), ("b", "other")] {
        h.call(chat, json!({"action":"new_page","tab_id":id}));
    }
    h.browser.open = false;
    let pages = h.call("a", json!({"action":"tabs"}));
    let first = pages["tabs"][0]["document_epoch"].as_u64().unwrap();
    let other = pages["tabs"][1]["document_epoch"].as_u64().unwrap();
    assert_ne!(first, other);
    let mut input = json!({"action":"click","tab_id":"first","target":format!("b{first}-1"), "document_epoch":first});
    for action in ["click", "fill", "keys"] {
        input["action"] = action.into();
        assert_eq!(h.call("b", input.clone())["code"], "TAB_NOT_FOUND");
        for (name, value) in [
            ("tab_id", json!("selected")),
            ("tab_id", json!("")),
            ("run_id", Value::Null),
            ("document_epoch", json!(other)),
            ("document_epoch", json!(first.to_string())),
            ("target", json!("b123-bogus")),
        ] {
            let mut invalid = input.clone();
            invalid[name] = value;
            let receipt = h.call("a", invalid);
            assert_eq!(receipt["code"], "STALE_ELEMENT_REFERENCE");
            assert_eq!(receipt["phase"], "element");
        }
    }
    input["keys"] = "private invalid chord".into();
    let refused = h.call("a", input.clone());
    assert_eq!(refused["code"], "UNSUPPORTED_BROWSER_KEY");
    assert_eq!(refused["phase"], "keys");
    assert!(!refused.to_string().contains("private"));
    input["action"] = "fill".into();
    for value in [
        Value::Null,
        json!("private\0text"),
        json!("a".repeat(262145)),
    ] {
        input["text"] = value;
        assert_eq!(h.call("a", input.clone())["code"], "INVALID_BROWSER_INPUT");
    }
    let group = &h.browser.groups["a"];
    assert_eq!(group.tabs[group.current].meta.id, "selected");
    assert_eq!(group.bound, "selected");
    assert!(!h.browser.open);
    h.browser.disconnect();
    assert_ne!(h.browser.groups["a"].tabs[0].document.get(), first);
}

#[test]
fn registration_only_advertises_recovery_with_controls_and_a_status_probe_is_passive() {
    let mut h = Harness::new();
    assert!(
        h.browser
            .register(false)
            .get("selection_recovery")
            .is_none()
    );
    let command = h.browser.register(true);
    assert_eq!(command["selection_recovery"], true);
    h.browser.receive(&json!({"type":"browser:host:registered","request_id":command["request_id"],"available":true}));
    let response = h.call("a", json!({"action":"tabs","run_id":""}));
    assert_eq!(response["tabs"], json!([]));
    assert!(!h.browser.open && h.browser.groups["a"].tabs.is_empty());
    assert!(!h.browser.groups.contains_key("b"));
}

#[test]
fn page_controls_require_the_original_owner_tab_and_document() {
    let mut h = Harness::new();
    assert_eq!(
        h.browser.register(true)["page_actions"],
        json!(["back", "forward", "reload", "select", "wait"])
    );
    h.browser
        .receive(&json!({"type":"browser:host:registered","available":true}));
    let opened = h.call("a", json!({"action":"new_page","tab_id":"owned"}));
    let epoch = opened["target"]["document_epoch"].as_u64().unwrap();
    h.call("a", json!({"action":"new_page","tab_id":"current"}));
    h.browser.open = false;
    for action in ["wait", "back", "forward", "reload", "select"] {
        let mut cmd = json!({"action":action,"document_epoch":epoch,"tab_id":"owned","condition":"element","state":"visible",
            "timeout_ms":0,"selector":"#color","target":format!("b{epoch}-1"),"values":["red"]});
        assert_eq!(h.call("b", cmd.clone())["code"], "TAB_NOT_FOUND");
        for (key, value) in [
            ("document_epoch", json!(epoch + 1)),
            ("document_epoch", json!(0)),
            ("run_id", json!("")),
            ("tab_id", json!("current")),
            ("tab_id", json!("")),
        ] {
            let mut invalid = cmd.clone();
            invalid[key] = value;
            assert_eq!(h.call("a", invalid)["code"], "STALE_ELEMENT_REFERENCE");
        }
        cmd["target_id"] = "current".into();
        assert_eq!(h.call("a", cmd)["code"], "TAB_NOT_FOUND");
    }
    let group = &h.browser.groups["a"];
    assert_eq!(group.tabs[group.current].meta.id, "current");
    assert_eq!(group.bound, "current");
    assert!(!h.browser.open);
}

#[test]
fn page_driven_blank_clears_address_title_and_saved_record_without_losing_tabs() {
    let mut h = Harness::new();
    let mut group = Group::new(&h.browser.profile, "a");
    group.add();
    group.tabs[0].record_commit("https://stable.invalid/".into(), false);
    group.add();
    let tab = &mut group.tabs[1];
    let id = tab.meta.id.clone();
    tab.record_commit("https://previous.invalid/".into(), false);
    *tab.title.borrow_mut() = "Previous".into();
    Saved::write(&h.browser.profile, "a", 1, &group.tabs).unwrap();
    let tab = &mut group.tabs[1];
    group.dirty = tab.record_commit("about:blank".into(), true);
    assert!(group.dirty);
    assert!(tab.address.is_empty());
    assert!(tab.loaded.is_empty());
    assert!(tab.title.borrow().is_empty());
    tab.address = "draft".into();
    assert!(!tab.record_commit("about:blank".into(), false));
    assert_eq!(tab.address, "draft");
    h.browser.groups.insert("a".into(), group);
    let rows = h.call("a", json!({"action":"tabs"}));
    assert_eq!(rows["tabs"][1]["id"], id);
    assert_eq!(rows["tabs"][1]["url"], "about:blank");
    assert_eq!(rows["tabs"][1]["title"], "");
    let saved = Saved::load(&h.browser.profile, "a").unwrap();
    assert_eq!(saved.current, 1);
    assert_eq!(saved.addresses, ["https://stable.invalid/", ""]);
}

#[test]
fn failed_or_superseded_navigation_never_reports_the_old_page_as_success() {
    let mut h = Harness::new();
    h.call("a", json!({"action":"new_page","tab_id":"one"}));
    let group = h.browser.groups.get_mut("a").unwrap();
    let mut job = Job {
        envelope: Envelope {
            id: "open".into(),
            owner: "a".into(),
            body: json!({"action":"navigate"}),
            received: Instant::now(),
        },
        tab: "one".into(),
        page: None,
        capture: None,
        movement: None,
        navigated: true,
        navigation_serial: Some(42),
    };
    assert_eq!(
        job.poll(group, &h.ctx).unwrap()["code"],
        "NAVIGATION_UNCONFIRMED"
    );
    let tab = &group.tabs[0];
    job.navigation_serial = Some(tab.tracker.borrow().serial());
    super::super::navigation::Observer::new(tab).invalidate();
    assert_eq!(
        job.poll(group, &h.ctx).unwrap()["code"],
        "NAVIGATION_UNCONFIRMED"
    );
    assert_eq!(group.tabs.len(), 1);
}
