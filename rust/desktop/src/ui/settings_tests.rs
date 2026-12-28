use super::*;
use std::collections::HashMap;

fn reply(cmd: &Value) -> Value {
    json!({"type":"desktop:status", "ok":true, "request_id":cmd["request_id"],"platform":"darwin",
        "can_request_permissions":true, "driver":{"available":true,"state":"stopped","version":"0.57.0"},
        "permissions":{"accessibility":true,"screen_recording":null}})
}

fn frame(
    ctx: &Context,
    c: &mut Control,
    hit: Option<Pos2>,
    width: f32,
) -> (HashMap<String, Pos2>, Option<Value>) {
    render(ctx, hit, width, |ui| {
        controls(ui, c, &mut sidebar::Manager::default(), true)
    })
}

pub(super) fn render(
    ctx: &Context,
    hit: Option<Pos2>,
    width: f32,
    mut draw: impl FnMut(&mut Ui) -> Option<Value>,
) -> (HashMap<String, Pos2>, Option<Value>) {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 620.))),
        ..RawInput::default()
    };
    if let Some(pos) = hit {
        input.events.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            input.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
    }
    let mut cmd = None;
    let mut out = ctx.run_ui(input, |ui| {
        if let Some(value) = draw(ui) {
            assert!(cmd.replace(value).is_none());
        }
    });
    out.textures_delta.clear();
    let mut labels = HashMap::new();
    for shape in out.shapes {
        if let Shape::Text(text) = shape.shape {
            // An empty TextEdit also emits a glyph-free shape beside its visible hint.
            if text.galley.text().is_empty() {
                continue;
            }
            let center = text.visual_bounding_rect().center();
            assert!(
                center.x >= 0. && center.x < width,
                "{:?} at {center:?}",
                text.galley.text()
            );
            assert!(shape.clip_rect.contains(center));
            labels.insert(text.galley.text().to_string(), center);
        }
    }
    (labels, cmd)
}

#[test]
fn queued_recipe_review_shows_only_the_exact_job_and_waits_for_confirmation() {
    for width in [280., 580.] {
        let ctx = Context::default();
        crate::ui::desktop_style(&ctx);
        let mut panel = crate::recipes::tests::queued::sample(Instant::now());
        let mut draw = |hit| {
            render(&ctx, hit, width, |ui| {
                recipes::draw(ui, &mut panel, &mut sidebar::Manager::default())
            })
        };
        for label in ["Back", "Cancel queued launch"] {
            let (list, cmd) = draw(None);
            assert!(cmd.is_none());
            assert!(!list.contains_key("Cancel launch…") && !list.contains_key("New recipe…"));
            assert!(draw(Some(list["Review cancellation…"])).1.is_none());
            let (review, cmd) = draw(None);
            assert!(cmd.is_none());
            for key in ["Studio", "Remote recipe · llamacpp", "recipe-1", "job-1"] {
                assert!(review.contains_key(key), "{key}");
            }
            assert!(review.keys().any(|line| line.contains("automatic startup")));
            assert!(review.keys().all(|line| !line.contains("private")
                && !line.contains("aaaaaaaa")
                && !line.contains("Indigo.gguf")));
            let action = draw(Some(review[label])).1;
            if label == "Back" {
                assert!(action.is_none());
            } else {
                let cmd = action.unwrap();
                assert_eq!(cmd["type"], "inference:recipe:cancel-queued");
                assert_eq!(cmd["job_id"], "job-1");
                assert!(draw(None).1.is_none());
            }
        }
    }
}

#[test]
fn engine_distinguishes_unconfirmed_changes_on_refresh_and_completion() {
    use crate::engine::tests::{load, page};
    let now = Instant::now();
    let uncertain =
        "The previous engine change is unconfirmed. Check the installation before trying again.";
    let failed = "The last installation failed. Check the local logs for details.";
    for width in [280., 580.] {
        let ctx = Context::default();
        let draw = |panel: &mut crate::engine::Panel| {
            render(&ctx, None, width, |ui| {
                engine::draw(ui, panel, &mut sidebar::Manager::default(), now).1
            })
        };
        let mut job = json!({"type":"inference:install:job","runtime_id":"llamacpp",
            "target_id":"managed-binary:llamacpp","id":"local-test","status":"error"});
        for marker in [
            None,
            Some(json!(false)),
            Some(json!("true")),
            Some(json!(true)),
        ] {
            if let Some(value) = marker {
                job["outcome_unconfirmed"] = value;
            }
            let mut status = page();
            status["install_jobs"] = json!([job]);
            let (labels, command) = draw(&mut load(status, now));
            assert!(command.is_none() && labels.contains_key("Install engine…"));
            assert_eq!(
                labels.contains_key(uncertain),
                job["outcome_unconfirmed"] == true
            );
            assert_eq!(
                labels.contains_key(failed),
                job["outcome_unconfirmed"] != true
            );
        }
        let mut status = page();
        job["status"] = "running".into();
        status["install_jobs"] = json!([job]);
        let mut panel = load(status, now);
        assert!(!draw(&mut panel).0.contains_key(uncertain));
        job["status"] = "error".into();
        panel.receive(&job, now);
        let (labels, command) = draw(&mut panel);
        assert!(labels.contains_key(uncertain) && !labels.contains_key(failed));
        assert_eq!(command.unwrap()["type"], "inference:platform:get");
        assert!(draw(&mut panel).1.is_none());
    }
}

#[test]
fn engine_consent_and_cancellation_require_distinct_clicks_and_requests() {
    for width in [280., 580.] {
        let ctx = Context::default();
        let now = Instant::now();
        let mut data = crate::engine::tests::page();
        data["local_runtime"]["engine_ready"] = true.into();
        let mut p = crate::engine::tests::load(data, now);
        let draw = |p: &mut crate::engine::Panel, hit| {
            render(&ctx, hit, width, |ui| {
                engine::draw(ui, p, &mut sidebar::Manager::default(), now).1
            })
        };
        for back in [true, false] {
            let (labels, cmd) = draw(&mut p, None);
            assert!(cmd.is_none());
            assert!(draw(&mut p, Some(labels["Install engine…"])).1.is_none());
            let (labels, cmd) = draw(&mut p, None);
            assert!(cmd.is_none());
            assert!(labels.keys().any(|s| s.contains("from GitHub")));
            assert!(labels.keys().any(|s| s.contains("will restart")));
            let cmd = draw(
                &mut p,
                Some(labels[if back { "Back" } else { "Install and activate" }]),
            )
            .1;
            if back {
                assert!(cmd.is_none() && p.review().is_none());
                continue;
            }
            let cmd = cmd.unwrap();
            assert_eq!(cmd["type"], "inference:install");
            assert_eq!(cmd["backend"], "metal");
            p.receive(&json!({"type":"inference:install:job","runtime_id":"llamacpp","target_id":"managed-binary:llamacpp",
                "request_id":cmd["request_id"],"tag":"b10679","backend":"metal","operation":"install","status":"running","id":"local-test"}),now);
            let (labels, none) = draw(&mut p, None);
            assert!(none.is_none());
            let cancel = draw(&mut p, Some(labels["Cancel installation"])).1.unwrap();
            assert_eq!(cancel["id"], "local-test");
            assert_ne!(cancel["request_id"], cmd["request_id"]);
            assert!(draw(&mut p, None).1.is_none());
        }
    }
}

#[test]
fn only_explicit_on_screen_confirmation_can_request_permissions() {
    for width in [280., 456.] {
        let ctx = Context::default();
        let mut c = Control::default();
        let (_, cmd) = frame(&ctx, &mut c, None, width);
        let read = cmd.unwrap();
        assert_eq!(read["type"], "desktop:status");
        assert!(read.get("user_initiated").is_none());
        c.receive(&reply(&read), Instant::now());
        assert!(c.query(Instant::now(), true).is_none());
        for cancel in [true, false] {
            let (labels, cmd) = frame(&ctx, &mut c, None, width);
            assert!(cmd.is_none());
            assert!(labels.contains_key("Allowed") && labels.contains_key("Unknown"));
            assert!(
                frame(&ctx, &mut c, Some(labels["Request permissions…"]), width)
                    .1
                    .is_none()
            );
            let (labels, cmd) = frame(&ctx, &mut c, None, width);
            assert!(cmd.is_none());
            let button = if cancel { "Cancel" } else { "Continue" };
            let (_, cmd) = frame(&ctx, &mut c, Some(labels[button]), width);
            if cancel {
                assert!(cmd.is_none());
                assert!(!c.confirm);
            } else {
                let request = cmd.unwrap();
                assert_eq!(request["type"], "desktop:permissions:request");
                assert_eq!(request["user_initiated"], true);
                assert_ne!(request["request_id"], read["request_id"]);
                assert!(!c.confirm);
                assert!(c.query(Instant::now(), true).is_none());
                assert!(frame(&ctx, &mut c, None, width).1.is_none());
            }
        }
    }
}

#[test]
fn refreshes_only_while_waiting_and_ignores_out_of_order_replies() {
    let start = Instant::now();
    let mut c = Control::default();
    let mut stale = reply(&c.tick(start).unwrap());
    stale["driver"]["state"] = "waiting_permissions".into();
    c.receive(&stale, start);
    assert!(!c.can_ask());
    assert!(c.tick(start).is_none());
    let later = start + Duration::from_secs(2);
    let read = c.tick(later).unwrap();
    assert_eq!(read["type"], "desktop:status");
    assert!(read.get("user_initiated").is_none());
    c.receive(&stale, later);
    assert!(c.matches(&read));
    let mut result = reply(&read);
    result["permissions"]["screen_recording"] = true.into();
    c.receive(&result, later);
    c.receive(&stale, later);
    assert_eq!(c.report.as_ref().unwrap().recording, Some(true));
    assert!(c.tick(start + Duration::from_secs(45)).is_none());
}

#[test]
fn disconnect_and_close_clear_confirmation_and_never_replay() {
    let now = Instant::now();
    let mut settings = Settings {
        open: true,
        control: Some(Control::default()),
        ..Default::default()
    };
    let c = settings.control.as_mut().unwrap();
    let read = c.tick(now).unwrap();
    c.receive(&reply(&read), now);
    c.confirm = true;
    let asked = c.query(now, true).unwrap();
    settings.disconnect();
    assert!(settings.receive(&reply(&asked)));
    let c = settings.control.as_mut().unwrap();
    assert!(!c.confirm);
    assert!(c.report.is_none());
    let read = c.tick(now).unwrap();
    assert_eq!(read["type"], "desktop:status");
    assert!(!settings.failed(&asked));
    assert!(settings.failed(&read));
    let c = settings.control.as_mut().unwrap();
    assert!(c.error.is_some());
    assert!(c.tick(now + Duration::from_secs(25)).is_none());
    let read = c.query(now, false).unwrap();
    settings.toggle();
    settings.receive(&reply(&read));
    assert!(settings.control.is_none());
}

#[test]
fn an_unacknowledged_request_needs_manual_status_refresh() {
    let now = Instant::now();
    let mut c = Control::default();
    let read = c.tick(now).unwrap();
    c.receive(&reply(&read), now);
    c.confirm = true;
    let asked = c.query(now, true).unwrap();
    let later = now + Duration::from_secs(12);
    assert!(c.tick(later).is_none());
    assert!(c.error.is_some());
    c.receive(&reply(&asked), later);
    assert!(!c.can_ask());
    assert!(c.tick(later + Duration::from_secs(40)).is_none());
    let read = c.query(later, false).unwrap();
    assert_eq!(read["type"], "desktop:status");
    assert_ne!(read["request_id"], asked["request_id"]);
}

#[test]
fn unsupported_platforms_and_invalid_results_never_offer_a_permission_request() {
    let now = Instant::now();
    for variant in [
        "linux",
        "win32",
        "unavailable",
        "owner",
        "rejected",
        "broken",
    ] {
        let mut c = Control::default();
        let mut response = reply(&c.tick(now).unwrap());
        match variant {
            "linux" | "win32" => response["platform"] = variant.into(),
            "unavailable" => response["driver"] = json!({"state":"unavailable","available":false}),
            "owner" => response["can_request_permissions"] = false.into(),
            "rejected" => response["ok"] = false.into(),
            _ => response["driver"]["available"] = false.into(),
        };
        response["driver"]["error"] = "sensitive host output".into();
        response["driver"]["version"] = "private text".into();
        c.receive(&response, now);
        let (labels, cmd) = frame(&Context::default(), &mut c, None, 300.);
        assert!(!labels.contains_key("Request permissions…"));
        assert!(
            !labels
                .keys()
                .any(|s| s.contains("private") || s.contains("sensitive"))
        );
        assert!(cmd.is_none());
        c.confirm = true;
        assert!(c.query(now, true).is_none());
    }
}

#[test]
fn grouped_sections_are_unique_and_respect_host_and_chat_scope() {
    let mut deck = Deck::default();
    let ctx = Context::default();
    let draw = |hit, deck: &Deck| {
        let mut next = None;
        let (labels, _) = render(&ctx, hit, 761., |ui| {
            let (content, page) = navigation::sections(
                ui,
                Page::General,
                true,
                deck,
                &mut sidebar::Manager::default(),
            );
            assert!(content.width() > 500. && content.left() >= 170.);
            next = page;
            None
        });
        (labels, next)
    };
    let (labels, _) = draw(None, &deck);
    assert!(labels.contains_key("General") && labels.contains_key("Desktop control"));
    assert!(draw(Some(labels["Accounts"]), &deck).1.is_none());
    deck.online(1);
    for (title, page) in [
        ("Get started", Page::Guide),
        ("Accounts", Page::Accounts),
        ("Local models", Page::Local),
        ("Recipes", Page::Recipes),
        ("Messaging", Page::Messaging),
        ("Desktop control", Page::Control),
    ] {
        assert_eq!(draw(Some(labels[title]), &deck).1, Some(page));
    }
    assert!(
        !Page::Mcp.enabled(&deck) && !Page::Voice.enabled(&deck) && !Page::Peers.enabled(&deck)
    );
    deck.active = "a".into();
    deck.ingest(json!({"type":"chat:session","session":{"id":"a","messages":[]}}));
    assert!(Page::Mcp.enabled(&deck) && Page::Voice.enabled(&deck) && Page::Peers.enabled(&deck));
    let (labels, _) = draw(None, &deck);
    assert_eq!(draw(Some(labels["Peers"]), &deck).1, Some(Page::Peers));
}

#[test]
fn narrow_windows_keep_the_current_section_and_use_the_full_body_width() {
    let ctx = Context::default();
    for width in [302., 424., 640.] {
        let (labels, _) = render(&ctx, None, width, |ui| {
            let (content, next) = navigation::sections(
                ui,
                Page::Guide,
                true,
                &Deck::default(),
                &mut sidebar::Manager::default(),
            );
            assert!(content.width() >= width - 20. && content.top() > 24.);
            assert!(next.is_none());
            None
        });
        assert!(labels.contains_key("Get started"));
        assert!(!labels.contains_key("General"));
    }
}

#[test]
fn peers_requires_a_separate_click_to_save_the_reviewed_preference() {
    for width in [280., 550.] {
        let ctx = Context::default();
        let (deck, mut panel) = crate::peers::tests::connected(Instant::now());
        let mut draw = |hit| {
            render(&ctx, hit, width, |ui| {
                peers::draw(
                    ui,
                    &mut panel,
                    &deck,
                    &mut sidebar::Manager::default(),
                    &mut None,
                )
            })
        };
        for cancel in [true, false] {
            let (labels, command) = draw(None);
            assert!(command.is_none() && !labels.contains_key("Save inbox only"));
            assert!(draw(Some(labels["Review inbox only…"])).1.is_none());
            let (labels, command) = draw(None);
            assert!(command.is_none() && labels.contains_key("grok:demo"));
            assert!(labels.keys().all(|s| !s.contains(&"d".repeat(64))));
            let maybe = draw(Some(
                labels[if cancel { "Cancel" } else { "Save inbox only" }],
            ))
            .1;
            if cancel {
                assert!(maybe.is_none());
            } else {
                assert_eq!(maybe.unwrap()["type"], "peers:grok:delivery");
                assert!(draw(None).1.is_none());
            }
        }
    }
}

#[test]
#[cfg(all(unix, not(feature = "bundled")))]
fn grok_tool_request_needs_a_choice_and_a_distinct_confirmation() {
    use crate::peers::tests::permission_tests::source::{offer, receipt};
    let tool = crate::peers::tests::permission_tests::TOOL;
    for width in [280., 550.] {
        for (choice, confirm, id) in [
            ("Reject once", "Send rejection", "reject:2"),
            ("Allow once", "Send approval", "allow.1"),
        ] {
            for cancel in [true, false] {
                let ctx = Context::default();
                let (deck, mut panel) = offer(Instant::now());
                let draw = |hit, panel: &mut crate::peers::Panel| {
                    render(&ctx, hit, width, |ui| {
                        peers::draw(
                            ui,
                            panel,
                            &deck,
                            &mut sidebar::Manager::default(),
                            &mut None,
                        )
                    })
                };
                let (labels, cmd) = draw(None, &mut panel);
                assert!(
                    cmd.is_none() && !labels.contains_key(tool) && !labels.contains_key(choice)
                );
                assert!(
                    draw(Some(labels["Review permission…"]), &mut panel)
                        .1
                        .is_none()
                );
                let (labels, cmd) = draw(None, &mut panel);
                assert!(cmd.is_none() && !labels.contains_key(confirm));
                assert!(labels.contains_key(tool) && labels.contains_key("demo"));
                assert!(draw(Some(labels[choice]), &mut panel).1.is_none());
                let (labels, cmd) = draw(None, &mut panel);
                assert!(cmd.is_none() && labels.contains_key(tool) && labels.contains_key(id));
                assert!(!labels.contains_key(choice) && labels.contains_key(confirm));
                assert!(
                    labels
                        .keys()
                        .all(|s| !s.contains(&"c".repeat(48)) && !s.contains(&"f".repeat(48)))
                );
                let hit = labels[if cancel { "Cancel" } else { confirm }];
                let cmd = draw(Some(hit), &mut panel).1;
                if cancel {
                    assert!(cmd.is_none());
                } else {
                    let cmd = cmd.unwrap();
                    assert_eq!(cmd["type"], "peers:grok:permission");
                    assert_eq!(cmd["option_id"], id);
                    assert!(
                        panel
                            .receive(&deck, &receipt(&cmd), Instant::now())
                            .is_none()
                    );
                }
                let (labels, cmd) = draw(None, &mut panel);
                assert!(
                    cmd.is_none() && !labels.contains_key(tool) && labels.contains_key("Refresh")
                );
                assert!(
                    !labels.contains_key(confirm) && !labels.contains_key("Review permission…")
                );
            }
        }
    }
}

#[test]
#[cfg(all(unix, not(feature = "bundled")))]
fn grok_access_is_separate_from_bridge_delivery_and_requires_a_fresh_decision() {
    use crate::peers::tests::controller_tests::source::{offer, receipt, review};
    for width in [280., 550.] {
        for attached in [true, false] {
            for cancel in [true, false] {
                let ctx = Context::default();
                let (deck, mut panel) = offer(Instant::now(), attached);
                let draw = |hit, panel: &mut crate::peers::Panel| {
                    render(&ctx, hit, width, |ui| {
                        peers::draw(
                            ui,
                            panel,
                            &deck,
                            &mut sidebar::Manager::default(),
                            &mut None,
                        )
                    })
                };
                let (labels, cmd) = draw(None, &mut panel);
                assert!(cmd.is_none());
                let (button, decision) = if attached {
                    ("Disconnect…", "Disconnect this chat")
                } else {
                    ("Connect…", "Connect this chat")
                };
                assert!(!labels.contains_key(decision));
                let read = draw(Some(labels[button]), &mut panel).1;
                if attached {
                    assert!(read.is_none());
                } else {
                    let query = read.unwrap();
                    assert_eq!(query["type"], "peers:grok:connect");
                    assert!(query["review"] == true && query.get("confirmed").is_none());
                    assert!(
                        panel
                            .receive(&deck, &review(&query), Instant::now())
                            .is_none()
                    );
                }
                let (labels, cmd) = draw(None, &mut panel);
                assert!(
                    cmd.is_none()
                        && labels.contains_key("demo")
                        && labels.contains_key(&"a".repeat(32))
                );
                assert_eq!(labels.contains_key("8411"), !attached);
                assert_eq!(labels.contains_key("Executable SHA-256"), !attached);
                assert!(
                    labels
                        .keys()
                        .all(|s| !s.contains(&"e".repeat(48)) && !s.contains(&"b".repeat(48)))
                );
                let hit = labels[if cancel { "Cancel" } else { decision }];
                let cmd = draw(Some(hit), &mut panel).1;
                assert!(panel.controller.is_none());
                if cancel {
                    assert!(cmd.is_none());
                    continue;
                }
                let cmd = cmd.unwrap();
                assert_eq!(cmd[if attached { "disconnect" } else { "confirmed" }], true);
                assert!(
                    panel
                        .receive(&deck, &receipt(&cmd, !attached), Instant::now())
                        .is_none()
                );
                let (labels, none) = draw(None, &mut panel);
                assert!(
                    none.is_none()
                        && !labels.contains_key("Connect…")
                        && !labels.contains_key("Disconnect…")
                );
                assert_eq!(
                    draw(Some(labels["Refresh"]), &mut panel).1.unwrap()["type"],
                    "peers:grok:status"
                );
            }
        }
    }
}

#[test]
#[cfg(not(feature = "bundled"))]
fn grok_new_and_resume_show_bound_metadata_before_the_terminal_starts() {
    use crate::peers::tests::launch_tests::source::{offer, preview, receipt};
    for width in [280., 550.] {
        for resume in [true, false] {
            for cancel in [true, false] {
                let ctx = Context::default();
                let (deck, mut panel) = offer(Instant::now(), resume);
                let draw = |hit, panel: &mut crate::peers::Panel| {
                    render(&ctx, hit, width, |ui| {
                        peers::draw(
                            ui,
                            panel,
                            &deck,
                            &mut sidebar::Manager::default(),
                            &mut None,
                        )
                    })
                };
                let (labels, cmd) = draw(None, &mut panel);
                assert!(cmd.is_none());
                let button = if resume {
                    "Resume…"
                } else {
                    "New session…"
                };
                let confirm = if resume {
                    "Resume in Terminal"
                } else {
                    "Start in Terminal"
                };
                assert!(!labels.contains_key(confirm));
                let read = draw(Some(labels[button]), &mut panel).1.unwrap();
                assert!(read["review"] == true && read.get("confirmed").is_none());
                let source = preview(&read, resume);
                assert!(panel.receive(&deck, &source, Instant::now()).is_none());
                let (labels, cmd) = draw(None, &mut panel);
                assert!(cmd.is_none());
                for key in [
                    "profile_id",
                    "executable",
                    "executable_sha256",
                    "home",
                    "cwd",
                ] {
                    let value = source["result"]["review"][key].as_str().unwrap();
                    assert!(labels.contains_key(value), "missing {key} at {width}");
                }
                assert_eq!(labels.contains_key("Changes · 東京"), resume);
                assert_eq!(labels.contains_key("a_1-2:3.4"), resume);
                assert!(labels.keys().any(|s| s.contains("local files")
                    && s.contains("account")
                    && s.contains("permission")));
                assert!(labels.keys().all(|s| !s.contains(&"e".repeat(48))));
                let hit = labels[if cancel { "Cancel" } else { confirm }];
                let cmd = draw(Some(hit), &mut panel).1;
                assert!(panel.launch.is_none());
                if cancel {
                    assert!(cmd.is_none());
                    continue;
                }
                let cmd = cmd.unwrap();
                assert_eq!(cmd["confirmed"], true);
                assert!(draw(None, &mut panel).1.is_none());
                let ack = receipt(&cmd, resume);
                assert!(panel.receive(&deck, &ack, Instant::now()).is_none());
                let (labels, none) = draw(None, &mut panel);
                assert!(none.is_none() && !labels.contains_key(confirm));
                for key in ["session_id", "terminal_id", "binding_id"] {
                    assert!(labels.contains_key(ack["result"][key].as_str().unwrap()));
                }
                assert_eq!(
                    draw(Some(labels["Back to bridge"]), &mut panel).1.unwrap()["type"],
                    "peers:grok:status"
                );
            }
        }
    }
}

#[test]
#[cfg(not(feature = "bundled"))]
fn grok_session_pages_need_separate_clicks_and_never_display_private_handles() {
    use crate::peers::tests::sessions_tests::source::{offer, page, preview};
    for width in [280., 550.] {
        for cancel in [true, false] {
            let ctx = Context::default();
            let (deck, mut panel) = offer(Instant::now());
            let draw = |hit, panel: &mut crate::peers::Panel| {
                render(&ctx, hit, width, |ui| {
                    peers::draw(
                        ui,
                        panel,
                        &deck,
                        &mut sidebar::Manager::default(),
                        &mut None,
                    )
                })
            };
            let (labels, cmd) = draw(None, &mut panel);
            assert!(cmd.is_none() && !labels.contains_key("List sessions"));
            let read = draw(Some(labels["Saved sessions…"]), &mut panel).1.unwrap();
            assert!(read["review"] == true && read.get("confirmed").is_none());
            let source = preview(&read, "d");
            assert!(panel.receive(&deck, &source, Instant::now()).is_none());
            let (labels, cmd) = draw(None, &mut panel);
            assert!(cmd.is_none());
            for key in [
                "profile_id",
                "executable",
                "executable_sha256",
                "home",
                "cwd",
            ] {
                let value = source["result"]["review"][key].as_str().unwrap();
                assert!(labels.contains_key(value), "missing {key} at {width}");
            }
            assert!(
                labels
                    .keys()
                    .any(|s| s.contains("temporary Grok helper") && s.contains("account"))
            );
            assert!(labels.keys().all(|s| !s.contains(&"d".repeat(48))));
            let hit = labels[if cancel { "Cancel" } else { "List sessions" }];
            let confirmed = draw(Some(hit), &mut panel).1;
            if cancel {
                assert!(confirmed.is_none() && panel.sessions.is_none());
                continue;
            }
            let confirmed = confirmed.unwrap();
            assert_eq!(confirmed["confirmed"], true);
            assert!(draw(None, &mut panel).1.is_none());
            assert!(
                panel
                    .receive(&deck, &page(&confirmed), Instant::now())
                    .is_none()
            );
            let (labels, cmd) = draw(None, &mut panel);
            assert!(cmd.is_none());
            for field in ["Changes · 東京", "a_1-2:3.4", "/Demo/Tree", "no-title"] {
                assert!(labels.contains_key(field));
            }
            assert!(labels.keys().all(|s| !s.contains(&"c".repeat(48))));
            let next = draw(Some(labels["Review next page…"]), &mut panel)
                .1
                .unwrap();
            assert!(next["review"] == true && next.get("confirmed").is_none());
            assert_eq!(next["cursor"], "c".repeat(48));
            assert!(draw(None, &mut panel).1.is_none());
        }
    }
}

#[test]
#[cfg(not(feature = "bundled"))]
fn grok_setup_shows_the_exact_change_before_a_separate_decision() {
    use crate::peers::tests::setup_tests::source::{offer, preview};
    for width in [280., 550.] {
        for (verb, previous, button) in [
            ("install", String::new(), "Install adapter"),
            ("repair", "a".repeat(32), "Repair adapter"),
            ("switch", "b".repeat(32), "Switch profile"),
        ] {
            for cancel in [true, false] {
                let ctx = Context::default();
                let now = Instant::now();
                let (deck, mut panel) = offer(now);
                let draw = |hit, panel: &mut crate::peers::Panel| {
                    render(&ctx, hit, width, |ui| {
                        peers::draw(
                            ui,
                            panel,
                            &deck,
                            &mut sidebar::Manager::default(),
                            &mut None,
                        )
                    })
                };
                let (labels, cmd) = draw(None, &mut panel);
                assert!(cmd.is_none() && !labels.contains_key(button));
                let read = draw(Some(labels["Review setup…"]), &mut panel).1.unwrap();
                assert!(read["review"] == true && read.get("confirmed").is_none());
                let reply = preview(&read, verb, &previous);
                assert!(panel.receive(&deck, &reply, Instant::now()).is_none());
                let (labels, cmd) = draw(None, &mut panel);
                assert!(cmd.is_none());
                for key in [
                    "executable",
                    "executable_sha256",
                    "adapter_path",
                    "bridge_executable",
                    "discovery_dir",
                    "profile_id",
                ] {
                    let value = reply["result"]["review"][key].as_str().unwrap();
                    assert!(labels.contains_key(value), "missing {key} at {width}");
                }
                assert_eq!(labels.contains_key(&"b".repeat(32)), verb == "switch");
                assert!(labels.keys().all(|text| !text.contains(&"d".repeat(48))));
                let choice = draw(
                    Some(labels[if cancel { "Cancel" } else { button }]),
                    &mut panel,
                )
                .1;
                assert!(panel.setup_review().is_none());
                if cancel {
                    assert!(choice.is_none());
                } else {
                    assert_eq!(choice.unwrap()["confirmed"], true);
                }
                assert!(draw(None, &mut panel).1.is_none());
            }
        }
    }
}

#[test]
fn existing_server_controls_review_the_exact_destination_at_both_widths() {
    for width in [280., 530.] {
        for attached in [false, true] {
            let (deck, mut p) = crate::local_server::tests::offer(Instant::now(), attached);
            let ctx = Context::default();
            let mut draw = |hit| {
                render(&ctx, hit, width, |ui| {
                    server::draw(ui, &mut p, &deck, &mut sidebar::Manager::default())
                })
            };
            let (begin, read) = draw(None);
            assert!(read.is_none());
            let (start, confirm, kind) = if attached {
                ("Review disconnect…", "Disconnect chat", "disconnect")
            } else {
                ("Review connection…", "Connect for this chat", "connect")
            };
            assert!(!begin.contains_key(confirm));
            assert!(draw(Some(begin[start])).1.is_none());
            let (review, none) = draw(None);
            assert!(none.is_none());
            for key in [
                "Cancel",
                "http://127.0.0.1:6747/v1",
                "lab/example:8b",
                confirm,
            ] {
                assert!(review.contains_key(key), "{key}");
            }
            assert!(review.keys().all(|k| !k.contains(&"b".repeat(48))));
            let sent = draw(Some(review[confirm])).1.unwrap();
            assert_eq!(sent["type"], format!("inference:attachment:{kind}"));
            assert!(draw(Some(review[confirm])).1.is_none());
        }
    }
}

#[test]
fn existing_server_hints_only_offer_a_manual_settings_refresh() {
    for width in [280., 530.] {
        for (reason, text) in [
            ("endpoint_invalid", "http://127.0.0.1:PORT"),
            ("private.invalid", "No supported server"),
        ] {
            let now = Instant::now();
            let (deck, mut panel) = crate::local_server::tests::offer(now, false);
            let read = panel
                .act(&deck, crate::local_server::Action::Refresh, now)
                .unwrap();
            let reply = json!({"type":"inference:attachment","operation":"get","request_id":read["request_id"],
                "chat_id":"a","ok":true,"available":false,"attached":false,"route":null,"unavailable_reason":reason});
            assert!(!panel.receive(&deck, &reply, now));
            let ctx = Context::default();
            let mut draw = |hit| {
                render(&ctx, hit, width, |ui| {
                    server::draw(ui, &mut panel, &deck, &mut sidebar::Manager::default())
                })
            };
            let (labels, request) = draw(None);
            assert!(request.is_none());
            assert!(labels.keys().any(|label| label.contains(text)));
            assert!(labels.keys().all(|label| !label.contains(reason)));
            assert!(!labels.contains_key("Review connection…"));
            let next = draw(Some(labels["Refresh server settings"])).1.unwrap();
            assert_eq!(next["type"], "inference:attachment:get");
            assert_ne!(next["request_id"], read["request_id"]);
            assert!(draw(None).1.is_none());
        }
    }
}

#[test]
fn owner_settings_are_unavailable_while_the_chat_is_detached() {
    let (deck, _) = crate::local_server::tests::offer(Instant::now(), false);
    let ctx = Context::default();
    for owned in [false, true] {
        let draw = |hit| {
            let mut clicked = None;
            let (labels, _) = render(&ctx, hit, 780., |ui| {
                clicked = navigation::sections(
                    ui,
                    Page::General,
                    owned,
                    &deck,
                    &mut sidebar::Manager::default(),
                )
                .1;
                None
            });
            (labels, clicked)
        };
        let (labels, _) = draw(None);
        for (name, page) in [
            ("Existing server", Page::Server),
            ("Peers", Page::Peers),
            ("Messaging", Page::Messaging),
            ("Local models", Page::Local),
        ] {
            assert_eq!(draw(Some(labels[name])).1, owned.then_some(page));
        }
    }
}

#[test]
fn messaging_review_shows_the_exact_pair_and_hides_private_settings() {
    for width in [280., 550.] {
        for (tab, open, confirm, id, kind) in [
            (
                "Pending (1)",
                "Approve…",
                "Approve pairing",
                "0042",
                "approve",
            ),
            ("Pending (1)", "Deny…", "Deny request", "0042", "deny"),
            ("Paired (1)", "Revoke…", "Revoke pairing", "7", "revoke"),
        ] {
            let ctx = Context::default();
            let mut panel = crate::messaging::tests::fixture(Instant::now());
            let mut draw = |hit| {
                render(&ctx, hit, width, |ui| {
                    messaging::draw(ui, &mut panel, 1, &mut sidebar::Manager::default())
                })
            };
            let (labels, cmd) = draw(None);
            assert!(cmd.is_none() && !labels.contains_key(confirm));
            assert!(draw(Some(labels[tab])).1.is_none());
            for cancel in [true, false] {
                let labels = draw(None).0;
                assert!(draw(Some(labels[open])).1.is_none());
                let (review, cmd) = draw(None);
                assert!(
                    cmd.is_none()
                        && review.contains_key(id)
                        && review.contains_key("telegram")
                        && review.contains_key("room")
                );
                assert_eq!(review.contains_key("fixture-1"), kind != "revoke");
                assert!(
                    review
                        .keys()
                        .all(|s| !s.contains("private") && !s.contains(&"a".repeat(64)))
                );
                let result = draw(Some(review[if cancel { "Cancel" } else { confirm }])).1;
                if cancel {
                    assert!(result.is_none());
                } else {
                    let cmd = result.unwrap();
                    assert_eq!(cmd["type"], format!("messaging:pairing:{kind}"));
                    assert_eq!(cmd["user_id"], id);
                    assert!(draw(None).1.is_none());
                }
            }
        }
    }
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn menu_shortcuts_open_once_and_leave_an_existing_review_intact() {
    let mut panel = Settings::default();
    panel.menu_open(false);
    assert!(panel.open && !panel.live_logs);
    panel.menu_open(true);
    panel.menu_open(true);
    assert!(panel.open && panel.live_logs);
    panel.menu_open(false);
    assert!(panel.open && !panel.live_logs);

    panel.control = Some(Control {
        confirm: true,
        ..Control::default()
    });
    for logs in [true, false] {
        panel.menu_open(logs);
        assert!(panel.open && !panel.live_logs);
        assert_eq!(panel.page(), Page::Control);
        assert!(panel.control.as_ref().unwrap().confirm);
    }
}

#[test]
fn peer_directory_only_opens_a_live_known_local_chat_and_never_sends_a_message() {
    for id in [
        "b",
        "a",
        "childchat_x",
        "worker:x",
        "archived",
        "absent",
        "external",
        "stale",
    ] {
        let ctx = Context::default();
        let now = Instant::now();
        let (mut deck, mut panel) = crate::peers::tests::connected(now);
        if id != "absent" {
            deck.sessions.push(crate::deck::Summary {
                id: id.into(),
                archived: id == "archived",
                ..Default::default()
            });
        }
        let cmd = panel
            .act(
                &deck,
                crate::peers::Action::Show(crate::peers::Query::directory("")),
                now,
            )
            .unwrap();
        let external = id == "external";
        let row = json!({"peer_id":if external {"grok:external".to_owned()}else{format!("chat:{id}")},
             "kind":if external {"external_harness"}else{"variant_chat"},"display_name":"Local project","status":"active","chat_id":id,"archived":false});
        assert!(panel.receive(&deck,&json!({"type":"peers:result","operation":"list","chat_id":"a","request_id":cmd["request_id"],
            "ok":true,"result":{"has_more":false,"items":[row]}}),now).is_none());
        panel.changed = id == "stale";
        let mut jump = None;
        let mut draw = |hit| {
            render(&ctx, hit, 344., |ui| {
                peers::draw(
                    ui,
                    &mut panel,
                    &deck,
                    &mut sidebar::Manager::default(),
                    &mut jump,
                )
            })
        };
        let (labels, command) = draw(None);
        assert!(command.is_none() && labels.contains_key("Local project"));
        if id == "b" {
            assert!(draw(Some(labels["Open chat"])).1.is_none());
            assert_eq!(jump.as_deref(), Some("b"));
        } else {
            assert!(!labels.contains_key("Open chat"), "{id}");
            assert!(jump.is_none());
        }
    }
}
