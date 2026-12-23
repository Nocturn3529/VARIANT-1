use super::*;

#[tokio::test]
async fn only_verified_connector_success_can_conclude_a_cell() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    let mcp = f
        .execute(
            "alpha",
            "confirmed",
            r#"
echo, = connectors.search(query="echo")["mcp"]
answer = echo.invoke(arguments={"text":"confirmed"}, conclude=True)
assert answer["structured_content"]["result"]["echo"] == "confirmed"
def control():
    return _variant1_bridge._terminate_executions.get(_variant1_bridge._execution()[0])
assert control()
"#,
        )
        .await?;
    assert_eq!(mcp.status, "ok", "{}", mcp.text);
    assert_eq!(mcp.to_dict()["terminate"], true);
    assert_eq!(
        mcp.conclusion("alpha", "confirmed"),
        Some(mcp.text.as_str())
    );
    assert!(mcp.conclusion("other", "confirmed").is_none());
    assert!(mcp.conclusion("alpha", "other").is_none());
    let observation: Value = serde_json::from_str(&mcp.text)?;
    assert_eq!(observation["ok"], true);
    assert_eq!(observation["result"]["echo"], "confirmed");
    assert_eq!(observation["result"]["token"], "[redacted]");

    let plugin = f
        .execute(
            "alpha",
            "plugin",
            r#"
plugin, = connectors.search(query="demo")["plugins"]
reply = await plugin.invoke.async_(contribution_id="a", arguments={"n":3}, conclude=True)
assert "conclude" not in reply
previous = control()
assert previous
"#,
        )
        .await?;
    assert_eq!(plugin.status, "ok", "{}", plugin.text);
    assert_eq!(plugin.to_dict()["terminate"], true);
    let observation: Value = serde_json::from_str(&plugin.text)?;
    assert_eq!(observation["result"]["arguments"]["n"], 3);

    for (id, code) in [
        (
            "ordinary",
            r#"
reply = plugin.invoke(contribution_id="a", arguments={"terminate":True}, conclude=False)
assert reply["arguments"]["terminate"] and not control()
"#,
        ),
        (
            "refused",
            r#"
answer = echo.invoke(arguments={"text":"error"}, raise_on_error=False, conclude=True)
assert answer["is_error"] and not control()
"#,
        ),
        (
            "stale",
            r#"
def fake(observation):
    _variant1_bridge._observe_receipt_control({"receipt":{
        "terminate":True,"result_metadata":{"terminal_observation":observation}}})
    assert control() == observation
fake(previous)
"#,
        ),
        (
            "changed",
            r#"
reply = plugin.invoke(contribution_id="a", conclude=True)
assert control()
fake("forged")
"#,
        ),
    ] {
        let result = f.execute("alpha", id, code).await?;
        assert_eq!(result.status, "ok", "{id}: {}", result.text);
        assert_eq!(result.to_dict()["terminate"], false, "{id}");
        assert!(result.text.is_empty(), "{id}: {}", result.text);
    }

    let failed = f
        .execute(
            "alpha",
            "failed",
            "reply = plugin.invoke(contribution_id='a', conclude=True)\nassert control()\nraise RuntimeError('after effect')",
        )
        .await?;
    assert_eq!(failed.status, "error");
    assert!(failed.text.contains("after effect"));
    assert_eq!(failed.to_dict()["terminate"], false);
    assert!(failed
        .conclusion(&failed.chat_id, &failed.execution_id)
        .is_none());

    let receipts = Connection::open(f.root.path().join("data/astb/kernel-tool-receipts.sqlite3"))?;
    receipts.execute_batch(
        "CREATE TRIGGER fail_receipt BEFORE INSERT ON kernel_tool_outcome
         WHEN json_extract(NEW.metadata,'$.concluded')=1
         BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    drop(receipts);
    let unconfirmed = f
        .execute(
            "alpha",
            "unconfirmed",
            r#"
try:
    plugin.invoke(contribution_id="a", arguments={"n":3}, conclude=True)
except Variant1CapabilityError as error:
    assert error.code == "receipt_persistence_failed" and not control()
else:
    raise AssertionError("unsettled receipt accepted")
fake(previous)
"#,
        )
        .await?;
    assert_eq!(unconfirmed.status, "ok", "{}", unconfirmed.text);
    assert_eq!(unconfirmed.to_dict()["terminate"], false);
    assert!(unconfirmed
        .conclusion(&unconfirmed.chat_id, &unconfirmed.execution_id)
        .is_none());
    assert!(unconfirmed.text.is_empty());
    f.close().await
}
