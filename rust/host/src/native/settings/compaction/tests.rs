use super::*;

fn user(text: &str) -> Value {
    json!({"role":"user","content":text})
}

fn assistant(text: &str) -> Value {
    json!({"role":"assistant","content":text})
}

fn long_history() -> Vec<Value> {
    let mut rows = Vec::new();
    for i in 0..14 {
        rows.push(user(&format!("question {i}")));
        rows.push(assistant(&if i < 6 {
            "long answer ".repeat(300)
        } else {
            "short".into()
        }));
    }
    rows
}

fn valid() -> String {
    [
        "## Goal\nVerified.",
        "## Confirmed Results\nVerified.",
        "## Pending Work\nNone observed.",
        "## Failed Attempts (not blockers)\nNone observed.",
        "## Exact Context\nVerified.",
        "<variant1-recap-complete/>",
    ]
    .join("\n")
}

#[test]
fn defaults_match_local_and_cloud_windows() {
    assert_eq!(threshold(true, None), 3584);
    assert_eq!(threshold(true, Some(0)), 3584);
    assert_eq!(threshold(false, None), 22937);
    assert_eq!(threshold(false, Some(0)), 22937);
    assert_eq!(threshold(false, Some(8192)), 4096);
    assert_eq!(threshold(true, Some(1024)), 2048);
    assert_eq!(threshold(true, Some(32768)), 22937);
    assert_eq!(threshold(false, Some(1_000_000)), 96000);
    assert_eq!(threshold(false, Some(u64::MAX)), 96000);
}

#[test]
fn picker_preserves_users_origins_and_tail_while_demoting_the_recap() {
    let mut history = long_history();
    history[0] = user(&format!(" \r\n{MARKER}\n{SENTINEL}\n \t"));
    history[4]["origin"] = json!({"kind":"peer","peer_id":"blue","message_id":"source"});
    history[8] = user("  same question 🧭 \r\n");
    history[10] = history[8].clone();
    let before = history.clone();
    let plan = Summary::plan(&history).unwrap();
    let [system, source] = plan.prompt() else {
        panic!()
    };
    assert_eq!(system["role"], "system");
    assert_eq!(source["role"], "user");
    let instructions = system["content"].as_str().unwrap();
    assert!(instructions.contains(SENTINEL));
    assert!(instructions.contains("question 13"));
    let evidence = source["content"].as_str().unwrap();
    assert!(evidence.contains("assistant: long answer "));
    assert!(evidence.contains("[middle omitted from compaction input]"));
    assert!(!evidence.contains("question"));
    assert!(!evidence.contains(MARKER));
    let compact = plan.finish(&valid().replace('\n', "\r\n")).unwrap();
    assert_eq!(history, before);
    assert_eq!(compact.len(), 19);
    assert_eq!(compact[11..], history[20..]);
    assert!(compact
        .iter()
        .filter(|m| m["role"] == "user")
        .eq(history.iter().filter(|m| m["role"] == "user")));
    let note = &compact[10];
    assert_eq!(
        note,
        &json!({
            "role":"assistant","variant1_compaction":true,"variant1_compaction_revision":2,
            "content":format!("{MARKER}\n{WARNING}\n\n{}",valid().trim_end_matches(SENTINEL).trim_end())
        })
    );
}

#[test]
fn rejected_envelopes_never_change_canonical_history() {
    let history = long_history();
    for invalid in [
        String::new(),
        format!("preface\n{}", valid()),
        valid().replace(SENTINEL, ""),
        format!("{}\n{SENTINEL}", valid()),
        format!("{}\nmore", valid()),
        valid().replace("## Goal\nVerified.", "## Goal\n \t "),
        valid().replace("## Exact Context", "## Confirmed Results"),
        valid().replace("## Failed Attempts (not blockers)\nNone observed.\n", ""),
        valid().replace("## Pending Work", "## Extra\nsurprise\n## Pending Work"),
        valid().replace("## Pending Work", "## Pending Work\n<variant1-file-state>"),
        valid().replace(
            "## Exact Context",
            &format!("## Exact Context\n{}", "🐈".repeat(SUMMARY_LIMIT)),
        ),
    ] {
        assert!(Summary::plan(&history).unwrap().finish(&invalid).is_err());
    }
    assert_eq!(history, long_history());
    let accepted = valid().replacen("Verified.", &"🧭".repeat(12_000), 1);
    assert!(Summary::plan(&history).unwrap().finish(&accepted).is_ok());
}

fn batch() -> Vec<Value> {
    let mut rows = vec![
        user("Inspect the local example."),
        json!({"role":"assistant","content":"","tool_calls":[
            {"id":"t1","type":"function","function":{"name":"ipython","arguments":"{\"code\":\"print(41)\"}"},
                "provider_replay":{"responses":{"encrypted_content":"PRIVATE_1"}}},
            {"id":"t2","function":{"name":"ipython","arguments":{"code":"print(42)"}}}
        ]}),
        json!({"role":"tool","tool_call_id":"t2","is_error":true,"content":"Failed attempt."}),
        json!({"role":"tool","tool_call_id":"t1","content":"41","provider_replay":"PRIVATE_2"}),
    ];
    rows.extend_from_slice(&long_history()[20..]);
    rows.last_mut().unwrap()["thinking"] = json!("PRIVATE_3");
    rows
}

#[test]
fn whole_tool_batches_are_evidence_and_never_authority_or_private_replay() {
    let history = batch();
    let plan = Summary::plan(&history).unwrap();
    let data = plan.prompt()[1]["content"].as_str().unwrap();
    assert!(data.contains("tool_call t1: ipython({\"code\":\"print(41)\"})"));
    assert!(data.contains("tool result t2 ipython [FAILED]:\nFailed attempt."));
    assert!(data.contains("tool result t1 ipython:\n41"));
    assert!(!json!(plan.prompt()).to_string().contains("PRIVATE_"));
    let compact = plan.finish(&valid()).unwrap();
    assert!(!json!(compact).to_string().contains("PRIVATE_"));
    assert!(compact
        .iter()
        .all(|m| m.get("tool_calls").is_none() && m["role"] != "tool"));
    assert_eq!(compact[0], history[0]);
}

#[test]
fn incomplete_foreign_or_protected_tools_and_non_text_users_are_rejected() {
    for (index, field, value) in [
        (0, "content", json!([{"type":"text","text":"even this"}])),
        (4, "content", json!([{"type":"image_url"}])),
        (3, "tool_call_id", json!("t2")),
        (2, "role", json!("system")),
        (1, "origin", json!({"kind":"peer"})),
        (1, "tool_calls", json!([])),
        (3, "tool_call_id", json!("foreign")),
        (4, "role", json!("tool")),
        (5, "tool_calls", json!([{"id":"t3"}])),
    ] {
        let mut rows = batch();
        rows[index][field] = value;
        assert!(Summary::plan(&rows).is_err());
    }
    let mut partial = batch();
    partial.remove(3);
    assert!(Summary::plan(&partial).is_err());
    assert!(Summary::plan(&long_history()[..10]).is_err());
    assert!(Summary::plan(&vec![user("retain every row"); 20]).is_err());
    let mut no_saving = vec![user("retain"); 11];
    no_saving[0] = assistant("one");
    assert!(Summary::plan(&no_saving).is_err());
}

#[test]
fn bounded_evidence_preserves_unicode_edges_and_handles_repeated_compaction() {
    let mut exact = Evidence::default();
    exact.push("🧭".repeat(INPUT_LIMIT)).unwrap();
    assert_eq!(exact.finish().unwrap().chars().count(), INPUT_LIMIT);
    let mut history = Vec::new();
    for i in 0..80 {
        history.push(user(&format!("request {i}")));
        history.push(assistant(&format!(
            "begin-{i} {} end-{i}",
            "🫖".repeat(4000)
        )));
    }
    let plan = Summary::plan(&history).unwrap();
    let evidence = plan.prompt()[1]["content"].as_str().unwrap();
    assert!(evidence.chars().count() <= INPUT_LIMIT);
    assert!(evidence.starts_with("assistant: begin-0"));
    assert!(evidence.ends_with("end-75"));
    assert!(evidence.contains(OMITTED));
    let mut saved = plan.finish(&valid()).unwrap();
    saved.extend(long_history());
    let projected = Summary::plan(&saved).unwrap().finish(&valid()).unwrap();
    assert_eq!(projected.iter().filter(|r| r["role"] == "user").count(), 94);
    assert_eq!(
        projected
            .iter()
            .filter(|r| r["variant1_compaction"] == true)
            .count(),
        1
    );
}

#[test]
fn recent_and_straddling_tool_batches_remain_atomic_and_keep_large_users() {
    for tail in [0, 3, 7, 8] {
        let mut history = long_history()[..10].to_vec();
        history[0] = user(&"large request".repeat(2000));
        history.extend_from_slice(&batch()[..4 + tail]);
        let original = history.clone();
        let plan = Summary::plan(&history).unwrap();
        let instructions = plan.prompt()[1]["content"].as_str().unwrap();
        for expected in [
            "tool_call t1",
            "tool_call t2",
            "tool result t1",
            "tool result t2 ipython [FAILED]",
        ] {
            assert_eq!(instructions.matches(expected).count(), 1);
        }
        assert!(
            variant1_host::models::InputSize::projected(plan.retained()) > threshold(true, None)
        );
        assert_eq!(plan.retained()[0], history[0]);
        assert!(plan.finish("cancelled").is_err());
        assert_eq!(history, original);
        let result = Summary::plan(&history).unwrap().finish(&valid()).unwrap();
        assert!(!json!(result).to_string().contains("PRIVATE_"));
        assert!(result
            .iter()
            .filter(|m| m["role"] == "user")
            .eq(history.iter().filter(|m| m["role"] == "user")));
    }
}
