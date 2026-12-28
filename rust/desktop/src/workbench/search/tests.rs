use super::*;
use std::fs;

fn project() -> (tempfile::TempDir, Owner, Node) {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner {
        chat: "a".into(),
        root: dir.path().canonicalize().unwrap(),
    };
    fs::create_dir(owner.root.join("src")).unwrap();
    fs::write(owner.root.join("src/café.rs"), "start\r\nlet 名前 = 1;\r\n").unwrap();
    let root = disk::identity(&owner.root).unwrap();
    (dir, owner, root)
}

fn find(owner: &Owner, root: Node, query: &str, text: bool) -> Report {
    scan(owner, root, query, text, &AtomicBool::new(false), CONTENT).unwrap()
}

#[test]
fn search_reads_unopened_folders_and_jumps_to_verified_unicode_lines() {
    let (_dir, owner, root) = project();
    let names = find(&owner, root, "SRC/CAFÉ", false);
    assert_eq!(names.hits.len(), 1);
    assert_eq!(names.hits[0].file.relative(), Path::new("src/café.rs"));
    let mut results = find(&owner, root, "名前", true);
    assert_eq!(results.hits.len(), 1);
    let hit = results.hits.pop().unwrap();
    assert_eq!(hit.snippet, "let 名前 = 1;");
    let mut workspace = Workspace::default();
    let task = workspace.request(Action::SearchHit(Box::new(hit))).unwrap();
    workspace.complete(task.run(&owner.root));
    let tab = workspace.current().unwrap();
    assert_eq!(tab.jump, Some(2));
    assert_eq!(tab.draft, "start\nlet 名前 = 1;\n");
    assert!(!tab.dirty());
}

#[test]
fn hits_reject_other_chats_replacements_and_edits_even_if_the_match_survives() {
    let (_dir, owner, root) = project();
    let path = owner.root.join("src/café.rs");
    let hit = find(&owner, root, "名前", true).hits.remove(0);
    fs::write(&path, "changed\nlet 名前 = 1;\n").unwrap();
    assert!(hit.clone().open(&owner.root).is_err());
    let name = find(&owner, root, "café", false).hits.remove(0);
    fs::rename(&path, path.with_extension("old")).unwrap();
    fs::write(&path, "changed\nlet 名前 = 1;\n").unwrap();
    assert!(name.open(&owner.root).is_err());
    let other = Owner {
        chat: "b".into(),
        root: owner.root.clone(),
    };
    let mut files = Files::default();
    files.start(&other, Action::SearchHit(Box::new(hit)));
    assert!(!files.busy() && files.workspace(&other).error.is_some());
}

#[test]
fn search_preserves_dirty_tabs_and_cancels_on_owner_or_epoch_change() {
    let (_dir, owner, root) = project();
    let hit = find(&owner, root, "名前", true).hits.remove(0);
    let mut files = Files::default();
    let state = files.visit(&owner);
    state.complete(hit.clone().open(&owner.root));
    state.tabs[0].draft = "mine".into();
    state.active = None;
    assert!(state.request(Action::SearchHit(Box::new(hit))).is_none());
    assert!(state.error.is_some() && state.active.is_none());
    let name = find(&owner, root, "café", false).hits.remove(0);
    assert!(state.request(Action::SearchHit(Box::new(name))).is_none());
    assert_eq!(state.current().unwrap().draft, "mine");
    state.search_project(3);
    let search = state.search.as_mut().unwrap();
    search.query = "名前".into();
    search.submit(&owner);
    let stopped = search.job.as_ref().unwrap().stop.clone();
    files.keep_search(Some(&owner), 4);
    assert!(stopped.load(Ordering::Acquire));
    assert!(files.visit(&owner).search.is_none());
    files.visit(&owner).search_project(4);
    files.keep_search(None, 4);
    assert!(files.visit(&owner).search.is_none());
}

#[test]
fn search_honors_the_text_budget_before_matching_the_final_file() {
    let (_dir, owner, root) = project();
    let query = "名前";
    let stop = AtomicBool::new(false);
    let bytes = "start\nlet 名前 = 1;\n".len();
    let short = scan(&owner, root, query, true, &stop, bytes - 1).unwrap();
    assert!(short.partial && short.hits.is_empty());
    let exact = scan(&owner, root, query, true, &stop, bytes).unwrap();
    assert!(!exact.partial && exact.hits.len() == 1);
    let paths = scan(&owner, root, "café", false, &stop, 0).unwrap();
    assert!(!paths.partial && paths.hits.len() == 1);
}

#[test]
fn bounded_scan_skips_links_build_output_and_hidden_secrets() {
    let (_dir, owner, root) = project();
    for dir in ["target", ".git", "vendor", "node_modules"] {
        fs::create_dir(owner.root.join(dir)).unwrap();
        fs::write(owner.root.join(dir).join("file"), "private").unwrap();
    }
    let secret = owner.root.join(".env");
    fs::write(&secret, "private").unwrap();
    std::os::unix::fs::symlink(&secret, owner.root.join("link")).unwrap();
    fs::hard_link(&secret, owner.root.join("hard")).unwrap();
    assert!(find(&owner, root, "private", true).hits.is_empty());
    assert!(find(&owner, root, ".env", false).hits.is_empty());
    fs::write(owner.root.join("many.txt"), "once\n".repeat(HITS + 1)).unwrap();
    let results = find(&owner, root, "once", true);
    assert!(results.partial);
    assert_eq!(results.hits.len(), HITS);
    let cancelled = scan(&owner, root, "once", true, &AtomicBool::new(true), CONTENT).unwrap();
    assert_eq!(cancelled.files, 0);
}
