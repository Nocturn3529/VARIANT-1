use super::*;

#[test]
fn clean_workspaces_age_out_by_access_without_losing_hidden_drafts() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let root = dir.path().canonicalize().unwrap();
    #[cfg(windows)]
    let root = dir.path().to_owned();
    std::fs::write(root.join("notes.txt"), "on disk").unwrap();
    let owner = |id: &str| Owner {
        chat: id.to_owned(),
        root: root.clone(),
    };
    let mut files = Files::default();
    let a = owner("a");
    let b = owner("b");
    for id in [&a, &b] {
        let state = files.visit(id);
        assert!(state.current().is_none());
        for action in [Action::Refresh, Action::Open(0)] {
            let task = state.request(action).unwrap();
            state.complete(task.run(&id.root));
        }
        assert_eq!(state.current().unwrap().draft, "on disk");
        if id == &a {
            state.tabs[0].draft = "unsaved".into();
            assert!(state.request(Action::Select(None)).is_none());
        }
    }
    let same_chat_other_root = Owner {
        root: root.join("other"),
        ..a.clone()
    };
    files.visit(&same_chat_other_root);
    for i in 0..RECENT_WORKSPACES * 2 {
        files.visit(&owner(&i.to_string()));
        // A read of the active workspace refreshes its age.
        assert_eq!(files.workspace(&b).current().unwrap().draft, "on disk");
    }
    assert!(!files.workspaces.contains_key(&same_chat_other_root));
    assert_eq!(files.workspaces.len(), RECENT_WORKSPACES + 1);
    assert_eq!(files.dirty_count(), 1);
    let state = files.workspace(&a);
    assert!(state.current().is_none());
    assert!(state.request(Action::Select(Some(0))).is_none());
    assert_eq!(state.current().unwrap().draft, "unsaved");
    files.start(&a, Action::Close);
    assert!(files.workspace(&a).confirming);
    files.start(&a, Action::Discard);
    for i in 0..RECENT_WORKSPACES {
        files.visit(&owner(&i.to_string()));
    }
    assert!(!files.workspaces.contains_key(&a));
    assert_eq!(files.workspaces.len(), RECENT_WORKSPACES);
    assert_eq!(
        std::fs::read_to_string(root.join("notes.txt")).unwrap(),
        "on disk"
    );
}

#[test]
fn pending_completion_stays_bound_to_the_original_workspace_under_pressure() {
    let mut files = Files::default();
    let owner = |i: usize| Owner {
        chat: i.to_string(),
        root: PathBuf::from("project"),
    };
    let first = owner(0);
    files.visit(&first).tree.filter = Some("notes".into());
    let (tx, rx) = channel();
    files.pending = Some(Pending {
        owner: first.clone(),
        rx,
    });
    for i in 1..=RECENT_WORKSPACES * 2 {
        files.workspace(&owner(i));
    }
    assert!(files.locked("0") && files.workspaces.contains_key(&first));
    assert_eq!(files.workspaces.len(), RECENT_WORKSPACES + 1);
    let state = files.workspace(&first);
    assert_eq!(state.tree.filter.as_deref(), Some("notes"));
    tx.send(Err(Error::other("read failed"))).unwrap();
    files.poll();
    assert!(!files.locked("0"));
    assert_eq!(
        files.workspace(&first).error.as_deref(),
        Some("read failed")
    );
    let last = owner(RECENT_WORKSPACES * 2);
    assert!(files.workspaces[&last].error.is_none());
    files.forget_project("0");
    assert!(!files.workspaces.contains_key(&first) && !files.recent.contains(&first));
}
