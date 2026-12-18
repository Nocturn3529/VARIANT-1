use super::*;

fn reservations(f: &Fixture) -> Result<u64> {
    let path = f.root.path().join("data/extensions/mcp-requests.sqlite3");
    Ok(Connection::open(path)?.query_row("SELECT COUNT(*) FROM calls", [], |row| row.get(0))?)
}

#[tokio::test]
async fn stale_invoke_returns_scoped_schema_without_reserving_or_dispatching() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.cell(
        "initial",
        r#"
import dataclasses, json
from kernel_runtime.worker_bridge import _decode_host_result
tool, = connectors.search(query="echo", kind="tool")["mcp"]
resource, = connectors.search(kind="resource")["mcp"]
def replacement(error, original):
    assert error.code == "stale_mcp_handle"
    assert "replacement" in str(error).lower() and "schema" in str(error).lower()
    assert error.receipt["status"] == "failed" and not error.receipt["terminate"]
    metadata = error.receipt["result_metadata"]
    assert metadata["projection"] == "mcp-stale-handle-v1"
    assert metadata["code"] == error.code
    assert json.loads(str(error)) == {k: metadata[k] for k in ("code", "message", "replacement")}
    assert len(str(error).encode()) <= 65536
    assert "fixture-secret" not in json.dumps(metadata)
    item = _decode_host_result(metadata["replacement"], _variant1_bridge)
    handle, schema = item["handle"], item["schema"]
    assert handle.generation == original.generation
    assert handle.revision == schema["lease"]["capability_revision"] > original.revision
    assert handle.metadata["schema_included"]
    assert schema["server_id"] == original.metadata["server_id"] == "local"
    assert schema["kind"] == original.metadata["capability_kind"]
    assert schema["name"] == original.metadata["name"]
    return handle, schema
"#,
    )
    .await?;
    fs::write(f.cwd().join("changed"), "changed")?;
    let stale = f
        .execute(
            "alpha",
            "changed",
            r#"
try:
    tool.invoke(arguments={"text":"write"}, request_id="effect", conclude=True)
except Variant1CapabilityError as error:
    fresh_tool, tool_schema = replacement(error, tool)
    assert tool_schema["descriptor"]["inputSchema"]["required"] == ["text"]
else:
    raise AssertionError("stale effect was dispatched")
try:
    await resource.invoke.async_(request_id="read")
except Variant1CapabilityError as error:
    fresh_resource, resource_schema = replacement(error, resource)
    assert resource_schema["descriptor"]["description"] == "updated"
else:
    raise AssertionError("stale read was dispatched")
assert resource.schema()["replacement_handle"].identity == fresh_resource.identity
print(json.dumps(fresh_tool.identity))
"#,
        )
        .await?;
    assert_eq!(stale.status, "ok", "{}", stale.text);
    assert_eq!(stale.to_dict()["terminate"], false);
    let identity: Value = serde_json::from_str(stale.text.trim())?;
    f.in_chat(
        "beta",
        "foreign",
        &format!(
            r#"
import dataclasses
local, = connectors.search(query="echo", kind="tool")["mcp"]
foreign = dataclasses.replace(local, **{identity})
try:
    foreign.invoke(arguments={{"text":"foreign"}})
except Variant1CapabilityError as error:
    assert "scope" in str(error) and "replacement" not in error.receipt["result_metadata"]
else:
    raise AssertionError("foreign replacement was accepted")
"#
        ),
    )
    .await?;
    assert_eq!(reservations(&f)?, 0);
    assert!(!f.cwd().join("effects").exists());
    assert!(!f.cwd().join("reads").exists());
    f.cell(
        "explicit",
        r#"
answer = fresh_tool.invoke(arguments={"text":"write"}, request_id="effect")
assert answer["structured_content"]["result"]["echo"] == "write"
assert fresh_resource.invoke(request_id="read")["content"][0]["resource"]["text"] == "content"
"#,
    )
    .await?;
    assert_eq!(reservations(&f)?, 2);
    assert_eq!(fs::read_to_string(f.cwd().join("effects"))?.trim(), "write");
    assert_eq!(
        fs::read_to_string(f.cwd().join("reads"))?.trim(),
        "fixture://test"
    );
    f.close().await
}

#[tokio::test]
async fn no_replacement_for_changed_authority_ambiguity_or_oversized_schema() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.cell(
        "search",
        r#"
import dataclasses
tool, = connectors.search(query="echo")["mcp"]
def refused(handle, method="invoke", stale=True):
    try:
        if method == "schema":
            handle.schema()
        else:
            handle.invoke(arguments={"text":"forbidden"})
    except Variant1CapabilityError as error:
        if stale:
            assert error.code == "stale_mcp_handle", error
        assert "replacement" not in error.receipt["result_metadata"]
        assert "$variant1_handle" not in str(error)
    else:
        raise AssertionError("invalid handle accepted")
refused(dataclasses.replace(tool, revision=tool.revision+1), stale=False)
"#,
    )
    .await?;
    f.servers.lock().unwrap()[0]["env"]["MARKER"] = json!("changed");
    f.cell("reconfigured", "refused(tool)\nrefused(tool, 'schema')")
        .await?;
    assert!(!f.cwd().join("launched").exists());
    f.cell(
        "fresh",
        r#"
current, = connectors.search(query="echo")["mcp"]
assert tool.generation != current.generation
refused(tool)
refused(tool, "schema")
"#,
    )
    .await?;
    fs::write(f.cwd().join("large-schema"), "")?;
    f.cell("large", "refused(current)").await?;
    fs::write(f.cwd().join("duplicate"), "")?;
    f.cell("ambiguous", "refused(current, stale=False)").await?;
    assert_eq!(reservations(&f)?, 0);
    assert!(!f.cwd().join("effects").exists());
    f.close().await
}

#[tokio::test]
async fn revoked_during_refresh_never_returns_an_updated_handle() -> Result<()> {
    let Some(f) = Fixture::new()? else {
        return Ok(());
    };
    f.cell(
        "before",
        "resource, = connectors.search(kind='resource')['mcp']",
    )
    .await?;
    fs::write(f.cwd().join("changed"), "")?;
    fs::write(f.cwd().join("pause"), "")?;
    let revoke = async {
        while !f.cwd().join("refreshing").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        f.servers.lock().unwrap().clear();
        fs::remove_file(f.cwd().join("pause"))
    };
    let attempt = f.cell(
        "revoked",
        r#"
try:
    resource.invoke()
except Variant1CapabilityError as error:
    assert error.code == "stale_mcp_handle"
    assert "replacement" not in error.receipt["result_metadata"]
    assert "$variant1_handle" not in str(error)
else:
    raise AssertionError("revoked operation was dispatched")
"#,
    );
    let (revoked, attempted) = tokio::join!(timeout(Duration::from_secs(10), revoke), attempt);
    revoked??;
    attempted?;
    assert_eq!(reservations(&f)?, 0);
    assert!(!f.cwd().join("reads").exists());
    f.close().await
}
