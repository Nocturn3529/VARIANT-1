use super::{supported, Catalog, Target, Value};

pub(super) enum Problem {
    LocalMode,
    Runtime,
    Model,
    ContextSize,
    Endpoint,
    Anonymous,
    Unsupported,
}

pub(in crate::native) struct Finding {
    pub level: &'static str,
    pub detail: &'static str,
    pub fix: &'static str,
}

impl Problem {
    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::LocalMode => "local_mode_required",
            Self::Runtime => "runtime_not_selected",
            Self::Model => "model_required",
            Self::ContextSize => "context_size_invalid",
            Self::Endpoint => "endpoint_invalid",
            Self::Anonymous => "anonymous_only",
            Self::Unsupported => "unsupported_settings",
        }
    }

    fn finding(self) -> Finding {
        let (detail,fix) = match self {
            Self::LocalMode => ("Existing servers require local mode.", "Enable local models and select local mode."),
            Self::Runtime => ("This runtime has no selected server profile.", "Select the server runtime and configure its model and endpoint."),
            Self::Model => ("The model ID is missing or invalid.", "Use the exact model ID advertised by your server, including its organization if present."),
            Self::ContextSize => ("The saved context size is missing or invalid.", "Choose a context size between 2,048 and 1,048,576 tokens supported by the model."),
            Self::Endpoint => ("The saved address is not a supported loopback endpoint.", "Use http://127.0.0.1:PORT with an optional /v1 path and no credentials or query."),
            Self::Anonymous => ("Existing server connections cannot use a saved credential.", "Choose a local service intended for anonymous loopback access."),
            Self::Unsupported => ("This model and server configuration is not supported.", "Check the selected runtime, its model support and the saved server settings."),
        };
        Finding {
            level: "warn",
            detail,
            fix,
        }
    }
}

impl Catalog {
    pub(in crate::native) fn server_finding(settings: &Value, requested: &str) -> Option<Finding> {
        let selected = settings["inference"]["runtime"]
            .as_str()
            .unwrap_or_default();
        if requested.is_empty() {
            if !supported(selected) || settings["mode"] == "cloud" {
                return None;
            }
        } else if !supported(requested) {
            return None;
        } else if selected != requested {
            return Some(Problem::Runtime.finding());
        }
        Some(match Target::check(settings) {
            Ok(_) => Finding {
                level:"info",detail:"The saved server settings are eligible for review. The server has not been contacted by this check.",
                fix:"Open Settings → Models → Existing server to review the connection for this chat.",
            },
            Err(problem) => problem.finding(),
        })
    }
}
