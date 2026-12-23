use super::*;
pub const REPO: &str = "fixture/Granite-GGUF";
pub const PART1: &str = "Granite-Q4-00001-of-00002.gguf";
pub const PART2: &str = "Granite-Q4-00002-of-00002.gguf";
pub const VISION: &str = "mmproj-f16.gguf";

pub fn capability() -> Value {
    json!({"schema":"variant1.hub.v1","origin":ORIGIN,"saved_key_available":true,"credential_revision":"e".repeat(64)})
}

pub fn search() -> Value {
    json!({"items":[{"repo":REPO,"downloads":23,"likes":7,"updated":"","gated":false}]})
}

pub fn listing() -> Value {
    json!({"repo":REPO,"revision":"a".repeat(40),"catalog_id":"b".repeat(64),"remaining_ms":300000,
    "files":[
      {"path":PART1,"bytes":805306368,"sha256":"c".repeat(64),"projector":false},
      {"path":PART2,"bytes":268435456,"sha256":"d".repeat(64),"projector":false},
      {"path":VISION,"bytes":134217728,"sha256":"","projector":true}
    ],
    "variants":[
      {"label":"Granite-Q4","paths":[PART1,PART2],"bytes":1073741824,"complete":true,"projector":false},
      {"label":VISION,"paths":[VISION],"bytes":134217728,"complete":true,"projector":true}
    ]})
}

pub fn job(request: &Value) -> Value {
    json!({"id":format!("download_{}","7".repeat(32)),"request_id":request,
          "repo":REPO,"revision":"a".repeat(40),"paths":[PART1,PART2,VISION],"total_bytes":1207959552,
          "done_bytes":0,"phase":"downloading","status":"running"})
}

pub fn reply(command: &Value) -> Value {
    let action = &command["action"];
    let key = &command["request_id"];
    let op = action["operation"].as_str().unwrap();
    let (kind, result) = if command["type"] == "local-models:review" {
        let manifest = if op == "download" {
            json!({"files":listing()["files"],"total_bytes":1207959552})
        } else {
            Value::Null
        };
        let proof = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        (
            "review",
            json!({"action":action,"review_id":proof,"remaining_ms":120000,"manifest":manifest}),
        )
    } else {
        assert_eq!(command["type"], "local-models:confirm");
        let approved = command["approved"].as_bool().unwrap();
        let output = if !approved {
            Value::Null
        } else {
            match op {
                "search" => search(),
                "files" => listing(),
                "download" => job(key),
                "cancel" => json!({"cancelled":true}),
                _ => panic!("Unexpected hub command"),
            }
        };
        (
            "confirm",
            json!({"review_id":command["review_id"],"operation":op,"approved":approved,"output":output}),
        )
    };
    json!({"type":"local-models:result","operation":kind,"request_id":key,"ok":true,"result":result})
}
