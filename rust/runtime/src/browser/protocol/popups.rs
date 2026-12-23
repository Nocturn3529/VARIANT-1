use super::*;

fn fixture() -> Events {
    Events {
        context: "owner".into(),
        contexts: HashSet::from(["owner".into(), "foreign".into()]),
        ..Events::default()
    }
}

fn create(events: &mut Events, context: &str, id: &str, opener: &str, url: &str) -> Result<()> {
    let frame = format!("frame-{id}");
    events.register(
        context,
        &json!({"type":"Frame","guid":frame,"initializer":{"url":url}}),
        false,
    )?;
    events.register(
        context,
        &json!({"type":"Page","guid":id,"initializer":{
            "mainFrame":{"guid":frame},"opener":{"guid":opener},"isClosed":false
        }}),
        false,
    )
}

#[test]
fn only_live_assigned_openers_in_the_bound_context_introduce_popups() -> Result<()> {
    let mut e = fixture();
    create(&mut e, "owner", "root", "", "about:blank")?;
    create(&mut e, "owner", "initial", "", "about:blank")?;
    create(&mut e, "owner", "stray", "initial", "about:blank")?;
    create(&mut e, "foreign", "other", "root", "about:blank")?;
    create(&mut e, "owner", "reverse", "other", "about:blank")?;
    create(&mut e, "owner", "child", "root", "about:blank")?;
    create(&mut e, "owner", "grandchild", "child", "about:blank")?;
    let mut assigned = HashSet::new();
    assert!(e.next_popup(&assigned, true).is_none());
    assigned.insert("root".to_owned());
    assigned.insert("other".to_owned());
    assert_eq!(
        e.next_popup(&assigned, true),
        Some(("child".into(), "root".into()))
    );
    assigned.insert("child".to_owned());
    assert_eq!(
        e.next_popup(&assigned, true),
        Some(("grandchild".into(), "child".into()))
    );
    e.disposed("child");
    create(&mut e, "owner", "child", "", "about:blank")?;
    assert!(e.next_popup(&assigned, true).is_none());
    Ok(())
}

#[test]
fn unbound_closed_and_forbidden_pages_cannot_supply_handles() -> Result<()> {
    let mut e = fixture();
    e.context.clear();
    create(&mut e, "owner", "root", "", "about:blank")?;
    create(&mut e, "owner", "preexisting", "root", "about:blank")?;
    e.context = "owner".into();
    let assigned = HashSet::from(["root".to_owned()]);
    create(&mut e, "owner", "file", "root", "file:///synthetic")?;
    create(&mut e, "owner", "opaque", "root", "data:text/plain,hidden")?;
    create(
        &mut e,
        "owner",
        "remote",
        "root",
        "https://example.invalid/",
    )?;
    assert!(e.next_popup(&assigned, true).is_none());
    assert_eq!(
        e.next_popup(&assigned, false),
        Some(("remote".into(), "root".into()))
    );
    e.navigate("frame-remote", &json!({"url":"http://127.0.0.1/"}))?;
    assert_eq!(
        e.next_popup(&assigned, true),
        Some(("remote".into(), "root".into()))
    );
    e.disposed("owner");
    assert!(e.next_popup(&assigned, true).is_none());
    Ok(())
}
