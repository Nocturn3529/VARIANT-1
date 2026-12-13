use crate::commands::run_command_descriptor;
use serde_json::{json, Value};

fn seed(alias: &str, signature: &str, desc: &str, params: Value) -> Value {
    json!({
        "alias":alias, "category_id":"build", "signature":signature,
        "description":desc, "params":params,"effect_class":"read",
    })
}

pub fn build() -> Vec<Value> {
    let mut command = run_command_descriptor();
    command["category_id"] = json!("build");
    let mut patch=seed("apply_patch","apply_patch(changes=None, change=None, path=None, action=None, content=None, find=None, replace=None, count=None, expected_matches=None)",
        "Apply an approved file patch. Each operation creates, writes, replaces or deletes a file.",
        json!({
            "changes":{"type":"array","items":{"type":"object"}}, "change":{"type":"object"},
            "path":{"type":"string"}, "action":{"type":"string","enum":["create","write","replace","delete"]},
            "content":{"type":"string"}, "find":{"type":"string"}, "replace":{"type":"string"},
            "count":{"type":"int","minimum":0},"expected_matches":{"type":"int","minimum":1},
        }));
    patch["effect_class"] = json!("external_side_effect");
    vec![
        seed("read_file","read_file(path, offset=None, limit=None)",
            "Read an exact text file. Provide a one-based offset or line limit for a typed window.",
            json!({
                "path":{"type":"string","required":true}, "offset":{"type":"int","minimum":1},
                "limit":{"type":"int","minimum":1},
            })),
        seed("glob","glob(path=None, pattern=None)","List a directory or find matching filenames.",
            json!({"path":{"type":"string"},"pattern":{"type":"string"}})),
        seed("grep","grep(pattern, path=None, pattern_mode='auto', case_sensitive=False, glob=None, max_file_bytes=None, limit=None)",
            "Search file contents using literal text or a regular expression.", json!({
                "path":{"type":"string"}, "pattern":{"type":"string","required":true},
                "pattern_mode":{"type":"string","default":"auto","enum":["auto","regex","literal"]},
                "case_sensitive":{"type":"boolean","default":false},"glob":{"type":"string"},
                "max_file_bytes":{"type":"int","minimum":1,"maximum":67108864},"limit":{"type":"int"},
            })),
        patch, command,
    ]
}
