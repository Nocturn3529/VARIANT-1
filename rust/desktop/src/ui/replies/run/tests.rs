use super::*;

fn tool(key: &str, outcome: Outcome) -> Step {
    Step::Tool(ToolStep {
        id: key.into(),
        name: key.into(),
        outcome,
        duration: Some(1200),
        preview: format!("Result for {key}"),
    })
}

fn frame(ctx: &Context, steps: &[Step], width: f32, click: Option<Pos2>) -> FullOutput {
    render(ctx, steps, width, click, false)
}

fn render(
    ctx: &Context,
    steps: &[Step],
    width: f32,
    click: Option<Pos2>,
    live: bool,
) -> FullOutput {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 850.))),
        ..Default::default()
    };
    if let Some(pos) = click {
        input.events.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            input.events.push(Event::PointerButton {
                pos,
                pressed,
                button: PointerButton::Primary,
                modifiers: Modifiers::NONE,
            });
        }
    }
    let mut out = ctx.run_ui(input, |ui| {
        activity(ui, steps, live, &mut Manager::default());
        assert!(
            ui.min_rect().right() <= width + 1.,
            "{:?} @ {width}",
            ui.min_rect()
        );
    });
    out.textures_delta.clear();
    assert!(out.platform_output.commands.is_empty());
    out
}

fn label(output: &FullOutput, text: &str) -> Option<Pos2> {
    output.shapes.iter().find_map(|item| {
        if let Shape::Text(t) = &item.shape
            && t.galley.text().contains(text)
        {
            return Some(t.visual_bounding_rect().center());
        }
        None
    })
}

fn live_steps() -> Vec<Step> {
    use serde_json::json;
    let mut deck = crate::deck::Deck::default();
    deck.online(1);
    let chat = deck.chats.entry("a".into()).or_default();
    chat.loaded = true;
    chat.route = json!({"mode":"cloud"});
    chat.pending = Some(PendingTurn {
        ticket: "t".into(),
        run: "r".into(),
        admission: "m".into(),
        ..Default::default()
    });
    deck.ingest(json!({
        "type":"thinking", "session_id":"a", "ticket_id":"t", "run_id":"r", "admission_id":"m",
        "summary_source":"provider_summary", "summary_id":"summary_0123456789abcdef0123456789abcdef",
        "segment":1, "summary_revision":1, "status":"running", "text":"First public update"
    }));
    deck.chats
        .get_mut("a")
        .unwrap()
        .pending
        .take()
        .unwrap()
        .steps
}

#[test]
fn continuation_pages_reopen_together_under_one_heading() {
    let ctx = Context::default();
    ctx.global_style_mut(|s| s.animation_time = 0.);
    let mut steps = live_steps();
    let Step::Summary(first) = &mut steps[0] else {
        unreachable!()
    };
    first.running = false;
    let mut continuation = first.clone();
    continuation.id = "summary_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
    continuation.page = 2;
    continuation.text = "Final paragraph".into();
    steps.push(Step::Summary(continuation));
    let saved = frame(&ctx, &steps, 350., None);
    let heading = label(&saved, "Reasoning summary").unwrap();
    assert!(label(&saved, "First public update").is_none());
    assert!(label(&saved, "Final paragraph").is_none());
    frame(&ctx, &steps, 350., Some(heading));
    let reopened = frame(&ctx, &steps, 350., None);
    assert!(label(&reopened, "First public update").is_some());
    assert!(label(&reopened, "Final paragraph").is_some());
}

#[test]
fn mirrored_text_is_rendered_once_then_divergent_channels_fold_independently() {
    for width in [230., 730.] {
        let ctx = Context::default();
        crate::ui::desktop_style(&ctx);
        ctx.global_style_mut(|s| s.animation_time = 0.);
        let mut steps = live_steps();
        let Step::Summary(mut text) = steps[0].clone() else {
            unreachable!()
        };
        text.id = "thought_0123456789abcdef0123456789abcdef".into();
        text.source = ReasoningSource::Text;
        steps.push(Step::Summary(text));
        let mirrored = render(&ctx, &steps, width, None, true);
        assert!(label(&mirrored, "Reasoning · live").is_some());
        assert!(label(&mirrored, "Reasoning summary").is_none());
        let Step::Summary(text) = &mut steps[1] else {
            unreachable!()
        };
        text.text = "A separate passage".into();
        text.revision += 1;
        let distinct = render(&ctx, &steps, width, None, true);
        assert!(label(&distinct, "Reasoning summary · live").is_some());
        assert!(label(&distinct, "First public update").is_some());
        assert!(label(&distinct, "A separate passage").is_some());
        let header = label(&distinct, "Reasoning · live").unwrap();
        render(&ctx, &steps, width, Some(header), true);
        let folded = render(&ctx, &steps, width, None, true);
        assert!(label(&folded, "First public update").is_some());
        assert!(label(&folded, "A separate passage").is_none());
    }
}

#[test]
fn live_summary_stays_open_through_tools_then_folds_and_can_reopen() {
    for width in [230., 730.] {
        let ctx = Context::default();
        crate::ui::desktop_style(&ctx);
        ctx.global_style_mut(|s| s.animation_time = 0.);
        let mut steps = live_steps();
        let initial = render(&ctx, &steps, width, None, true);
        assert!(label(&initial, "First public update").is_some());
        let Step::Summary(s) = &mut steps[0] else {
            unreachable!()
        };
        s.text = "A longer public summary.\n".repeat(12) + "Last line · 範囲";
        s.revision += 1;
        s.running = false;
        steps.push(tool("Read", Outcome::Running));
        let tools = render(&ctx, &steps, width, None, true);
        assert!(label(&tools, "First public update").is_none());
        assert!(label(&tools, "Last line · 範囲").is_some());
        assert!(label(&tools, "Running Read").is_some());
        steps.pop();
        let saved = frame(&ctx, &steps, width, None);
        assert!(label(&saved, "Last line").is_none());
        let header = label(&saved, "Reasoning summary").unwrap();
        frame(&ctx, &steps, width, Some(header));
        assert!(label(&frame(&ctx, &steps, width, None), "Last line").is_some());
    }
}

#[test]
fn folding_a_live_summary_survives_revisions_but_does_not_hide_another_step() {
    let ctx = Context::default();
    crate::ui::desktop_style(&ctx);
    ctx.global_style_mut(|s| s.animation_time = 0.);
    let mut steps = live_steps();
    let draw = |steps: &[Step], pos| render(&ctx, steps, 380., pos, true);
    let first = draw(&steps, None);
    draw(&steps, Some(label(&first, "Reasoning summary").unwrap()));
    let Step::Summary(s) = &mut steps[0] else {
        unreachable!()
    };
    s.text = "Revised first step".into();
    s.revision += 1;
    assert!(label(&draw(&steps, None), "Revised first step").is_none());
    let Step::Summary(mut next) = live_steps().pop().unwrap() else {
        unreachable!()
    };
    next.segment += 1;
    next.id = "summary_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
    next.text = "Second step".into();
    steps.push(Step::Summary(next));
    let updated = draw(&steps, None);
    assert!(label(&updated, "Second step").is_some());
    assert!(label(&updated, "Revised first step").is_none());
}

#[test]
fn clicks_reveal_only_the_selected_result_and_remain_local() {
    let ctx = Context::default();
    crate::ui::desktop_style(&ctx);
    let steps = [
        tool("Read", Outcome::Completed),
        tool("Check", Outcome::Failed),
    ];
    let out = frame(&ctx, &steps, 660., None);
    assert!(label(&out, "Result for").is_none());
    let pos = out
        .shapes
        .iter()
        .find_map(|item| match &item.shape {
            Shape::Rect(r)
                if (r.rect.width() - 29.).abs() < 0.1 && (r.rect.height() - 4.).abs() < 0.1 =>
            {
                Some(r.rect.center())
            }
            _ => None,
        })
        .expect("visible first tool mark");
    frame(&ctx, &steps, 660., Some(pos));
    let selected = frame(&ctx, &steps, 660., None);
    assert!(label(&selected, "Result for Read").is_some());
    assert!(label(&selected, "Result for Check").is_none());
    assert!(label(&selected, "1.2 s").is_some());
    let changed = frame(&ctx, &[tool("Other", Outcome::Completed)], 660., None);
    assert!(label(&changed, "Result for").is_none());
}

#[test]
fn failures_filter_and_all_calls_work_at_both_widths() {
    let steps = [
        tool("Check", Outcome::Failed),
        tool("Probe", Outcome::Unknown),
        tool("Watch", Outcome::Running),
        tool("Open", Outcome::Skipped),
    ];
    for width in [230., 730.] {
        let ctx = Context::default();
        crate::ui::desktop_style(&ctx);
        let out = frame(&ctx, &steps, width, None);
        let pos = label(&out, "Failures only").expect("filter");
        frame(&ctx, &steps, width, Some(pos));
        let failed = frame(&ctx, &steps, width, None);
        assert!(label(&failed, "Check failed").is_some());
        assert!(label(&failed, "Probe").is_none());
        assert!(label(&failed, "Watch").is_none());
        let pos = label(&failed, "All tools").expect("restore");
        frame(&ctx, &steps, width, Some(pos));
        let all = frame(&ctx, &steps, width, None);
        assert!(label(&all, "unconfirmed").is_some());
        assert!(label(&all, "Skipped Open").is_some());
        assert!(label(&all, "Running Watch").is_some());
    }
}
