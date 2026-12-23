use serde_json::Value;

pub const ID: &str = "opencode-go-workspace";
pub const BASE: &str = "https://opencode.ai/inference/go";
pub const DEVICE: &str = "https://opencode.ai/console/device";

pub(super) fn supported(row: &Value, status: &Value) -> bool {
    row["origin"] == "builtin"
        && row["custom"] == false
        && row["api_style"] == "opencode.console"
        && row["auth_style"] == "oauth"
        && row["base_url"] == BASE
        && row["base_url_editable"] == false
        && row["auth_methods"]
            .as_array()
            .is_some_and(|methods| methods.len() == 1 && methods[0] == "oauth")
        && row["api_key_configured"] == false
        && row["credential_count"] == 0
        && status["provider"] == ID
        && status["console_workspace"] == true
        && status["adapter"] == "opencode.console"
        && status["transport"] == "multi"
        && status["managed_external"] == false
        && status["auth_flow"]
            == if status["stored"] == true {
                "device_code"
            } else {
                ""
            }
}

pub(super) fn valid_challenge(address: &str, code: &str, seconds: u64) -> bool {
    (1..=600).contains(&seconds)
        && (1..=64).contains(&code.len())
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && code.bytes().any(|b| b.is_ascii_alphanumeric())
        && address.strip_prefix(DEVICE).is_some_and(|suffix| {
            suffix.is_empty()
                || suffix.strip_prefix("?code=") == Some(code)
                || suffix.strip_prefix("?user_code=") == Some(code)
        })
}

#[cfg(any(test, feature = "smoke"))]
pub(crate) fn fixture(id: &str, stored: bool, revision: u64) -> Value {
    serde_json::json!({"type":"config","request_id":id,
        "credential_revision_by_provider":{(ID):revision},
        "providers":[{"name":ID,"origin":"builtin","custom":false,"api_style":"opencode.console",
            "auth_style":"oauth","auth_methods":["oauth"],"base_url":BASE,"base_url_editable":false,
            "api_key_configured":false,"credential_count":0}],
        "oauth_by_provider":{(ID):{"provider":ID,"stored":stored,"connected":stored,
            "usable":stored,"needs_refresh":false,"console_workspace":true,"adapter":"opencode.console",
            "transport":"multi","managed_external":false,"auth_flow":if stored {"device_code"} else {""}}}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{Accounts, Action, Provider, Stage, parse};
    use serde_json::json;
    use std::time::Instant;

    fn ready(now: Instant, stored: bool) -> Accounts {
        let (mut a, read) = Accounts::open(now);
        let cfg = fixture(read["request_id"].as_str().unwrap(), stored, 8);
        a.receive(parse(cfg, now).unwrap(), now);
        assert!(matches!(a.stage, Stage::Ready));
        a
    }

    #[test]
    fn device_urls_require_the_exact_origin_path_and_own_code() {
        for suffix in ["", "?code=X-4", "?user_code=X-4"] {
            assert!(valid_challenge(&format!("{DEVICE}{suffix}"), "X-4", 600));
        }
        for bad in [
            "https://opencode.ai:443/console/device",
            "https://opencode.ai.test/console/device",
            "https://opencode.ai/console/device/?code=X-4",
            "https://opencode.ai/console/device?code=x-4",
            "https://opencode.ai/console/device?code=X-4&extra=1",
            "https://opencode.ai/console/device#",
            "https://opencode.ai/console/device?user_code=X%2D4",
        ] {
            assert!(!valid_challenge(bad, "X-4", 10));
        }
        for code in ["", "-", "X_4", "A\nB", "A&B", "name!"] {
            assert!(!valid_challenge(DEVICE, code, 50));
        }
        assert!(!valid_challenge(DEVICE, &"1".repeat(65), 50));
        assert!(!valid_challenge(DEVICE, "X-4", 601));
        assert!(!valid_challenge(DEVICE, "X-4", 0));
    }

    #[test]
    fn legacy_or_external_workspaces_cannot_change_the_profile() {
        let now = Instant::now();
        for (field, value) in [
            ("/providers/0/name", json!("opencode-go")),
            ("/providers/0/base_url", json!("https://opencode.ai/other")),
            ("/providers/0/api_style", json!("openai.chat_completions")),
            ("/providers/0/auth_methods", json!(["oauth", "api_key"])),
            ("/providers/0/credential_count", json!(1)),
            (
                "/oauth_by_provider/opencode-go-workspace/console_workspace",
                Value::Null,
            ),
            (
                "/oauth_by_provider/opencode-go-workspace/console_workspace",
                json!(false),
            ),
            (
                "/oauth_by_provider/opencode-go-workspace/managed_external",
                json!(true),
            ),
            (
                "/oauth_by_provider/opencode-go-workspace/transport",
                json!("responses"),
            ),
            (
                "/oauth_by_provider/opencode-go-workspace/auth_flow",
                json!("cli"),
            ),
            (
                "/credential_revision_by_provider/opencode-go-workspace",
                Value::Null,
            ),
        ] {
            let (mut a, read) = Accounts::open(now);
            let mut cfg = fixture(read["request_id"].as_str().unwrap(), true, 2);
            *cfg.pointer_mut(field).unwrap() = value;
            a.receive(parse(cfg, now).unwrap(), now);
            assert!(a.status(Provider::Workspace).is_none(), "{field}");
            for operation in [Action::Connect, Action::Disconnect] {
                a.review(Provider::Workspace, operation, now);
                assert!(a.confirm(now).is_none());
            }
        }
    }

    #[test]
    fn mismatched_workspace_code_is_cancelled_once_and_foreign_replies_are_ignored() {
        let now = Instant::now();
        let mut a = ready(now, false);
        a.review(Provider::Workspace, Action::Connect, now);
        let cmd = a.confirm(now).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"cloud:oauth:start","request_id":cmd["request_id"],"provider":ID,"expected_revision":8,"open_browser":false})
        );
        let mut event = json!({"type":"cloud:oauth:pending","provider":"openai-codex","request_id":cmd["request_id"],"expires_in":60,
            "verification_url":format!("{DEVICE}?code=B"),"user_code":"A"});
        assert!(a.receive(parse(event.clone(), now).unwrap(), now).is_none());
        assert!(matches!(
            a.stage,
            Stage::Waiting {
                verification: None,
                ..
            }
        ));
        event["provider"] = ID.into();
        let cancel = a.receive(parse(event.clone(), now).unwrap(), now).unwrap();
        assert_eq!(
            cancel,
            json!({"type":"cloud:oauth:cancel","provider":ID,"request_id":cmd["request_id"]})
        );
        assert!(a.receive(parse(event, now).unwrap(), now).is_none());
        assert!(a.cancel(now).is_none());
    }

    #[test]
    fn disconnect_distinguishes_remote_revocation_from_local_removal() {
        let now = Instant::now();
        for revoked in [Some(true), Some(false), None] {
            let mut a = ready(now, true);
            a.review(Provider::Workspace, Action::Disconnect, now);
            let cmd = a.confirm(now).unwrap();
            assert_eq!(
                cmd,
                json!({"type":"cloud:oauth:disconnect","request_id":cmd["request_id"],"provider":ID,"expected_revision":8})
            );
            let mut result = json!({"type":"cloud:oauth:disconnected","request_id":cmd["request_id"],"provider":ID});
            if let Some(ok) = revoked {
                result["revoked"] = ok.into();
            }
            let refresh = a.receive(parse(result, now).unwrap(), now).unwrap();
            assert_eq!(refresh["type"], "config:get");
            assert_eq!(
                a.notice.unwrap().contains("unconfirmed"),
                revoked != Some(true)
            );
            assert!(a.confirm(now).is_none());
        }
    }
}
