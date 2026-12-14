use super::*;

#[tokio::test]
async fn controls_are_bound_to_a_single_manager_configuration_and_dispatch() -> Result<()> {
    let fixture = Fixture::new("docker")?;
    let manager = fixture.manager()?;
    let base = format!("http://{}", fixture.addr);
    let snapshot = manager.controls();
    assert_eq!(snapshot["allowed_actions"], json!(["check", "start"]));
    assert!(manager.review("check", &format!("{base}/wrong")).is_err());
    assert!(manager.review("stop", &base).is_err());
    let (control, _) = manager.review("start", &base)?;
    assert!(fixture.manager()?.apply(control).await.is_err());
    let (control, _) = manager.review("start", &base)?;
    manager.configure(&json!({"provider":"disabled"}))?;
    assert_eq!(manager.controls()["allowed_actions"], json!([]));
    manager.configure(&fixture.cfg)?;
    assert!(manager.apply(control).await.is_err());
    let (stale, _) = manager.review("start", &base)?;
    let (check, _) = manager.review("check", &base)?;
    let responder = serve(fixture.addr).await?;
    assert_eq!(manager.apply(check).await?["ready"], true);
    responder.abort();
    let _ = responder.await;
    assert!(manager.apply(stale).await.is_err());
    assert!(manager.review("start", &base).is_err());
    assert!(!fixture.dir.join("calls").exists());
    Ok(())
}

#[tokio::test]
async fn a_replaced_record_cannot_change_which_container_is_started() -> Result<()> {
    let fixture = Fixture::new("docker")?;
    let manager = fixture.manager()?;
    let base = format!("http://{}", fixture.addr);
    let (start, _) = manager.review("start", &base)?;
    fs::create_dir_all(fixture.proof().parent().unwrap())?;
    fs::write(fixture.proof(), "a".repeat(64))?;
    assert!(manager.apply(start).await.is_err());
    assert!(!fixture.dir.join("calls").exists());
    Ok(())
}

#[tokio::test]
async fn approved_controls_can_run_then_stop_only_the_checked_fixture() -> Result<()> {
    let fixture = Fixture::new("docker")?;
    let manager = fixture.manager()?;
    let base = format!("http://{}", fixture.addr);
    let (control, review) = manager.review("start", &base)?;
    assert_eq!(
        review["docker_image"],
        fixture.cfg["searxng"]["docker_image"]
    );
    assert_eq!(review["runtime"], "docker");
    let active = manager.clone();
    let pending = tokio::spawn(async move { active.apply(control).await });
    fixture.wait_launch().await?;
    let responder = serve(fixture.addr).await?;
    let view = pending.await??;
    assert_eq!(view["allowed_actions"], json!(["check", "stop"]));
    assert_eq!(fixture.calls("run").len(), 1);
    let (stop, _) = manager.review("stop", &base)?;
    assert_eq!(manager.apply(stop).await?["owned"], false);
    assert_eq!(fixture.calls("stop").len(), 1);
    responder.abort();
    let _ = responder.await;
    Ok(())
}
