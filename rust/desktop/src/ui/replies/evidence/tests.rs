use super::*;
use crate::deck::evidence::tests::{current, reply};

fn frame(
    ctx: &Context,
    d: &Deck,
    width: f32,
    click: Option<Pos2>,
) -> (FullOutput, Option<Decision>) {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 4000.))),
        ..Default::default()
    };
    if let Some(pos) = click {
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
    let mut intent = None;
    let mut output = ctx.run_ui(input, |ui| {
        let mut rail = Rail::new(d, true, true);
        for (i, line) in d.current().unwrap().lines.iter().enumerate() {
            rail.answer(ui, line, i);
        }
        rail.footer(ui);
        intent = rail.intent;
        assert!(
            ui.min_rect().right() <= width + 1.,
            "{:?} at {width}",
            ui.min_rect()
        );
    });
    output.textures_delta.clear();
    assert!(output.platform_output.commands.is_empty());
    (output, intent)
}

fn locations(out: &FullOutput, label: &str) -> Vec<Pos2> {
    out.shapes
        .iter()
        .filter_map(|clip| {
            if let Shape::Text(run) = &clip.shape
                && run.galley.text() == label
            {
                Some(run.visual_bounding_rect().center())
            } else {
                None
            }
        })
        .collect()
}

fn click(ctx: &Context, d: &Deck, width: f32, name: &str, index: usize) -> Option<Decision> {
    let (out, idle) = frame(ctx, d, width, None);
    assert!(idle.is_none());
    let pos = locations(&out, name)[index];
    frame(ctx, d, width, Some(pos)).1
}

fn act(d: &mut Deck, decision: Option<Decision>) -> Option<serde_json::Value> {
    let Some(Decision::Evidence(intent)) = decision else {
        panic!()
    };
    d.evidence_action(intent, Instant::now())
}

#[test]
fn inline_evidence_opens_on_click_and_pins_compare_without_sending_or_navigating() {
    for width in [230., 300., 520., 760.] {
        let mut d = current();
        let ctx = Context::default();
        d.chats.get_mut("a").unwrap().draft = "Keep my draft".into();
        let (initial, idle) = frame(&ctx, &d, width, None);
        assert!(idle.is_none());
        assert_eq!(locations(&initial, "What changed?").len(), 2);
        for (i, run) in ["first", "second"].into_iter().enumerate() {
            let decision = click(&ctx, &d, width, "What changed?", 0);
            let request = act(&mut d, decision).unwrap();
            assert_eq!(request["run_id"], run);
            assert_eq!(request["type"], "chat:changes:get");
            assert_eq!(request.as_object().unwrap().len(), 4);
            assert!(d.ingest(reply(&request)).is_empty());
            let (out, idle) = frame(&ctx, &d, width, None);
            assert!(idle.is_none());
            assert!(locations(&out, "Outcome unknown")[0].y < locations(&out, "Pending")[0].y);
            for label in [
                "Changed since run",
                "Earlier project · File version unverified",
                "Exit 0",
                "Matched at read",
            ] {
                assert!(!locations(&out, label).is_empty(), "{label}");
            }
            assert!(matches!(
                click(&ctx, &d, width, "Review current path", 0),
                Some(Decision::ReviewPath { run: selected, id }) if selected == run && id == "2".repeat(64)
            ));
            assert!(matches!(
                click(&ctx, &d, width, "Review project changes", 0),
                Some(Decision::Review)
            ));
            assert!(matches!(
                click(&ctx, &d, width, "Recent Python cells", 0),
                Some(Decision::Recent)
            ));
            assert!(click(&ctx, &d, width, "Inspect output", 0).is_none());
            let (out, _) = frame(&ctx, &d, width, None);
            assert_eq!(locations(&out, "Output preview").len(), 1 + i);
            let decision = click(&ctx, &d, width, "Pin result", 4);
            assert!(act(&mut d, decision).is_none());
        }
        let (comparison, idle) = frame(&ctx, &d, width, None);
        assert!(idle.is_none());
        let a = locations(&comparison, "A")[0];
        let b = locations(&comparison, "B")[0];
        assert_eq!(a.y == b.y, width >= 520.);
        assert_eq!(locations(&comparison, "Go to answer").len(), 2);
        assert!(click(&ctx, &d, width, "View pin A", 0).is_none());
        assert!(click(&ctx, &d, width, "Go to answer", 1).is_none());
        let decision = click(&ctx, &d, width, "Remove pin", 0);
        assert!(act(&mut d, decision).is_none());
        assert_eq!(d.evidence.pins.len(), 1);
        assert_eq!(d.current().unwrap().draft, "Keep my draft");
        assert!(d.current().unwrap().pending.is_none());
    }
}

#[test]
fn command_exit_does_not_certify_files_and_exports_distinguish_changed_bytes() {
    let mut d = current();
    let request = d
        .evidence_action(Intent::Read("first".into()), Instant::now())
        .unwrap();
    let mut report = reply(&request);
    report["items"][2]["verification"] = serde_json::Value::Null;
    report["items"][1] = serde_json::json!({
        "id":"2".repeat(64), "kind":"artifact","status":"ok","label":"Export",
        "path":"analysis/report.csv","verification":"changed",
        "artifact_ref": format!("artifact://sha256/{}", "a".repeat(64))
    });
    d.ingest(report);
    let (out, _) = frame(&Context::default(), &d, 520., None);
    for label in [
        "File version unverified",
        "Differs from verified export",
        "Review current path",
    ] {
        assert_eq!(locations(&out, label).len(), 1, "{label}");
    }
}

#[test]
fn steered_answers_share_one_disclosure_and_preserve_the_pending_record() {
    use serde_json::json;
    let mut d = current();
    d.ingest(
        json!({"type":"chat:session","session":{"id":"a","branch_id":"main","project_revision":4,
        "messages":[
            {"role":"assistant","text":"Started","run_id":"shared","steps":[
                {"kind":"tool","call_id":"1","tool":"Publish","status":"unknown_effect"}]},
            {"role":"user","text":"Stop after this step","delivery":"steer"},
            {"role":"assistant","text":"Finished","run_id":"shared"}]}}),
    );
    let ctx = Context::default();
    let (out, _) = frame(&ctx, &d, 330., None);
    assert_eq!(locations(&out, "What changed?").len(), 1);
    assert_eq!(locations(&out, "1 unconfirmed").len(), 1);
    let decision = click(&ctx, &d, 330., "What changed?", 0);
    let request = act(&mut d, decision).unwrap();
    let mut result = reply(&request);
    result["items"] = json!([]);
    d.ingest(result);
    assert!(click(&ctx, &d, 330., "Inspect execution", 0).is_none());
    let (out, _) = frame(&ctx, &d, 330., None);
    assert_eq!(locations(&out, "Publish · result unconfirmed").len(), 1);
    assert_eq!(locations(&out, "1 unconfirmed").len(), 1);
}
