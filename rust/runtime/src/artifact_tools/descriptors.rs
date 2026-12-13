use serde_json::{json, Value};
use std::sync::LazyLock;

pub(super) static ARTIFACTS: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "alias":"artifacts", "category_id":"build",
        "description":"Read and export artifact bytes, downloads and screenshots granted to this chat.",
        "effect_class":"write", "schema_revision":"variant1.artifacts-seed.v3",
        "handler_revision":"variant1.rust.artifact-blobs.v1",
        "methods":[
            {
                "name":"blobs", "signature":"blobs(limit=None, kind=None)", "effect_class":"read",
                "description":"Return this chat's most recent artifact blobs as handles, optionally filtered by kind.",
                "params":{"limit":{"type":"integer","minimum":1,"maximum":200},"kind":{"type":"string"}}
            },
            {
                "name":"blob", "signature":"blob(ref)", "effect_class":"read",
                "description":"Bind a granted artifact ref to a handle with metadata, read_bytes() and save(path).",
                "params":{"ref":{"type":"string","required":true}}
            },
            {
                "name":"manifest", "signature":"manifest(limit=None, after_ref=None, verify=None)", "effect_class":"read",
                "description":"Page through distinct granted refs with SHA-256 digests. Set verify=True to check stored bytes.",
                "params":{"limit":{"type":"integer","minimum":1,"maximum":500},"after_ref":{"type":"string"},"verify":{"type":"boolean"}}
            },
            {
                "name":"read_text", "signature":"read_text(ref, max_chars=None)", "effect_class":"read",
                "description":"Read a bounded UTF-8 projection with the original byte count and a truncation flag.",
                "params":{"ref":{"type":"string","required":true},"max_chars":{"type":"integer","minimum":1,"maximum":100000}}
            },
            {
                "name":"read_bytes", "signature":"read_bytes(ref, max_bytes=None)", "effect_class":"read",
                "description":"Read complete Python bytes, up to 4 MiB by default. Use save(ref, path) for larger files.",
                "params":{"ref":{"type":"string","required":true},"max_bytes":{"type":"integer","minimum":1,"maximum":16777216}}
            },
            {
                "name":"save", "signature":"save(ref, path, overwrite=None)", "effect_class":"write",
                "description":"Save exact bytes and return a verified export receipt. Replacing an existing file requires overwrite=True.",
                "params":{"ref":{"type":"string","required":true},"path":{"type":"string","required":true},"overwrite":{"type":"boolean"}}
            }
        ]
    })
});

pub(super) static BLOB_METHODS: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "schema":"variant1.remote-handle-methods.v1",
        "items":[
            {"name":"save","description":"Save original bytes and a verified export result. Use result.receipt.save(path) for the JSON receipt.",
             "params":[{"name":"path","type":"str","required":true},{"name":"overwrite","type":"bool","required":false,"default":false}],
             "returns":"object"},
            {"name":"read_bytes","description":"Read complete Python bytes. Use save(path) for larger files.",
             "params":[{"name":"max_bytes","type":"int","required":false,"default":4194304}],"returns":"bytes"}
        ]
    })
});
