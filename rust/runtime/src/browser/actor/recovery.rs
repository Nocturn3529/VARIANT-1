use super::*;

fn command(action: &str, id: &str) -> Value {
    json!({"owner_chat_id":"chat","run_id":"run","action":action,"tab_id":id})
}

fn failure(id: u64, name: &str) -> Value {
    json!({"id":id,"error":{"error":{"name":name,"message":"private page details"}},"log":[]})
}

async fn fixture(next: Vec<Value>) -> Result<(Tabs, Wire)> {
    let mut frames = vec![json!({"id":1}), json!({"id":2})];
    for (id, page) in [(3, "one"), (6, "two")] {
        let frame = format!("frame-{page}");
        frames.extend([
            json!({"guid":"context","method":"__create__","params":{
                "guid":frame,"type":"Frame","initializer":{"url":"about:blank"}}}),
            json!({"guid":"context","method":"__create__","params":{
                "guid":page,"type":"Page","initializer":{"mainFrame":{"guid":frame}}}}),
            json!({"id":id,"result":{"page":{"guid":page}}}),
            json!({"id":id+1,"result":{}}),
            json!({"id":id+2,"result":{"value":page}}),
        ]);
    }
    frames.extend(next);
    let options = json!({"mode":"managed","headed":false});
    let mut wire = Wire::new(Driver::scripted(frames)?, &options, true);
    wire.event(json!({"guid":"browser","method":"__create__","params":{
        "type":"BrowserContext","guid":"context","initializer":{}}}))
        .await?;
    wire.bind("context".into()).await?;
    let mut tabs = Tabs::new("chat".into(), options);
    for page in ["one", "two"] {
        let mut open = command("new_page", page);
        open["url"] = "about:blank".into();
        let reply = page_command(&mut tabs, &mut wire, &open).await?;
        assert_eq!(reply["ok"], true);
    }
    Ok((tabs, wire))
}

async fn inventory(tabs: &mut Tabs, wire: &mut Wire) -> Result<Value> {
    let cmd = json!({"owner_chat_id":"chat","run_id":"run","action":"tabs"});
    Ok(page_command(tabs, wire, &cmd).await?["tabs"].take())
}

#[tokio::test]
async fn navigation_failure_preserves_live_tabs_without_repeating_the_request() -> Result<()> {
    let (mut tabs, mut wire) =
        fixture(vec![failure(9, "TimeoutError"), failure(10, "Error")]).await?;
    let before = inventory(&mut tabs, &mut wire).await?;
    assert_eq!(before.as_array().unwrap().len(), 2);
    wire.collect_downloads(true);
    for action in ["navigate", "reload"] {
        wire.prepare_downloads(true);
        let mut cmd = command(action, "one");
        if action == "navigate" {
            cmd["url"] = "http://127.0.0.1:1/slow".into();
        } else {
            cmd["document_epoch"] = before[0]["document_epoch"].clone();
        }
        let reply = page_command(&mut tabs, &mut wire, &cmd).await?;
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["code"], "UNCONFIRMED");
        assert_eq!(reply["phase"], "action");
        assert!(!reply.to_string().contains("private page details"));
        assert_eq!(inventory(&mut tabs, &mut wire).await?, before);
        assert!(wire.take_downloads("chat", "one").is_empty());
    }
    let sent = wire.driver.sent.as_ref().unwrap();
    assert_eq!(sent.len(), 10);
    assert_eq!(sent[8]["method"], "goto");
    assert_eq!(sent[9]["method"], "reload");
    Ok(())
}

#[tokio::test]
async fn replacing_or_closing_a_document_during_read_spares_other_tabs() -> Result<()> {
    let (mut tabs, mut wire) = fixture(vec![
        json!({"guid":"frame-one","method":"navigated","params":{
            "url":"about:blank","newDocument":{}}}),
        failure(9, "Error"),
        json!({"guid":"one","method":"close","params":{}}),
        failure(10, "TargetClosedError"),
    ])
    .await?;
    let before = inventory(&mut tabs, &mut wire).await?;
    for closed in [false, true] {
        let read = command("read", "one");
        let reply = page_command(&mut tabs, &mut wire, &read).await?;
        assert_eq!(reply["code"], "STALE_ELEMENT_REFERENCE");
        assert!(reply.get("text").is_none());
        let after = inventory(&mut tabs, &mut wire).await?;
        if closed {
            assert_eq!(after, json!([before[1]]));
        } else {
            assert_ne!(after[0]["document_epoch"], before[0]["document_epoch"]);
            assert_eq!(after[0]["title"], "");
            assert_eq!(after[1], before[1]);
        }
    }
    assert_eq!(wire.driver.sent.as_ref().unwrap().len(), 10);
    Ok(())
}

#[tokio::test]
async fn failed_preflight_and_uncertain_input_expire_the_handle_without_retry() -> Result<()> {
    let view = json!({"text":"button","elements":[{"name":"button","disabled":false}]});
    for dispatched in [false, true] {
        let mut frames = vec![
            json!({"id":9,"result":{"handle":{"guid":"nodes"}}}),
            json!({"id":10,"result":{"value":{"s":view.to_string()}}}),
            json!({"guid":"frame-one","method":"__create__","params":{
                "type":"ElementHandle","guid":"button","initializer":{}}}),
            json!({"id":11,"result":{"properties":[{"name":"0","value":{"guid":"button"}}]}}),
            json!({"id":12}),
            json!({"id":13,"result":{"value":"one"}}),
        ];
        if dispatched {
            frames.push(json!({"id":14,"result":{"value":{"b":true}}}));
            frames.push(failure(15, "Error"));
        } else {
            frames.push(failure(14, "Error"));
        }
        let (mut tabs, mut wire) = fixture(frames).await?;
        let view = page_command(&mut tabs, &mut wire, &command("read", "one")).await?;
        let mut click = command("click", "one");
        click["target"] = view["elements"][0]["ref"].clone();
        click["document_epoch"] = view["target"]["document_epoch"].clone();
        let reply = page_command(&mut tabs, &mut wire, &click).await?;
        if dispatched {
            assert_eq!(reply["code"], "UNCONFIRMED");
            assert!(reply.get("input_sent").is_none());
        } else {
            assert_eq!(reply["code"], "STALE_ELEMENT_REFERENCE");
        }
        let stale = page_command(&mut tabs, &mut wire, &click).await?;
        assert_eq!(stale["code"], "STALE_ELEMENT_REFERENCE");
        let clicks = wire
            .driver
            .sent
            .as_ref()
            .unwrap()
            .iter()
            .filter(|row| row["method"] == "click")
            .count();
        assert_eq!(clicks, usize::from(dispatched));
        assert_eq!(
            inventory(&mut tabs, &mut wire)
                .await?
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_download_in_flight_prevents_reusing_an_uncertain_navigation() -> Result<()> {
    let (mut tabs, mut wire) = fixture(vec![
        json!({"guid":"context","method":"__create__","params":{
            "type":"Artifact","guid":"pending","initializer":{}}}),
        json!({"guid":"one","method":"download","params":{"artifact":{"guid":"pending"}}}),
        failure(9, "TimeoutError"),
    ])
    .await?;
    wire.collect_downloads(true);
    wire.prepare_downloads(true);
    let mut nav = command("navigate", "one");
    nav["url"] = "about:blank".into();
    assert!(page_command(&mut tabs, &mut wire, &nav).await.is_err());
    assert_eq!(wire.driver.sent.as_ref().unwrap().len(), 9);
    Ok(())
}

#[tokio::test]
async fn missing_malformed_or_foreign_replies_cannot_recover_a_session() -> Result<()> {
    let mut mixed = failure(9, "TimeoutError");
    mixed["result"] = json!({});
    for frames in [
        vec![],
        vec![mixed],
        vec![failure(10, "TimeoutError")],
        vec![failure(9, "ProtocolError")],
        vec![
            json!({"guid":"context","method":"close","params":{}}),
            failure(9, "TargetClosedError"),
        ],
    ] {
        let (mut tabs, mut wire) = fixture(frames).await?;
        let mut nav = command("navigate", "one");
        nav["url"] = "about:blank".into();
        assert!(page_command(&mut tabs, &mut wire, &nav).await.is_err());
        assert_eq!(wire.driver.sent.as_ref().unwrap().len(), 9);
    }
    Ok(())
}

#[test]
fn a_new_branch_cannot_inherit_the_original_scope() {
    let pins = json!({"chat_id":"chat","branch_id":"a","workspace_revision":1});
    let mut current = pins.clone();
    current["run_id"] = "next".into();
    assert!(authorized(&pins, &current));
    for key in ["chat_id", "branch_id", "workspace_revision"] {
        let mut changed = current.clone();
        changed[key] = if key == "workspace_revision" {
            2.into()
        } else {
            "other".into()
        };
        assert!(!authorized(&pins, &changed));
        assert!(authorized(&pins, &current));
    }
}
