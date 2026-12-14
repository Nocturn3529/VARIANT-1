mod battery;
mod status;

use super::{Native, Prompt};
use anyhow::{ensure, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Status,
    Usage,
    Retired,
}

impl Command {
    pub(super) fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split_whitespace();
        let name = parts.next()?;
        if name.eq_ignore_ascii_case("/system-status") {
            Some(if parts.next().is_some() {
                Self::Usage
            } else {
                Self::Status
            })
        } else if name.eq_ignore_ascii_case("/remember") {
            Some(Self::Retired)
        } else {
            None
        }
    }

    pub(super) fn display(self, input: &Prompt) -> Result<&'static str> {
        ensure!(
            [&input.attachments, &input.references]
                .iter()
                .all(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty)),
            "command_has_attachments"
        );
        Ok(match self {
            Self::Usage => "/system-status [arguments omitted]",
            Self::Status => "/system-status",
            Self::Retired => "/remember",
        })
    }

    pub(super) async fn reply(self, native: &Native) -> String {
        match self {
            Self::Usage => "Use `/system-status` without arguments.".into(),
            Self::Retired => "Cross-session fact memory has been retired. Session history is available to the agent through session.context(). /remember no longer saves facts.".into(),
            Self::Status => {
                let web = native.integrations.search.passive_status();
                tokio::task::spawn_blocking(move || status::collect(web))
                    .await
                    .unwrap_or_else(|_| "System status is unavailable.".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_command_only() {
        for text in ["/system-status", " \t/SYSTEM-STATUS\n"] {
            assert_eq!(Command::parse(text), Some(Command::Status));
        }
        assert_eq!(
            Command::parse("/System-Status\nextra"),
            Some(Command::Usage)
        );
        assert_eq!(Command::parse("/REMEMBER\ntext"), Some(Command::Retired));
        for text in [
            "",
            "/remembering",
            "say /system-status",
            "/system-status-extra",
            "/system-status?",
        ] {
            assert_eq!(Command::parse(text), None);
        }
    }
}
