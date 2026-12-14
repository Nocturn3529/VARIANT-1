use super::{CredentialError, CredentialStore, Result};
use serde_json::Value;

const INVALID: CredentialError = CredentialError::InvalidSettings;

impl CredentialStore {
    pub fn verify_saved_model_credentials(&self, settings: &Value) -> Result<bool> {
        let mut seen = 0usize;
        let mut verify = |slot: &Value| -> Result<()> {
            if slot.is_null() || slot == "" {
                return Ok(());
            }
            let token = slot.as_str().ok_or(INVALID)?;
            seen += 1;
            if seen > 4096 {
                return Err(INVALID);
            }
            drop(self.unseal(token)?);
            Ok(())
        };
        let cloud = &settings["cloud"];
        if !settings.is_object() || !(cloud.is_object() || cloud.is_null()) {
            return Err(INVALID);
        }
        for section in ["keys", "credential_pools", "oauth"] {
            let Some(rows) = cloud.get(section) else {
                continue;
            };
            for row in rows.as_object().ok_or(INVALID)?.values() {
                if row.is_null() {
                    continue;
                }
                match section {
                    "keys" => verify(row)?,
                    "credential_pools" => {
                        for entry in row.as_array().ok_or(INVALID)? {
                            let secret = entry.get("secret").ok_or(INVALID)?;
                            if !secret.is_string() || secret == "" {
                                return Err(INVALID);
                            }
                            verify(secret)?;
                        }
                    }
                    "oauth" => {
                        if !row.is_object() {
                            return Err(INVALID);
                        }
                        verify(&row["access_token"])?;
                        verify(&row["refresh_token"])?;
                    }
                    _ => unreachable!(),
                }
            }
        }
        Ok(seen > 0)
    }
}
