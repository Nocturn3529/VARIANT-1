#[cfg(test)]
use super::{console, secret, Account, Change, INVALID};
use super::{valid_login, workspace, DEVICE, WORKSPACE};
#[cfg(test)]
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
#[cfg(test)]
use zeroize::Zeroizing;

const CLIENT_ID: &str = "opencode-console-cli";

fn valid_id(id: &str) -> bool {
    (1..=256).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.as_bytes()[id.len() - 1].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b))
}

pub(super) fn owned(record: &Value) -> bool {
    record["provider"] == WORKSPACE
        && record["auth_flow"] == DEVICE
        && record["client_id"] == CLIENT_ID
        && record.get("console_profile").is_none()
        && record["subject"].as_str().is_some_and(valid_login)
        && matches!(
            record.get("org_id"),
            Some(Value::Null) | Some(Value::String(_))
        )
        && record["org_id"].as_str().is_none_or(valid_id)
        && workspace::valid(&record["workspace_models"])
}

pub(super) fn principal(login: &str, record: &Value) -> Option<String> {
    let mut digest = Sha256::new();
    digest.update(b"variant1.opencode.session.v1\0");
    digest.update(login.as_bytes());
    digest.update([0]);
    digest.update(record["subject"].as_str()?.as_bytes());
    digest.update([0]);
    digest.update(record["org_id"].as_str().unwrap_or_default().as_bytes());
    Some(format!("{:x}", digest.finalize()))
}

#[cfg(test)]
fn subject(id: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"variant1.opencode.user.v1\0");
    digest.update(id.as_bytes());
    format!("{:x}", digest.finalize())
}

#[cfg(test)]
impl Account {
    fn revocation(&self, row: &Value) -> Result<Zeroizing<String>> {
        ensure!(
            self.provider == WORKSPACE && super::owned(WORKSPACE, row),
            INVALID
        );
        self.verify()?;
        let token = secret(&self.store, &row["refresh_token"], |token| {
            Zeroizing::new(token.to_owned())
        })?;
        ensure!(!token.is_empty(), INVALID);
        Ok(token)
    }

    pub(super) fn workspace_change(
        self,
        tokens: console::Tokens,
        mut row: Value,
        models: Option<Vec<Value>>,
    ) -> Result<Change> {
        ensure!(
            self.provider == WORKSPACE && valid_id(&tokens.user_id),
            INVALID
        );
        let owner = subject(&tokens.user_id);
        if let Some(models) = models {
            row["auth_flow"] = DEVICE.into();
            row["client_id"] = CLIENT_ID.into();
            row["subject"] = owner.into();
            row["org_id"] = tokens.org_id.into();
            row["workspace_models"] = models.into();
        } else {
            ensure!(
                super::owned(WORKSPACE, &row)
                    && row["subject"] == owner
                    && row["org_id"].as_str() == tokens.org_id.as_deref(),
                INVALID
            );
        }
        ensure!(
            !tokens.refresh_token.is_empty() && !tokens.access_token.is_empty(),
            INVALID
        );
        for model in row["workspace_models"].as_array().context(INVALID)? {
            let name = model["id"].as_str().context(INVALID)?;
            ensure!(
                !name.contains(tokens.access_token.as_str())
                    && !name.contains(tokens.refresh_token.as_str()),
                INVALID
            );
        }
        self.seal_tokens(
            &tokens.access_token,
            &tokens.refresh_token,
            tokens.expires_at,
            row,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::subscription::{inspect_token, principal, status};
    use serde_json::json;
    use std::path::Path;

    fn setup(dir: &Path) -> Account {
        let file = dir.join("fixture.key");
        #[cfg(unix)]
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let mut writer = std::fs::OpenOptions::new()
                .create_new(true)
                .mode(0o600)
                .write(true)
                .open(&file)
                .unwrap();
            writeln!(writer, "{}", fernet::Fernet::generate_key()).unwrap();
        }
        #[cfg(windows)]
        std::fs::write(&file, b"fixture").unwrap();
        Account::open(WORKSPACE, &file).unwrap()
    }

    fn tokens(user: &str, org: &str, token: &str) -> console::Tokens {
        console::Tokens {
            access_token: Zeroizing::new(token.into()),
            refresh_token: Zeroizing::new(format!("refresh-{token}")),
            user_id: user.into(),
            org_id: Some(org.into()),
            expires_at: 4_102_444_800,
        }
    }

    #[test]
    fn encrypted_rotation_keeps_only_one_subject_and_never_reveals_the_workspace() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let start = setup(dir.path());
        let next = || Account::open(WORKSPACE, &dir.path().join("fixture.key"));
        let initial = json!({"provider":WORKSPACE,"token_type":"Bearer","managed_external":false});
        let rows = vec![json!({"id":"fixture","context_length":1000})];
        let mut row = start
            .workspace_change(
                tokens("user-1", "org-1", "one-access"),
                initial.clone(),
                Some(rows),
            )?
            .finish(WORKSPACE)?;
        let owner = principal(WORKSPACE, &row).unwrap();
        let public = status(WORKSPACE, &row, 1).to_string();
        for term in [
            "one-access",
            "user-1",
            "org-1",
            "fixture",
            "fernet:",
            "dpapi:",
        ] {
            assert!(!public.contains(term));
        }
        assert!(!row.to_string().contains("one-access"));
        assert!(!row.to_string().contains("user-1"));
        for (user, org) in [("user-1", "org-2"), ("user-2", "org-1")] {
            assert!(next()?
                .workspace_change(tokens(user, org, "replacement"), row.clone(), None)
                .is_err());
        }
        for invalid in [
            vec![],
            vec![json!({"id":"one-access"})],
            vec![json!({"id":"refresh-one-access"})],
        ] {
            assert!(next()?
                .workspace_change(
                    tokens("user-1", "org-1", "one-access"),
                    initial.clone(),
                    Some(invalid)
                )
                .is_err());
        }
        row = next()?
            .workspace_change(tokens("user-1", "org-1", "two-access"), row, None)?
            .finish(WORKSPACE)?;
        assert_eq!(principal(WORKSPACE, &row).unwrap(), owner);
        assert!(inspect_token(
            &next()?.store,
            WORKSPACE,
            &row,
            1,
            |token| token == "two-access"
        )?);
        assert!(next()?.revocation(&row).is_ok());
        let mut wrong = row.clone();
        wrong["provider"] = "opencode-go".into();
        assert!(next()?.revocation(&wrong).is_err());
        assert!(inspect_token(&next()?.store, "opencode-go", &row, 1, |_| ()).is_err());
        Ok(())
    }
}
