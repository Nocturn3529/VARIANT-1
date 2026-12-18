use super::*;
use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, epaint::Shape, vec2};
use std::fs;

fn path(dir: &Path) -> String {
    #[cfg(windows)]
    return dir.to_str().unwrap().trim_start_matches(r"\\?\").to_owned();
    #[cfg(not(windows))]
    dir.to_str().unwrap().to_owned()
}

fn dialog(
    ctx: &Context,
    browser: &mut Browser,
    pos: Option<Pos2>,
    width: f32,
) -> (Decision, Vec<(String, Pos2)>) {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 360.))),
        ..Default::default()
    };
    if let Some(pos) = pos {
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
    let mut choice = Decision::Pending;
    let mut out = ctx.run_ui(input, |ui| {
        if matches!(choice, Decision::Pending) {
            choice = browser.show(ui.ctx(), "Choose a project folder", false);
        }
    });
    out.textures_delta.clear();
    let labels = out
        .shapes
        .into_iter()
        .filter_map(|shape| {
            let Shape::Text(text) = shape.shape else {
                return None;
            };
            let point = text.visual_bounding_rect().center();
            shape
                .clip_rect
                .contains(point)
                .then(|| (text.galley.text().to_owned(), point))
        })
        .collect();
    (choice, labels)
}

#[test]
fn folder_browser_does_no_work_until_open_and_never_selects_by_navigation() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let next = parent.join("Folder 東京");
    fs::create_dir(&next).unwrap();
    fs::write(parent.join("ignored.txt"), "local fixture").unwrap();
    let ctx = Context::default();
    crate::ui::desktop_style(&ctx);
    let mut browser = Browser::new(&path(&parent));
    for title in ["Open", "Folder 東京", "Use folder"] {
        let limit = Instant::now() + Duration::from_secs(5);
        let mut button = None;
        while button.is_none() {
            assert!(Instant::now() < limit, "{title}");
            let (choice, labels) = dialog(&ctx, &mut browser, None, 440.);
            assert!(matches!(choice, Decision::Pending));
            if title == "Open" {
                assert!(browser.job.is_none() && browser.page.is_none());
            }
            assert!(!labels.iter().any(|(label, _)| label == "ignored.txt"));
            if browser.job.is_none() {
                button = labels
                    .into_iter()
                    .find(|(label, _)| label == title)
                    .map(|(_, pos)| pos);
            }
            std::thread::yield_now();
        }
        let (choice, _) = dialog(&ctx, &mut browser, button, 440.);
        assert!(matches!(choice, Decision::Pending));
        assert!(browser.job.is_some(), "{title}");
    }
    let limit = Instant::now() + Duration::from_secs(4);
    loop {
        let (choice, _) = dialog(&ctx, &mut browser, None, 440.);
        if let Decision::Selected(value) = choice {
            assert_eq!(value, path(&next));
            break;
        }
        assert!(matches!(choice, Decision::Pending) && Instant::now() < limit);
        std::thread::yield_now();
    }
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 2);
    assert_eq!(fs::read_dir(next).unwrap().count(), 0);
}

#[test]
fn cancellation_and_changed_or_expired_requests_ignore_delayed_results() {
    let ctx = Context::default();
    let mut b = Browser::verified("/example");
    b.input = "Other".to_owned();
    assert!(!b.poll() && b.job.is_none());
    let mut b = Browser::verified("/example");
    b.job.as_mut().unwrap().started = Instant::now() - WAIT;
    assert!(!b.poll() && b.error.contains("timed out"));
    for width in [440., 720.] {
        let mut b = Browser::new("");
        let _ = dialog(&ctx, &mut b, None, width);
        let (_, labels) = dialog(&ctx, &mut b, None, width);
        let cancel = labels.iter().find(|(s, _)| s == "Cancel").unwrap().1;
        b = Browser::verified("/late");
        let (decision, _) = dialog(&ctx, &mut b, Some(cancel), width);
        assert!(matches!(decision, Decision::Cancel));
    }
}

#[test]
fn never_follows_a_replaced_selected_folder_or_links() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let old = root.join("selected");
    fs::create_dir(&old).unwrap();
    let first = disk::inspect(&path(&root), None).unwrap();
    assert_eq!(first.folders.len(), 1);
    let (_, expected) = &first.folders[0];
    let listing = disk::inspect(&path(&old), Some(*expected)).unwrap();
    disk::verify(&path(&old), listing.node).unwrap();
    fs::rename(&old, root.join("parked")).unwrap();
    fs::create_dir(&old).unwrap();
    assert!(disk::inspect(&path(&old), Some(*expected)).is_err());
    assert!(disk::verify(&path(&old), listing.node).is_err());
    let parent = format!(
        "{}{sep}..{sep}",
        path(&root),
        sep = std::path::MAIN_SEPARATOR
    );
    assert!(disk::inspect(&parent, None).is_err());
    #[cfg(unix)]
    {
        let link = root.join("shortcut");
        std::os::unix::fs::symlink(&old, &link).unwrap();
        assert!(disk::inspect(&path(&link), None).is_err());
        fs::create_dir(old.join("nested")).unwrap();
        assert!(disk::inspect(&path(&link.join("nested")), None).is_err());
        let check = disk::inspect(&path(&root), None).unwrap();
        assert!(check.omitted && check.folders.iter().all(|(name, _)| name != "shortcut"));
    }
}

#[test]
fn no_relative_device_or_ambiguous_input() {
    for input in [
        "",
        "relative/path",
        r"\\server\folder",
        r"\\?\C:\Profile",
        "//server/share",
        "/nested/../project",
        "/project/\u{202e}txt",
        "C:/bad/./here",
        "C:/a:b",
    ] {
        assert!(!disk::valid(input), "{input}");
    }
    assert!(!disk::valid(&format!("/{}", "a".repeat(4096))));
    assert!(disk::valid(if cfg!(windows) { r"C:\" } else { "/" }));
}
