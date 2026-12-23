use super::*;
use crate::host::compare::{Artifacts, Files};

fn verified(req: Request, _: Arc<AtomicBool>) -> state::ResultData {
    assert!(req.verify_artifacts);
    assert_eq!(req.source, Source::Electron);
    assert_eq!(req.original, PathBuf::from(path("Original")));
    assert_eq!(req.trial, PathBuf::from(path("Trial 東京")));
    Ok(Report {
        artifacts: Some(Artifacts {
            original: Some(Files {
                objects: 1,
                bytes: 0,
            }),
            trial: Some(Files {
                objects: 4,
                bytes: 1037,
            }),
            rows: [
                ("Indexed objects", 1, 2),
                ("Access grants", 2, 1),
                ("Typed access grants", 1, 0),
                ("Retired scopes", 0, 2),
            ]
            .map(|(label, kept, added)| Row {
                label,
                retained: Some(kept),
                added,
            })
            .to_vec(),
        }),
        ..example()
    })
}

fn point(labels: &[(String, Pos2)], label: &str) -> Pos2 {
    labels
        .iter()
        .find(|(text, _)| text == label)
        .map(|(_, pos)| *pos)
        .unwrap_or_else(|| panic!("{label}"))
}

#[test]
fn opting_in_is_local_until_compare_and_scope_changes_clear_the_result() {
    for width in [396., 680.] {
        let ctx = Context::default();
        crate::ui::desktop_style(&ctx);
        let mut app = populated();
        assert!(!app.selection.request().unwrap().verify_artifacts);
        app.check.result = Some(Ok(example()));
        let labels = screen(&ctx, &mut app, width, None, verified);
        point(&labels, "File contents were not checked.");
        let toggle = point(&labels, "Verify saved file contents");
        let labels = screen(&ctx, &mut app, width, Some(toggle), verified);
        assert!(app.selection.request().unwrap().verify_artifacts);
        assert!(app.check.result.is_none() && !app.check.running());
        let compare = point(&labels, "Compare");
        screen(&ctx, &mut app, width, Some(compare), verified);
        assert!(app.check.running());
        complete(&mut app);
        let labels = screen(&ctx, &mut app, width, None, verified);
        for text in [
            "Saved file contents",
            "1 unique file · 0 bytes",
            "4 unique files · 1037 bytes",
            "File and access records before upgrade",
            "Indexed objects",
            "Access grants",
            "Typed access grants",
            "Retired scopes",
            "Review the original settings.",
            "Review pending deliveries in the trial.",
        ] {
            point(&labels, text);
        }
        assert!(!labels.iter().any(|(s, _)| s.contains("were not checked")));
        let toggle = point(&labels, "Verify saved file contents");
        screen(&ctx, &mut app, width, Some(toggle), verified);
        assert!(
            !app.selection.verify_artifacts && !app.check.running() && app.check.result.is_none()
        );
    }
}

#[test]
fn no_index_on_either_side_differs_from_an_empty_index() {
    let ctx = Context::default();
    crate::ui::desktop_style(&ctx);
    for trial in [
        None,
        Some(Files {
            objects: 0,
            bytes: 0,
        }),
    ] {
        let mut app = populated();
        app.selection.verify_artifacts = true;
        app.check.result = Some(Ok(Report {
            artifacts: Some(Artifacts {
                original: None,
                trial,
                rows: Vec::new(),
            }),
            ..example()
        }));
        let labels = screen(&ctx, &mut app, 396., None, verified);
        let missing = labels
            .iter()
            .filter(|(s, _)| s == "No file index recorded.")
            .count();
        assert_eq!(missing, if trial.is_some() { 1 } else { 2 });
        assert_eq!(
            labels.iter().any(|(s, _)| s == "0 unique files · 0 bytes"),
            trial.is_some()
        );
        assert!(
            !labels
                .iter()
                .any(|(s, _)| s == "File and access records before upgrade")
        );
        point(
            &labels,
            "The original has no file index to compare with the trial.",
        );
        assert!(!app.check.running());
    }
}

#[test]
fn typing_a_different_folder_retires_file_verification() {
    for field in [Field::Original, Field::Trial] {
        let ctx = Context::default();
        let mut app = populated();
        app.selection.verify_artifacts = true;
        app.check.result = Some(verified(
            app.selection.request().unwrap(),
            Arc::new(AtomicBool::new(false)),
        ));
        screen(&ctx, &mut app, 680., None, verified);
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique(field)));
        let mut out = ctx.run_ui(
            RawInput {
                events: vec![Event::Text(" revised".into())],
                ..Default::default()
            },
            |ui| app.draw(ui, verified),
        );
        out.textures_delta.clear();
        assert!(
            !app.selection.verify_artifacts && !app.check.running() && app.check.result.is_none()
        );
    }
}
