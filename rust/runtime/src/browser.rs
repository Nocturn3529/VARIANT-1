mod actor;
mod cloud;
mod connect;
pub mod controls;
mod core;
mod elements;
mod legacy;
mod profiles;
mod protocol;
mod settings;
mod tabs;
mod transport;

use anyhow::Result;
pub use cloud::CredentialLookup;
use core::Config;
pub use core::{BrowserRuntime, ToolReply};
pub use protocol::{BrowserDownload, TraceArchive, TraceControl};
use serde_json::Value;
pub use transport::PlaywrightLayout;

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn nonce() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("Browser identity unavailable."))?;
    Ok(format!("{:032x}", u128::from_le_bytes(bytes)))
}
fn loopback(url: &str) -> bool {
    if url == "about:blank" {
        return true;
    }
    reqwest::Url::parse(url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
    })
}
