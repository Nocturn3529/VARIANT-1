use super::{ResponseError, Value};
use variant1_host::credentials::subscription::CHATGPT;

// Only app-authored guidance can enter chat history. Neither the provider's
// raw error text nor account identifiers belong in a saved transcript.
#[derive(Debug)]
pub(in crate::native) struct PlanNotice(&'static str);

impl PlanNotice {
    pub(super) fn from_response(
        provider: &str,
        error: ResponseError,
        receipt: &Value,
    ) -> Option<Self> {
        if provider != CHATGPT {
            return None;
        }
        let status = match error {
            ResponseError::Status(code) => u64::from(code),
            ResponseError::Stream(_) => receipt["limits"]["stream_status_code"].as_u64()?,
            _ => return None,
        };
        Some(Self(match status {
            400 => "ChatGPT could not accept this request. Check the selected model and features before sending again.",
            401 => "ChatGPT could not verify this sign-in. Check the account in Settings → Accounts.",
            403 => "OpenAI denied access to this request. Check ChatGPT plan eligibility and workspace permissions.",
            429 => "ChatGPT paused this request. Check Settings → Accounts → Manage usage for plan limits and credits.",
            503 => "ChatGPT is temporarily unavailable. Keep your sign-in and try again later.",
            _ => return None,
        }))
    }
}

impl std::fmt::Display for PlanNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use variant1_host::models::StreamError;

    #[test]
    fn only_plan_failures_offer_usage_guidance_and_temporary_failure_does_not_suggest_reauth() {
        let receipt =
            json!({"limits":{"status_code":200,"stream_status_code":429,"error":"sensitive"}});
        let failed = ResponseError::Stream(StreamError::ProviderError);
        let limit = PlanNotice::from_response(CHATGPT, failed, &receipt)
            .unwrap()
            .to_string();
        assert!(limit.contains("Manage usage") && !limit.contains("sensitive"));
        assert!(PlanNotice::from_response("openai", failed, &receipt).is_none());
        assert!(PlanNotice::from_response(CHATGPT, ResponseError::Cancelled, &receipt).is_none());
        let transient =
            PlanNotice::from_response(CHATGPT, ResponseError::Status(503), &receipt).unwrap();
        assert!(transient.to_string().contains("try again later"));
    }
}
