use super::*;
use crate::local_models::hub::{Operation, fixture::*};
use std::time::{Duration, Instant};

fn data() -> Value {
    let directory = std::env::temp_dir()
        .join("models/user/huggingface")
        .join("7".repeat(24));
    let row = json!({"id":format!("local_{}","0".repeat(24)),"file_identity":"1".repeat(64),"path":directory.join(PART1),
        "name":"Granite","size_bytes":8,"mmproj":directory.join(VISION),"active":false,"managed_download":true,
        "removal_available":true,"source":{"repo":REPO,"revision":"a".repeat(40),"projector":VISION,"paths":[PART1,PART2,VISION]}});
    json!({"hub_review":capability(),"removal_review":"variant1.model-removal.v1","guarded_controls":true,
        "supported_actions":["search","files","cancel","download","delete"],"jobs":[],"installed":[row],
        "runtime":{"model":"","mmproj":"","switching":false}})
}

fn review(cmd: &Value) -> Value {
    let mut msg = reply(cmd);
    msg["result"]["manifest"] = json!({"files":[
        {"path":PART1,"bytes":8,"sha256":"","projector":false},
        {"path":PART2,"bytes":8,"sha256":"","projector":false},
        {"path":VISION,"bytes":8,"sha256":"","projector":true}
    ],"total_bytes":24,"metadata_file":"variant1-download.json","metadata_bytes":93});
    msg
}

#[test]
fn only_a_verified_inactive_download_can_be_removed() {
    let data = data();
    for (ptr, bad) in [
        ("/removal_review", json!(true)),
        ("/guarded_controls", json!(false)),
        ("/supported_actions/4", json!("set")),
        ("/runtime/model", data["installed"][0]["path"].clone()),
        ("/runtime/mmproj", data["installed"][0]["mmproj"].clone()),
        ("/runtime/switching", json!(true)),
        ("/installed/0/removal_available", json!(1)),
        ("/installed/0/active", json!(true)),
        ("/installed/0/managed_download", json!(false)),
        ("/installed/0/file_identity", json!("1".repeat(63))),
        ("/installed/0/id", json!("local_8")),
        ("/installed/0/mmproj", json!("")),
        ("/installed/0/path", json!(std::env::temp_dir().join(PART1))),
        ("/installed/0/source/paths/1", json!(PART1)),
        ("/installed/0/source/paths/1", json!("../x.gguf")),
        ("/installed/0/source/paths/1", json!("other.gguf")),
        ("/installed/0/source/paths/2", json!("else.gguf")),
        ("/installed/0/source/projector", json!("")),
        ("/installed/0/source/revision", json!("main")),
        ("/installed/0/source/repo", json!("unknown")),
    ] {
        let mut bad_data = data.clone();
        *bad_data.pointer_mut(ptr).unwrap() = bad;
        let mut p = Panel::parse(&bad_data).unwrap();
        assert!(
            p.propose(Operation::Remove(0), Instant::now()).is_none(),
            "{ptr}"
        );
    }
}

#[test]
fn changed_or_ambiguous_file_details_block_confirmation() {
    let now = Instant::now();
    for (ptr, bad) in [
        ("/action/source/repo", json!("other/changed")),
        ("/action/file_identity", json!("2".repeat(64))),
        ("/manifest/metadata_file", json!("other.json")),
        ("/manifest/metadata_bytes", json!(0)),
        ("/manifest/metadata_bytes", json!(u64::MAX)),
        ("/manifest/total_bytes", json!(23)),
        ("/manifest/files/0/path", json!(PART2)),
        ("/manifest/files/1/sha256", json!("2".repeat(64))),
        ("/manifest/files/2/projector", json!(false)),
        ("/manifest/files", json!([])),
    ] {
        let mut p = Panel::parse(&data()).unwrap();
        let cmd = p.propose(Operation::Remove(0), now).unwrap();
        let mut result = review(&cmd);
        *result["result"].pointer_mut(ptr).unwrap() = bad;
        p.receive(&result, now);
        assert!(p.blocked && p.decide(true, now).is_none(), "{ptr}");
    }
    let mut p = Panel::parse(&data()).unwrap();
    let cmd = p.propose(Operation::Remove(0), now).unwrap();
    p.receive(&review(&cmd), now);
    assert!(p.decide(true, now + Duration::from_secs(120)).is_none());
}

#[test]
fn removal_is_one_use_bound_to_the_row_and_requires_refresh_after_submission() {
    let now = Instant::now();
    let data = data();
    let row = &data["installed"][0];
    for outcome in ["decline", "success", "mismatch", "timeout"] {
        let mut p = Panel::parse(&data).unwrap();
        assert_eq!(p.removable(&Model::parse(row).unwrap()), Some(0));
        let cmd = p.propose(Operation::Remove(0), now).unwrap();
        assert_eq!(
            cmd["action"],
            json!({"operation":"delete","model_id":row["id"],"file_identity":row["file_identity"],"source":row["source"]})
        );
        let frame = review(&cmd);
        p.receive(&frame, now);
        let (folder, manifest) = p.removal(0).unwrap();
        assert!(folder.ends_with(&"7".repeat(24)));
        assert_eq!(manifest.files.len(), 3);
        let approved = outcome != "decline";
        let confirm = p.decide(approved, now).unwrap();
        assert_eq!(confirm["action"], cmd["action"]);
        assert_eq!(confirm["review_id"], frame["result"]["review_id"]);
        assert_ne!(confirm["request_id"], cmd["request_id"]);
        assert_eq!(confirm["approved"], approved);
        assert!(p.decide(true, now).is_none());
        if outcome == "decline" {
            p.receive(&reply(&confirm), now);
            assert!(p.reviewing().is_none() && !p.blocked && p.notice.is_none());
            continue;
        }
        let removed = if outcome == "mismatch" {
            json!("other")
        } else {
            row["id"].clone()
        };
        let receipt = json!({"type":"local-models:result","operation":"confirm","request_id":confirm["request_id"],"ok":true,
            "result":{"review_id":confirm["review_id"],"operation":"delete","approved":true,"output":{"deleted":removed}}});
        let time = if outcome == "timeout" {
            now + Duration::from_secs(46)
        } else {
            now
        };
        p.receive(&receipt, time);
        assert!(p.blocked && p.propose(Operation::Remove(0), time).is_none());
        assert_eq!(
            p.notice.unwrap().starts_with("Download removed."),
            outcome == "success"
        );
    }
}
