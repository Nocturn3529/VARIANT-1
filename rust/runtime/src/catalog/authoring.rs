use serde_json::{json, Value};

pub(super) fn write_method(name: &str) -> bool {
    matches!(
        name,
        "mutate" | "synthesize" | "propose" | "validate" | "test" | "activate" | "propose_activate"
    )
}

pub(super) fn controls() -> Vec<Value> {
    let slot = json!({"type":"string","required":true});
    let text = json!({"type":"string","required":true});
    let draft = json!({"draft_id":text});
    let revision = json!({"type":"integer","required":false});
    let tests = json!({"type":"array","required":false,"maxItems":20,"items":{"type":"object","additionalProperties":true}});
    let invoke = json!({"type":"object","required":false});
    let propose = json!({
        "kind":{"type":"string","required":true,"enum":["mutate","method","create","revise"]},
        "slot":slot,"alias":text,"purpose":text,"schema":{"type":"object","required":true},"source":text,
        "tests":tests,"parent":{"type":"string","required":false}
    });
    let mut activate = propose.clone();
    activate["invoke"] = invoke.clone();
    let mut synthesize = activate.clone();
    let fields = synthesize.as_object_mut().unwrap();
    fields.remove("kind");
    fields.remove("parent");
    [
        ("mutation_status","Inspect active versions, drafts and invocation observations.",json!({"limit":{"type":"integer","required":false,"minimum":1,"maximum":100}})),
        ("mutate","Replace one direct seed or revise a synthesized tool in this chat.",json!({"slot":slot,"source":text,"tests":tests,"purpose":{"type":"string","required":false},"invoke":invoke})),
        ("synthesize","Register a session tool in a vacant slot.",synthesize),
        ("propose","Create a session-local draft.",propose),
        ("validate","Check the syntax and arguments of a draft.",draft),
        ("test","Run a draft with mocked proxy results.",json!({"draft_id":text,"cases":tests})),
        ("activate","Activate a checked draft.",json!({"draft_id":text,"expected_mount_revision":revision})),
        ("propose_activate","Check and activate a session-local draft.",activate),
        ("rollback","Select the previous or a specific version of a slot.",json!({"slot":slot,"to_version":revision,"expected_mount_revision":revision})),
        ("reset","Reset a slot to its baseline.",json!({"slot":slot,"expected_mount_revision":revision})),
        ("reset_all","Reset all session overlays.",json!({})),
    ].into_iter().map(|(name,description,params)| {
        let mut method = json!({
            "name":name,"description":description,"params":params,"effect_class":if name=="mutation_status"{"read"}else{"write"}
        });
        let signature = match name {
            "mutate" => "mutate(slot, source, tests=None, purpose=None, invoke=None)",
            "synthesize" => "synthesize(slot, alias, purpose, schema, source, tests=None, invoke=None)",
            "propose" => "propose(kind, slot, alias, purpose, schema, source, tests=None, parent=None)",
            "propose_activate" => "propose_activate(kind, slot, alias, purpose, schema, source, tests=None, parent=None, invoke=None)",
            "rollback" => "rollback(slot, to_version=None, expected_mount_revision=None)",
            _ => return method,
        };
        method["signature"] = signature.into();
        method
    }).collect()
}
