use super::history::Outcome;
use super::output::{MAX_BYTES, Output, valid_name};
use super::transfer::{Choice, Decision, Request, Transfer};
use super::*;
use std::{
    cell::RefCell,
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
};

const PAGE: &str = "https://page.invalid/book";
const FILE: &str = "https://files.invalid/report?private=value";
const ID: usize = 31;

fn download_dir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap()
}

fn profile() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn page() -> Page {
    Page {
        owner: "one".into(),
        tab: "tab-1".into(),
        document: 7,
        view: 5,
        address: PAGE.into(),
    }
}
fn request() -> Request<'static> {
    Request {
        view: 5,
        document: 7,
        main_frame: true,
        front: true,
        user: true,
        page: PAGE,
        url: FILE,
    }
}
#[derive(Default)]
struct Log {
    stops: Cell<usize>,
    decisions: RefCell<Vec<Option<PathBuf>>>,
    dismissed: Cell<usize>,
    choice: Rc<Cell<Option<Option<PathBuf>>>>,
    oversize: Cell<bool>,
}

impl Log {
    fn transfer(self: &Rc<Self>, id: usize) -> Transfer {
        let (a, b) = (self.clone(), self.clone());
        Transfer {
            id,
            bounded: Box::new(move || !a.oversize.get()),
            stop: Box::new(move || b.stops.set(b.stops.get() + 1)),
        }
    }
    fn answer(self: &Rc<Self>) -> Decision {
        let state = self.clone();
        Decision::new(move |p| state.decisions.borrow_mut().push(p.map(Path::to_owned)))
    }
    fn pick(self: &Rc<Self>) -> Choice {
        let state = self.clone();
        Choice {
            value: self.choice.clone(),
            dismiss: Some(Box::new(move || {
                state.dismissed.set(state.dismissed.get() + 1)
            })),
        }
    }
    fn offer(&self, gate: &Gate) {
        assert!(
            matches!(gate.display(),Some(Display::Review(label)) if label=="report.txt from https://files.invalid")
        );
        assert!(self.decisions.borrow().is_empty());
    }
    fn choose(self: &Rc<Self>, gate: &Gate, path: Option<&Path>) {
        self.offer(gate);
        gate.review(|_, source| {
            assert_eq!(source, "https://files.invalid");
            Some(self.pick())
        });
        assert!(matches!(gate.display(), Some(Display::Choosing)));
        self.choice.set(Some(path.map(Path::to_owned)));
        gate.tick(Instant::now(), profile());
    }
    fn stage(self: &Rc<Self>, gate: &Gate, destination: &Path) -> PathBuf {
        self.choose(gate, Some(destination));
        let got = self.decisions.borrow();
        assert_eq!(got.len(), 1);
        let staged = got[0].clone().unwrap();
        assert_ne!(staged, destination);
        assert!(!staged.exists() && !destination.exists());
        assert_eq!(
            staged.parent().unwrap().metadata().unwrap().mode() & 0o777,
            0o700
        );
        assert!(matches!(gate.display(), Some(Display::Saving)));
        staged
    }
}

fn offered() -> (Gate, Rc<Log>) {
    let gate = Gate::default();
    let state = Rc::new(Log::default());
    gate.bind(Some(page()));
    assert!(gate.accept(request(), state.transfer(ID)));
    gate.offer(ID, FILE, "report.txt", 12, state.answer());
    state.offer(&gate);
    (gate, state)
}

#[test]
fn no_grant_for_a_missing_or_mismatched_visible_human_page() {
    let gate = Gate::default();
    let state = Rc::new(Log::default());
    assert!(!gate.accept(request(), state.transfer(ID)));
    gate.bind(Some(page()));
    for attempted in [
        Request {
            user: false,
            ..request()
        },
        Request {
            main_frame: false,
            ..request()
        },
        Request {
            front: false,
            ..request()
        },
        Request {
            view: 6,
            ..request()
        },
        Request {
            document: 8,
            ..request()
        },
        Request {
            page: "https://page.invalid/later",
            ..request()
        },
        Request {
            url: "file:///local",
            ..request()
        },
        Request {
            url: "data:text/plain,example",
            ..request()
        },
        Request {
            url: "https://a:b@page.invalid/test",
            ..request()
        },
    ] {
        assert!(!gate.accept(attempted, state.transfer(ID)));
    }
    assert_eq!(state.stops.get(), 10);
    assert!(!gate.busy() && gate.display().is_none());
    assert!(gate.history.borrow().entries().is_empty());
    gate.offer(ID, FILE, "stray.txt", 10, state.answer());
    assert_eq!(*state.decisions.borrow(), [None]);
}

#[test]
fn save_is_explicit_private_bounded_and_committed_once() {
    let root = download_dir();
    let file = root.path().join("Résumé 東京.txt");
    let (gate, log) = offered();
    gate.tick(Instant::now(), profile());
    assert_eq!(root.path().read_dir().unwrap().count(), 0);
    let part = log.stage(&gate, &file);
    fs::write(&part, b"report bytes").unwrap();
    gate.tick(Instant::now(), profile());
    assert!(!file.exists());
    gate.completed(ID + 1, true);
    gate.tick(Instant::now(), profile());
    assert!(!file.exists());
    gate.completed(ID, true);
    assert!(!file.exists());
    assert!(gate.history.borrow().entries().is_empty());
    gate.tick(Instant::now(), profile());
    assert_eq!(fs::read(&file).unwrap(), b"report bytes");
    assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
    assert!(matches!(
        gate.display(),
        Some(Display::Notice("Saved locally."))
    ));
    assert_eq!(log.stops.get(), 0);
    assert_eq!(log.decisions.borrow().len(), 1);
    assert_eq!(log.dismissed.get(), 0);
    assert_eq!(root.path().read_dir().unwrap().count(), 1);
    gate.completed(ID, true);
    gate.cancel();
    assert_eq!(fs::read(file).unwrap(), b"report bytes");
    assert_eq!(
        gate.history.borrow().entries(),
        [("report.txt".to_owned(), Outcome::Saved(12))]
    );
}

#[test]
fn a_second_download_of_the_same_url_never_owns_the_first_decision() {
    let (gate, log) = offered();
    let other = Rc::new(Log::default());
    assert!(!gate.accept(request(), other.transfer(ID + 1)));
    gate.offer(ID + 1, FILE, "report.txt", 12, other.answer());
    gate.completed(ID + 1, true);
    gate.tick(Instant::now(), profile());
    assert_eq!(other.stops.get(), 1);
    assert_eq!(*other.decisions.borrow(), [None]);
    log.offer(&gate);
    gate.cancel();
    gate.cancel();
    assert_eq!(*log.decisions.borrow(), [None]);
}

#[test]
fn dismiss_rejects_once_even_if_the_sheet_answers_late() {
    let root = download_dir();
    let (gate, log) = offered();
    gate.review(|_, _| Some(log.pick()));
    gate.bind(None);
    log.choice.set(Some(Some(root.path().join("late"))));
    gate.tick(Instant::now(), profile());
    assert_eq!(*log.decisions.borrow(), [None]);
    assert_eq!(log.dismissed.get(), 1);
    assert_eq!(root.path().read_dir().unwrap().count(), 0);
    let (gate, log) = offered();
    log.choose(&gate, None);
    assert_eq!(*log.decisions.borrow(), [None]);
    assert_eq!(log.dismissed.get(), 0);
    assert!(!gate.busy());
}

#[test]
fn any_owner_tab_view_or_document_change_discards_the_completed_stage() {
    for replacement in [
        None,
        Some(Page {
            owner: "two".into(),
            ..page()
        }),
        Some(Page {
            tab: "other".into(),
            ..page()
        }),
        Some(Page { view: 99, ..page() }),
        Some(Page {
            document: 8,
            ..page()
        }),
        Some(Page {
            address: "https://page.invalid/other".into(),
            ..page()
        }),
    ] {
        let dir = download_dir();
        let (gate, log) = offered();
        let path = log.stage(&gate, &dir.path().join("original"));
        fs::write(&path, b"example").unwrap();
        gate.completed(ID, true);
        gate.bind(replacement);
        gate.tick(Instant::now(), profile());
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        assert!(!gate.busy());
    }
}

#[test]
fn failed_cancelled_late_oversize_and_expired_transfers_never_publish() {
    for reason in [
        "failed",
        "cancelled",
        "duplicate",
        "progress",
        "file_limit",
        "expired",
        "no_file",
    ] {
        let dir = download_dir();
        let (gate, log) = offered();
        let part = log.stage(&gate, &dir.path().join("target"));
        if reason != "no_file" {
            fs::write(&part, b"part").unwrap();
        }
        let mut tick = Instant::now();
        match reason {
            "failed" => gate.completed(ID, false),
            "cancelled" => gate.cancel(),
            "duplicate" => {
                gate.completed(ID, true);
                gate.completed(ID, true)
            }
            "progress" => log.oversize.set(true),
            "file_limit" => {
                fs::File::options()
                    .write(true)
                    .open(&part)
                    .unwrap()
                    .set_len(MAX_BYTES + 1)
                    .unwrap();
            }
            "expired" => tick += Duration::from_secs(1801),
            "no_file" => gate.completed(ID, true),
            _ => unreachable!(),
        }
        gate.tick(tick, profile());
        gate.completed(ID, true);
        gate.tick(tick, profile());
        assert_eq!(dir.path().read_dir().unwrap().count(), 0, "{reason}");
        assert!(!gate.busy());
        let expected = match reason {
            "cancelled" => Outcome::Cancelled,
            "progress" | "file_limit" | "expired" => Outcome::Limit,
            _ => Outcome::Failed,
        };
        assert_eq!(
            gate.history.borrow().entries(),
            [("report.txt".to_owned(), expected)]
        );
        assert_eq!(log.decisions.borrow().len(), 1);
        assert_eq!(
            log.stops.get(),
            usize::from(matches!(
                reason,
                "cancelled" | "progress" | "expired" | "file_limit"
            ))
        );
    }
}

#[test]
fn unsuitable_response_names_and_unapproved_origins_are_never_used_as_paths() {
    for name in [
        "",
        ".hidden",
        " report",
        "bad/part",
        "bad\\part",
        "a:b",
        "x\n",
        "\u{202e}report.txt",
        "..",
    ] {
        assert!(!valid_name(name));
        let gate = Gate::default();
        let state = Rc::new(Log::default());
        gate.bind(Some(page()));
        assert!(gate.accept(request(), state.transfer(ID)));
        gate.offer(ID, FILE, name, -1, state.answer());
        assert!(
            matches!(gate.display(),Some(Display::Review(label)) if label=="download from https://files.invalid")
        );
        gate.tick(Instant::now() + Duration::from_secs(121), profile());
        assert_eq!(*state.decisions.borrow(), [None]);
    }
    for (url, size) in [
        ("file:///example", 10),
        ("https://a:b@page.invalid/test", 10),
        (FILE, MAX_BYTES as i64 + 1),
    ] {
        let gate = Gate::default();
        let state = Rc::new(Log::default());
        gate.bind(Some(page()));
        assert!(gate.accept(request(), state.transfer(ID)));
        gate.offer(ID, url, "report.txt", size, state.answer());
        assert!(!gate.busy());
        assert_eq!(
            gate.history.borrow().entries(),
            [("download".to_owned(), Outcome::Unavailable)]
        );
        assert_eq!(*state.decisions.borrow(), [None]);
    }
}

#[test]
fn no_overwrite_before_or_during_a_save_and_no_linked_folder() {
    let root = download_dir();
    let existing = root.path().join("existing");
    fs::write(&existing, b"original").unwrap();
    let link = root.path().join("alias");
    symlink(root.path(), &link).unwrap();
    for name in [
        existing.clone(),
        link.join("out.txt"),
        root.path().join("../out"),
        PathBuf::from("relative"),
    ] {
        assert!(Output::prepare(&name, profile()).is_err());
    }
    let next = root.path().join("appeared");
    let staged = Output::prepare(&next, profile()).unwrap();
    fs::write(staged.path(), b"new").unwrap();
    fs::write(&next, b"arrived later").unwrap();
    assert!(staged.finish().is_err());
    assert_eq!(fs::read(&next).unwrap(), b"arrived later");
    let target = root.path().join("out");
    for replace in [false, true] {
        let out = Output::prepare(&target, profile()).unwrap();
        if replace {
            fs::hard_link(&existing, out.path()).unwrap();
        } else {
            symlink(&existing, out.path()).unwrap();
        }
        assert!(out.finish().is_err());
        assert!(!target.exists());
    }
    assert_eq!(fs::read(&existing).unwrap(), b"original");
    assert_eq!(root.path().read_dir().unwrap().count(), 3);
}

#[test]
fn moved_parent_and_unrelated_siblings_survive_bounded_cleanup() {
    let root = download_dir();
    let folder = root.path().join("one");
    let moved = root.path().join("moved");
    fs::create_dir(&folder).unwrap();
    let out = Output::prepare(&folder.join("test"), profile()).unwrap();
    fs::write(out.path(), b"test").unwrap();
    let relative = out
        .path()
        .parent()
        .unwrap()
        .strip_prefix(&folder)
        .unwrap()
        .to_owned();
    fs::write(out.path().with_file_name("another"), b"keep").unwrap();
    fs::rename(&folder, &moved).unwrap();
    fs::create_dir(&folder).unwrap();
    assert!(out.finish().is_err());
    assert!(!folder.join("test").exists() && !moved.join("test").exists());
    assert!(!moved.join(&relative).join("part").exists());
    assert_eq!(
        fs::read(moved.join(&relative).join("another")).unwrap(),
        b"keep"
    );
}

#[test]
fn no_application_profile_or_private_staging_destinations() {
    let root = download_dir();
    let app = root.path().join("app-root");
    let profile = root.path().join("native-profile");
    for path in [&app, &profile] {
        fs::create_dir(path).unwrap();
    }
    for path in [
        app.join("assets"),
        profile.join("data"),
        root.path().join("Other.APP/Contents"),
        root.path().join(".variant1-save-random"),
        root.path().join(".variant1-stage-external"),
    ] {
        fs::create_dir_all(&path).unwrap();
        assert!(Output::reserve(&path.join("new"), &profile, &app).is_err());
        assert_eq!(path.read_dir().unwrap().count(), 0);
    }
    let out = Output::reserve(&root.path().join("first"), &profile, &app).unwrap();
    assert!(Output::reserve(&out.path().with_file_name("second"), &profile, &app).is_err());
}

#[test]
fn closing_a_tab_retires_the_pending_callback_once() {
    for which in ["waiting", "review", "picker", "writing"] {
        let temp = download_dir();
        let local = Local::default();
        let gate = &local.signals.gate;
        gate.bind(Some(page()));
        let log = Rc::new(Log::default());
        assert!(gate.accept(request(), log.transfer(ID)));
        if which != "waiting" {
            gate.offer(ID, FILE, "report.txt", 12, log.answer());
        }
        if which == "picker" {
            gate.review(|_, _| Some(log.pick()));
        }
        if which == "writing" {
            let part = log.stage(gate, &temp.path().join("out"));
            fs::write(part, b"abc").unwrap();
        }
        let late = local.signals.clone();
        drop(local);
        late.gate.completed(ID, true);
        late.gate.tick(Instant::now(), profile());
        assert_eq!(
            log.stops.get(),
            usize::from(matches!(which, "waiting" | "writing"))
        );
        assert_eq!(log.dismissed.get(), usize::from(which == "picker"));
        assert_eq!(
            log.decisions.borrow().len(),
            usize::from(which != "waiting")
        );
        assert_eq!(temp.path().read_dir().unwrap().count(), 0);
    }
}

#[test]
fn cancellation_while_the_save_sheet_opens_does_not_revive_the_offer() {
    let (gate, log) = offered();
    gate.review(|_, _| {
        gate.cancel();
        Some(log.pick())
    });
    assert_eq!(log.dismissed.get(), 1);
    assert_eq!(*log.decisions.borrow(), [None]);
    assert!(!gate.busy());
}

#[test]
fn save_dialog_failures_cancellation_and_interruption_are_distinct() {
    for outcome in [
        Outcome::PickerUnavailable,
        Outcome::Cancelled,
        Outcome::Destination,
        Outcome::Interrupted,
    ] {
        let (gate, log) = offered();
        match outcome {
            Outcome::PickerUnavailable => gate.review(|_, _| None),
            Outcome::Cancelled => log.choose(&gate, None),
            Outcome::Destination => log.choose(&gate, Some(Path::new("relative"))),
            Outcome::Interrupted => gate.bind(None),
            _ => unreachable!(),
        }
        gate.completed(ID, true);
        gate.tick(Instant::now(), profile());
        gate.cancel();
        assert_eq!(*log.decisions.borrow(), [None]);
        assert_eq!(
            gate.history.borrow().entries(),
            [("report.txt".to_owned(), outcome)]
        );
    }
}

#[test]
fn history_is_bounded_private_to_the_tab_and_forgotten_on_close() {
    let local = Local::default();
    let signals = local.signals.clone();
    let gate = &signals.gate;
    let log = Rc::new(Log::default());
    gate.bind(Some(page()));
    for i in 0..10 {
        assert!(gate.accept(request(), log.transfer(ID + i)));
        assert!(matches!(gate.display(), Some(Display::Awaiting)));
        gate.offer(ID + i, FILE, &format!("{i}.txt"), 12, log.answer());
        gate.cancel();
    }
    let entries = gate.history.borrow().entries();
    assert_eq!(entries.len(), 8);
    assert_eq!(entries[0].0, "9.txt");
    assert_eq!(entries[7].0, "2.txt");
    local.start_navigation();
    gate.bind(Some(Page {
        document: 8,
        ..page()
    }));
    assert_eq!(gate.history.borrow().entries(), entries);
    for changed in [
        Page {
            tab: "other".into(),
            ..page()
        },
        Page {
            owner: "other".into(),
            ..page()
        },
    ] {
        gate.bind(Some(changed));
        assert!(gate.history.borrow().entries().is_empty());
        gate.bind(Some(page()));
        assert!(gate.accept(request(), log.transfer(ID)));
        gate.offer(ID, FILE, "report?private=secret", 12, log.answer());
        gate.cancel();
        assert_eq!(
            gate.history.borrow().entries(),
            [("download".to_owned(), Outcome::Cancelled)]
        );
    }
    drop(local);
    assert!(gate.history.borrow().entries().is_empty());
}

#[test]
fn link_actions_require_the_original_visible_document_and_expire_on_change() {
    let now = Instant::now();
    let local = Local::default();
    let gate = &local.signals.gate;
    gate.bind(Some(page()));
    for invalid in [
        Request {
            main_frame: false,
            ..request()
        },
        Request {
            front: false,
            ..request()
        },
        Request {
            document: 8,
            ..request()
        },
        Request {
            view: 9,
            ..request()
        },
        Request {
            page: FILE,
            ..request()
        },
        Request {
            url: "file:///tmp/no",
            ..request()
        },
        Request {
            url: "https://account:secret@example.invalid/",
            ..request()
        },
        Request {
            url: "https://files.invalid/x\ny",
            ..request()
        },
    ] {
        assert!(!gate.offer_link(invalid, now));
    }
    for stale in [
        Some(Page {
            owner: "other".into(),
            ..page()
        }),
        Some(Page {
            tab: "other".into(),
            ..page()
        }),
        Some(Page {
            document: 9,
            ..page()
        }),
        Some(Page { view: 99, ..page() }),
        Some(Page {
            address: FILE.into(),
            ..page()
        }),
        None,
    ] {
        assert!(gate.offer_link(request(), now));
        assert!(!gate.offer_link(request(), now));
        assert!(gate.reviewed_link(Some(&page()), now).is_some());
        assert!(gate.reviewed_link(stale.as_ref(), now).is_none());
        assert!(gate.reviewed_link(Some(&page()), now).is_none());
    }
    assert!(gate.offer_link(request(), now));
    assert!(
        gate.reviewed_link(Some(&page()), now + Duration::from_secs(20))
            .is_none()
    );
    assert!(gate.offer_link(request(), now));
    assert!(local.dismiss_link());
    assert!(!local.dismiss_link());
    assert!(gate.offer_link(request(), now));
    local.start_navigation();
    assert!(gate.reviewed_link(Some(&page()), now).is_none());
    assert!(gate.history.borrow().entries().is_empty());
}

#[test]
fn file_review_takes_priority_over_unconfirmed_link_choices() {
    let now = Instant::now();
    let gate = Gate::default();
    gate.bind(Some(page()));
    assert!(gate.offer_link(request(), now));
    let log = Rc::new(Log::default());
    assert!(gate.accept(request(), log.transfer(ID)));
    assert!(!gate.dismiss_link());
    assert!(!gate.offer_link(request(), now));
    gate.offer(ID, FILE, "report.txt", 12, log.answer());
    assert!(!gate.offer_link(request(), now));
    log.offer(&gate);
}

#[test]
fn history_can_expand_and_clear_without_touching_an_active_review() {
    use eframe::egui::{Event, Modifiers, PointerButton, Pos2, RawInput, pos2, vec2};
    let local = Local::default();
    let gate = &local.signals.gate;
    gate.bind(Some(page()));
    let log = Rc::new(Log::default());
    assert!(gate.accept(request(), log.transfer(ID)));
    gate.offer(ID, FILE, "report.txt", 12, log.answer());
    gate.cancel();
    let current = Rc::new(Log::default());
    assert!(gate.accept(request(), current.transfer(ID + 1)));
    gate.offer(ID + 1, FILE, "report.txt", 12, current.answer());
    let ctx = Context::default();
    let frame = |owner: &str, tab: &str, height: f32, click: Option<f32>| {
        let area = Rect::from_min_size(Pos2::ZERO, vec2(260., height));
        let mut input = RawInput {
            screen_rect: Some(area),
            ..Default::default()
        };
        if let Some(x) = click {
            let pos = pos2(x, 12.);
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
        let mut used = 0.;
        let mut out = ctx.run_ui(input, |ui| used = local.history(ui, area, owner, tab));
        out.textures_delta.clear();
        used
    };
    assert_eq!(frame("other", "tab-1", 160., None), 0.);
    assert_eq!(frame("one", "other", 160., None), 0.);
    assert_eq!(frame("one", "tab-1", 70., None), 0.);
    assert_eq!(frame("one", "tab-1", 160., None), 24.);
    assert_eq!(frame("one", "tab-1", 160., Some(30.)), 48.);
    assert_eq!(frame("one", "tab-1", 160., None), 48.);
    assert_eq!(frame("one", "tab-1", 160., Some(234.)), 0.);
    assert!(gate.history.borrow().entries().is_empty());
    current.offer(gate);
}

#[test]
fn bridge_inventory_and_automatic_polls_never_share_the_download_or_select_its_path() {
    use super::super::{Browser, Group, Saved};
    use crate::deck::Deck;
    use serde_json::json;
    let ctx = Context::default();
    let frame = eframe::Frame::_new_kittest();
    let root = download_dir();
    let mut deck = Deck::default();
    deck.active = "one".into();
    for action in [
        "tabs",
        "state",
        "downloads",
        "drain_downloads",
        "ack_downloads",
        "cancel_download",
        "read",
    ] {
        let mut browser = Browser::new(root.path());
        browser.open = true;
        browser.register(false);
        browser.receive(&json!({"type":"browser:host:registered","available":true}));
        let mut group = Group::new(&browser.profile, "one");
        group.tabs.clear();
        let mut tab = Tab::default();
        tab.meta.id = "tab-1".into();
        tab.document.set(7);
        tab.loaded = PAGE.into();
        tab.address = FILE.into();
        tab.loading.set(true);
        tab.downloads.signals.converted.set(true);
        let log = Rc::new(Log::default());
        let signals = tab.downloads.signals.clone();
        signals.gate.bind(Some(page()));
        let previous = Rc::new(Log::default());
        assert!(signals.gate.accept(request(), previous.transfer(ID + 1)));
        signals
            .gate
            .offer(ID + 1, FILE, "history-private.txt", 12, previous.answer());
        signals.gate.cancel();
        assert_eq!(signals.gate.history.borrow().entries().len(), 1);
        assert!(signals.gate.accept(request(), log.transfer(ID)));
        signals.gate.offer(ID, FILE, "report.txt", 12, log.answer());
        group.tabs.push(tab);
        group.dirty = true;
        browser.groups.insert("one".into(), group);
        browser.receive(&json!({"id":"receipt","type":"browser:host:command","command":{
            "owner_chat_id":"one","tab_id":"tab-1","action":action,"run_id":"run","operation_id":"op-1"
        }}));
        browser.prepare(&ctx, &frame, &deck);
        if matches!(action, "tabs" | "state" | "downloads" | "drain_downloads") {
            log.offer(&signals.gate);
        } else {
            assert!(!signals.gate.busy());
            assert_eq!(*log.decisions.borrow(), [None]);
        }
        let frames = browser.finish(&ctx);
        assert_eq!(frames.len(), 1, "{action}");
        let value = &frames[0]["result"];
        for private in [
            "report.txt",
            "history-private.txt",
            "files.invalid",
            "private=value",
            "decision",
            "download_id",
        ] {
            assert!(!value.to_string().contains(private), "{action}");
        }
        match action {
            "downloads" | "drain_downloads" => {
                assert_eq!(value, &json!({"ok":true,"downloads":[]}))
            }
            "tabs" => assert_eq!(value["tabs"][0]["url"], PAGE),
            "state" => assert_eq!(value["state"]["url"], PAGE),
            "ack_downloads" | "cancel_download" => assert_eq!(value["ok"], false),
            _ => {}
        }
        assert_eq!(browser.groups["one"].tabs[0].address, PAGE);
        assert_eq!(
            Saved::load(&browser.profile, "one").unwrap().addresses,
            [PAGE]
        );
        assert_eq!(*log.decisions.borrow(), [None]);
    }
}

#[test]
fn run_cleanup_keeps_the_selected_users_download_until_navigation_or_close() {
    use super::super::Browser;
    use crate::deck::Deck;
    use serde_json::json;

    let ctx = Context::default();
    let frame = eframe::Frame::_new_kittest();
    let mut deck = Deck::default();
    deck.active = "one".into();
    for saving in [false, true] {
        let root = download_dir();
        let mut browser = Browser::new(root.path());
        browser.open = true;
        browser.register(false);
        browser.receive(&json!({"type":"browser:host:registered","available":true}));
        browser.receive(&json!({"type":"browser:host:command","id":"open","command":{
            "owner_chat_id":"one","action":"new_page","internal":true,"run_id":"r","tab_id":"temp"
        }}));
        browser.prepare(&ctx, &frame, &deck);
        assert_eq!(browser.finish(&ctx)[0]["result"]["ok"], true);
        let group = browser.groups.get_mut("one").unwrap();
        group.add();
        let tab = &mut group.tabs[group.current];
        tab.meta.id = "tab-1".into();
        let signals = tab.downloads.signals.clone();
        let gate = &signals.gate;
        let log = Rc::new(Log::default());
        gate.bind(Some(page()));
        assert!(gate.accept(request(), log.transfer(ID)));
        gate.offer(ID, FILE, "report.txt", 12, log.answer());
        let destination = root.path().join("report.txt");
        if saving {
            log.stage(gate, &destination);
        }
        browser.receive(
            &json!({"type":"browser:host:command","id":"finish","command":{
                "owner_chat_id":"one","action":"cleanup_run","run_id":"r"
            }}),
        );
        assert!(!browser.has_work("one"));
        browser.prepare(&ctx, &frame, &deck);
        // Inspect dispatch before the frame's live WebKit identity check.
        let group = &browser.groups["one"];
        assert_eq!(group.tabs.len(), 1);
        assert_eq!(group.tabs[group.current].meta.id, "tab-1");
        assert!(browser.open);
        if saving {
            assert!(matches!(gate.display(), Some(Display::Saving)));
            assert_eq!(log.stops.get(), 0);
        } else {
            log.offer(gate);
        }
        let action = if saving { "close_page" } else { "navigate" };
        browser.receive(&json!({"type":"browser:host:command","id":"leave","command":{
            "owner_chat_id":"one","action":action,"tab_id":"tab-1","url":"about:blank","run_id":"next"
        }}));
        browser.prepare(&ctx, &frame, &deck);
        assert!(!gate.busy());
        if saving {
            assert_eq!(log.stops.get(), 1);
            assert!(browser.groups["one"].tabs.is_empty());
        } else {
            assert_eq!(*log.decisions.borrow(), [None]);
        }
        let replies = browser.finish(&ctx);
        assert_eq!(replies[0]["result"]["closed"], json!(["temp"]));
        assert_eq!(replies[1]["result"]["ok"], true);
        assert!(!replies[0].to_string().contains("report.txt"));
        assert!(!destination.exists());
    }
}

#[test]
fn disconnect_or_removing_the_owning_group_releases_the_pending_reply_only_once() {
    use super::super::{Browser, Group};
    for disconnect in [true, false] {
        let root = download_dir();
        let mut browser = Browser::new(root.path());
        let mut group = Group::new(&browser.profile, "one");
        let tab = Tab::default();
        let log = Rc::new(Log::default());
        let signals = tab.downloads.signals.clone();
        signals.gate.bind(Some(page()));
        assert!(signals.gate.accept(request(), log.transfer(ID)));
        signals.gate.offer(ID, FILE, "report.txt", 12, log.answer());
        group.tabs.push(tab);
        browser.groups.insert("one".into(), group);
        if disconnect {
            browser.disconnect();
        } else {
            browser.close_deleted(&["one".into()]);
        }
        assert!(!signals.gate.busy());
        drop(browser);
        assert_eq!(*log.decisions.borrow(), [None]);
    }
}
