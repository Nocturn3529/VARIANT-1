use super::{json, AssistantTurn, HashSet, Outcome, ResponseError, Value};
use anyhow::{ensure, Result};
use variant1_host::models::{ChatProfile, Endpoint};

#[derive(PartialEq)]
pub(super) struct Account {
    adapter: &'static str,
    wire: String,
    model: String,
    slot: Option<[u8; 32]>,
    local: bool,
}

impl Account {
    pub(super) fn from_profile(profile: &ChatProfile) -> Self {
        Self {
            adapter: profile.adapter(),
            wire: profile.wire_identity("", ""),
            model: profile.model().to_owned(),
            slot: profile.cooldown_slot(),
            local: profile.endpoint() == Endpoint::Local,
        }
    }
}

#[derive(Default)]
enum Budget {
    #[default]
    Available,
    Offered(Account, Outcome),
    Sending(Account),
    Spent,
}

#[derive(Default)]
pub(super) struct Run {
    ids: HashSet<String>,
    budget: Budget,
}

impl Run {
    pub(super) fn sending(&self) -> bool {
        matches!(self.budget, Budget::Sending(_))
    }

    pub(super) fn pending(&self) -> bool {
        matches!(self.budget, Budget::Offered(..))
    }

    pub(super) fn consider(&mut self, outcome: Outcome, turn: &AssistantTurn, account: Account) {
        // Only an authoritative, completely received terminal disposition may
        // request a new answer. Never infer non-execution from a transport
        // error or repeat a streamed answer, a billed partial, or an old ID.
        // Private continuations require the exact preceding assistant record.
        if !matches!(self.budget, Budget::Available)
            || !matches!(
                outcome,
                Outcome::InvalidTools | Outcome::Truncated | Outcome::TruncatedTools
            )
            || !turn.text.is_empty()
            || !turn.thinking.is_empty()
            || (!account.local
                && (turn.usage.input_tokens.is_none() || turn.usage.output_tokens.is_none()))
            || matches!(
                account.adapter,
                "openai_codex.responses" | "google_ai.generate_content"
            )
            || turn
                .tool_calls
                .iter()
                .any(|call| self.ids.contains(call.id.trim()))
        {
            return;
        }
        self.budget = Budget::Offered(account, outcome);
    }

    pub(super) fn request(&mut self, history: &[Value]) -> Option<Vec<Value>> {
        if !self.pending() {
            return None;
        }
        let Budget::Offered(account, outcome) = std::mem::take(&mut self.budget) else {
            unreachable!()
        };
        self.budget = Budget::Sending(account);
        let mut corrected = history.to_vec();
        // This note is transient. It neither authors a user message nor
        // persists malformed tool data, and earlier receipts stay in order.
        corrected.push(json!({"role":"system","content":format!(
            "{outcome} Provide one shorter, complete response. Use one valid ipython call with a fresh ID if needed. Earlier tool results still stand. Do not repeat completed work."
        )}));
        Some(corrected)
    }

    pub(super) fn classify(
        &mut self,
        result: Result<&AssistantTurn, ResponseError>,
        history: &[Value],
    ) -> Outcome {
        if matches!(self.budget, Budget::Sending(_)) {
            self.budget = Budget::Spent;
            if let Ok(turn) = result {
                let mut completed = HashSet::new();
                for call in history
                    .iter()
                    .flat_map(|row| row["tool_calls"].as_array().into_iter().flatten())
                {
                    let args = &call["function"]["arguments"];
                    let decoded = args
                        .as_str()
                        .and_then(|text| serde_json::from_str::<Value>(text).ok());
                    if let Some(code) = decoded.as_ref().unwrap_or(args)["code"].as_str() {
                        completed.insert(code.trim().to_owned());
                    }
                }
                if turn.tool_calls.iter().any(|call| {
                    call.args
                        .get("code")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty() && completed.contains(s.trim()))
                }) {
                    return Outcome::InvalidTools;
                }
            }
        }
        Outcome::classify(result, Some(&mut self.ids))
    }

    pub(super) fn check_account(&self, profile: &ChatProfile) -> Result<()> {
        if let Budget::Sending(expected) = &self.budget {
            ensure!(
                *expected == Account::from_profile(profile),
                "model account changed"
            );
        }
        Ok(())
    }
}

pub(super) fn category_error(
    call: &super::ToolCall,
    worker: bool,
    error: &anyhow::Error,
) -> Option<Value> {
    // The worker authority checks a category before mounting it. Never turn
    // a policy, execution or uncertain receipt error into a retry hint.
    let expected = if worker {
        "invalid worker category"
    } else {
        "select build, explore or operate"
    };
    if error.to_string() != expected
        || call
            .args
            .get("category")
            .and_then(Value::as_str)
            .is_none_or(|name| {
                matches!(
                    name.trim().to_ascii_lowercase().as_str(),
                    "" | "build" | "explore" | "operate"
                )
            })
    {
        return None;
    }
    let mut message=call.result_message(&json!({"status":"error","error":{"code":"unknown_category","message":"Select build, explore or operate."}}).to_string());
    message["is_error"] = true.into();
    Some(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use variant1_host::models::{Disposition, ToolCall, Usage};

    fn call(id: &str, code: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            tool: "ipython".into(),
            args: json!({"code":code}).as_object().unwrap().clone(),
            argument_error: None,
            provider_replay: Default::default(),
        }
    }

    fn batch() -> AssistantTurn {
        AssistantTurn {
            text: String::new(),
            thinking: String::new(),
            disposition: Disposition::Tools,
            tool_calls: vec![call("sibling", "query()"), call("second", "")],
            usage: Usage {
                input_tokens: Some(42),
                output_tokens: Some(8),
                ..Default::default()
            },
        }
    }

    fn cloud() -> ChatProfile {
        ChatProfile::anthropic("http://127.0.0.1:4758", "synthetic").unwrap()
    }

    #[test]
    fn interactive_and_headless_category_errors_only_match_their_own_validation() {
        for (worker, message) in [
            (false, "select build, explore or operate"),
            (true, "invalid worker category"),
        ] {
            let mut invalid = call("wrong", "do_not_execute()");
            invalid.args.insert("category".into(), "typo".into());
            let error = anyhow::anyhow!(message);
            assert!(category_error(&invalid, !worker, &error).is_none());
            assert!(category_error(&invalid, worker, &anyhow::anyhow!("worker denied")).is_none());
            let row = category_error(&invalid, worker, &error).unwrap();
            assert_eq!(row["tool_call_id"], "wrong");
            assert_eq!(row["is_error"], true);
            assert!(row["content"]
                .as_str()
                .unwrap()
                .contains("unknown_category"));
            assert!(!row.to_string().contains("do_not_execute"));
            invalid.args.insert("category".into(), "Build".into());
            assert!(category_error(&invalid, worker, &error).is_none());
        }
    }

    #[test]
    fn reject_whole_invalid_batch_then_accept_same_ids_once() {
        let mut run = Run::default();
        let mut turn = batch();
        let outcome = run.classify(Ok(&turn), &[]);
        assert!(matches!(outcome, Outcome::InvalidTools));
        assert!(run.ids.is_empty());
        run.consider(outcome, &turn, Account::from_profile(&cloud()));
        let original = vec![json!({"role":"user","content":"begin"})];
        let request = run.request(&original).unwrap();
        assert_eq!(request[..1], original);
        assert_eq!(request[1]["role"], "system");
        assert!(run.check_account(&cloud()).is_ok());
        turn.tool_calls[1] = call("second", "print(report)");
        assert!(matches!(run.classify(Ok(&turn), &request), Outcome::Tools));
        assert_eq!(run.ids.len(), 2);
        assert!(matches!(
            run.classify(Ok(&turn), &request),
            Outcome::InvalidTools
        ));
        run.consider(
            Outcome::InvalidTools,
            &turn,
            Account::from_profile(&cloud()),
        );
        assert!(!run.pending());
    }

    #[test]
    fn only_completed_unexecuted_outcomes_qualify_and_never_replay_earlier_code() {
        let earlier = vec![
            json!({"role":"assistant","tool_calls":[{"id":"prior","function":{"name":"ipython","arguments":r#"{"code":"charge()"}"#}}]}),
            json!({"role":"tool","tool_call_id":"prior","content":"confirmed"}),
        ];
        for outcome in [
            Outcome::Truncated,
            Outcome::TruncatedTools,
            Outcome::InvalidTools,
        ] {
            let mut run = Run::default();
            run.ids.insert("prior".into());
            let mut turn = batch();
            run.consider(outcome, &turn, Account::from_profile(&cloud()));
            let request = run.request(&earlier).unwrap();
            assert_eq!(request[..2], earlier);
            assert!(run
                .check_account(&ChatProfile::gemini("http://127.0.0.1:2318", "other").unwrap())
                .is_err());
            turn.tool_calls[1] = call("new-id", " charge()");
            assert!(matches!(
                run.classify(Ok(&turn), &request),
                Outcome::InvalidTools
            ));
            assert_eq!(run.ids, HashSet::from(["prior".into()]));
            run.consider(outcome, &turn, Account::from_profile(&cloud()));
            assert!(!run.pending());
        }
        for outcome in [
            Outcome::Cancelled,
            Outcome::Error,
            Outcome::Empty,
            Outcome::Aborted,
            Outcome::Tools,
            Outcome::Stop,
        ] {
            let mut run = Run::default();
            run.consider(outcome, &batch(), Account::from_profile(&cloud()));
            assert!(!run.pending());
        }
        for mode in 0..4 {
            let mut run = Run::default();
            let mut turn = batch();
            match mode {
                0 => turn.text = "already displayed".into(),
                1 => turn.usage.output_tokens = None,
                2 => turn.thinking = "partial".into(),
                _ => {
                    run.ids.insert("sibling".into());
                }
            }
            run.consider(
                Outcome::InvalidTools,
                &turn,
                Account::from_profile(&cloud()),
            );
            assert!(!run.pending());
        }
    }
}
