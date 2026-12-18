use serde_json::{json, Value};
use std::sync::LazyLock;

pub(crate) static ROOT: LazyLock<Value> = LazyLock::new(|| {
    json!([
        {"name":"list","effect_class":"read","signature":"list(kind=None, include_tombstoned=None, limit=None)",
         "description":"List versioned artifacts as bound handles in this work scope.",
         "params":{"kind":{"type":"string"},"include_tombstoned":{"type":"boolean"},"limit":{"type":"integer","minimum":1,"maximum":200}}},
        {"name":"get","effect_class":"read","signature":"get(artifact_id)",
         "description":"Acquire a current handle for a versioned artifact.",
         "params":{"artifact_id":{"type":"string","required":true}}},
        {"name":"create","effect_class":"write","signature":"create(title, specification, kind=None, metadata=None, alias=None, idempotency_key=None)",
         "description":"Create a versioned artifact with an immutable source specification and return its bound handle.",
         "params":{"title":{"type":"string","required":true},"specification":{"type":"object","required":true},
                   "kind":{"type":"string"},"metadata":{"type":"object"},"alias":{"type":"string"},"idempotency_key":{"type":"string"}}}
    ])
});

pub(super) static METHODS: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "schema":"variant1.remote-handle-methods.v1","items":[
            {"name":"refresh","description":"Reconnect to the current artifact version.","params":[],"returns":"artifact"},
            {"name":"inspect","description":"Inspect the current or selected immutable source revision and evidence.",
             "params":[{"name":"revision","type":"integer","required":false}],"returns":"dict"},
            {"name":"history","description":"List immutable source revisions, newest first.",
             "params":[{"name":"limit","type":"integer","required":false}],"returns":"list"},
            {"name":"revise","description":"Append a source revision and return a new handle.",
             "params":[{"name":"specification","type":"object","required":true},{"name":"metadata","type":"object","required":false},
                       {"name":"idempotency_key","type":"string","required":false}],"returns":"artifact"},
            {"name":"set_alias","description":"Point a scope-local alias at an exact revision, checking the alias version.",
             "params":[{"name":"alias","type":"string","required":true},{"name":"revision","type":"integer","required":false},
                       {"name":"expected_alias_version","type":"integer","required":false}],"returns":"dict"},
            {"name":"export","description":"Export an existing rendered format to a verified local file.",
             "params":[{"name":"destination","type":"string","required":true},{"name":"format","type":"string","required":false},
                       {"name":"revision","type":"integer","required":false},{"name":"overwrite","type":"boolean","required":false}],"returns":"dict"}
        ]
    })
});
