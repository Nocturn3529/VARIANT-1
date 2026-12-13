use super::{canonical, digest};
use anyhow::{bail, ensure, Context, Result};
use reqwest::{
    header::{HeaderName, HeaderValue},
    Url,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Component, Path};
use std::sync::LazyLock;

pub(super) const MAX_SPEC: usize = 128 * 1024;

fn valid_name(name: &str, limit: usize) -> bool {
    name.len() <= limit
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        && !token(name)
}

pub(super) fn identifier(id: &str) -> Result<()> {
    ensure!(valid_name(id, 512), "invalid MCP server identifier");
    Ok(())
}

fn token(value: &str) -> bool {
    let text = value.trim_start().to_ascii_lowercase();
    [
        "bearer ",
        "basic ",
        "token ",
        "-----begin ",
        "sk-",
        "ghp_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

fn sensitive(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "key",
        "token",
        "secret",
        "password",
        "passwd",
        "credential",
        "cookie",
        "auth",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn private_literal(text: &str) -> bool {
    static CREDENTIAL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)(?:[a-z][a-z0-9+.-]*://[^/?#\s]*@|\b(?:basic|bearer)\s+|",
            r#"(?:^|[^a-z0-9])(?:api[-_]?key|authorization|cookie|credential|password|passwd|"#,
            r#"(?:access[-_]?|refresh[-_]?)?token|secret|signature|session[-_]?id)["']?\s*[:=])"#,
        ))
        .unwrap()
    });
    token(text) || CREDENTIAL.is_match(text)
}

fn clean(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

fn endpoint(text: &str, private: bool) -> Result<()> {
    ensure!(
        clean(text, 8192)
            && (text.starts_with("https://") || text.starts_with("http://"))
            && !text.contains(['\\', '?', '#'])
            && !text.chars().any(char::is_whitespace),
        "invalid MCP endpoint"
    );
    let url = Url::parse(text).map_err(|_| anyhow::anyhow!("invalid MCP endpoint"))?;
    let host = url.host_str().context("invalid MCP endpoint")?;
    let local = host
        .trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback());
    ensure!(
        (url.scheme() == "https" || (url.scheme() == "http" && (!private || local)))
            && url.username().is_empty()
            && url.password().is_none()
            && !url.path().split('/').any(token),
        "invalid MCP endpoint"
    );
    if private {
        let path = url.path().to_ascii_lowercase();
        ensure!(
            !["%2f", "%5c", "%2e", "%25"]
                .iter()
                .any(|s| path.contains(s)),
            "invalid MCP credential destination"
        );
    }
    Ok(())
}

pub(crate) fn resource(text: &str) -> Result<()> {
    ensure!(
        clean(text, 8192) && !text.chars().any(char::is_whitespace) && !private_literal(text),
        "invalid MCP resource"
    );
    let uri = Url::parse(text).map_err(|_| anyhow::anyhow!("invalid MCP resource"))?;
    ensure!(
        uri.username().is_empty()
            && uri.password().is_none()
            && !uri.path().split('/').any(token)
            && uri
                .query_pairs()
                .all(|(key, value)| !sensitive(&key) && !token(&value)),
        "invalid MCP resource"
    );
    Ok(())
}

fn validate_name(target: &str, key: &str) -> Result<()> {
    ensure!(clean(key, 160), "invalid MCP setting name");
    if target == "env" {
        ensure!(
            key.as_bytes()[0].is_ascii_alphabetic() || key.starts_with('_'),
            "invalid MCP environment name"
        );
        ensure!(
            key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && variant1_execution_hosts::child_variable(key),
            "invalid MCP environment name"
        );
    } else {
        let name = HeaderName::from_bytes(key.as_bytes())
            .map_err(|_| anyhow::anyhow!("invalid MCP header"))?;
        ensure!(
            !matches!(
                name.as_str(),
                "host"
                    | "connection"
                    | "content-length"
                    | "transfer-encoding"
                    | "proxy-authorization"
                    | "mcp-protocol-version"
                    | "mcp-session-id"
                    | "content-type"
                    | "accept"
                    | "upgrade"
                    | "trailer"
                    | "te"
                    | "proxy-connection"
            ),
            "reserved MCP header"
        );
    }
    Ok(())
}

pub(super) fn reference<'a>(target: &str, value: &'a Value) -> Result<(&'a str, &'a str)> {
    let (name, prefix) = if let Some(reference) = value.as_str() {
        (reference, "")
    } else {
        let fields = value
            .as_object()
            .context("invalid MCP credential reference")?;
        ensure!(
            fields
                .keys()
                .all(|k| matches!(k.as_str(), "reference" | "prefix")),
            "invalid MCP credential reference"
        );
        let prefix = match fields.get("prefix") {
            Some(value) => value.as_str().context("invalid MCP credential prefix")?,
            None => "",
        };
        (
            value["reference"]
                .as_str()
                .context("missing MCP credential reference")?,
            prefix,
        )
    };
    ensure!(valid_name(name, 160), "invalid MCP credential reference");
    ensure!(
        prefix.is_empty()
            || target == "headers" && matches!(prefix, "Bearer " | "Basic " | "Token "),
        "invalid MCP credential prefix"
    );
    Ok((name, prefix))
}

pub(super) fn secret(target: &str, value: &str) -> Result<()> {
    ensure!(
        clean(value, 8192)
            && !value.trim().is_empty()
            && !["bearer ", "token ", "basic "]
                .iter()
                .any(|s| value.trim_start().to_ascii_lowercase().starts_with(s)),
        "invalid MCP credential"
    );
    if target == "headers" {
        ensure!(
            !value.chars().any(char::is_whitespace) && HeaderValue::from_str(value).is_ok(),
            "invalid MCP credential"
        );
    }
    Ok(())
}

fn settings(spec: &Value, target: &str) -> Result<bool> {
    let refs = spec.get("credential_refs");
    if let Some(refs) = refs {
        ensure!(
            refs.as_object()
                .is_some_and(|o| o.keys().all(|k| k == target)),
            "invalid MCP credential targets"
        );
    }
    let mut keys = BTreeSet::new();
    for (private, group) in [
        (false, spec.get(target)),
        (true, refs.and_then(|r| r.get(target))),
    ] {
        let Some(group) = group else { continue };
        let map = group.as_object().context("invalid MCP settings")?;
        ensure!(
            keys.len() + map.len() <= 128 && (!private || map.len() <= 32),
            "too many MCP settings"
        );
        for (key, value) in map {
            validate_name(target, key)?;
            ensure!(
                keys.insert(key.to_ascii_lowercase()),
                "duplicate MCP setting"
            );
            if private {
                ensure!(
                    target != "env" || sensitive(key),
                    "invalid MCP credential target"
                );
                reference(target, value)?;
            } else {
                let text = value.as_str().context("invalid MCP setting")?;
                ensure!(
                    !sensitive(key)
                        && !["session", "signature"]
                            .iter()
                            .any(|item| key.to_ascii_lowercase().contains(item))
                        && text.len() <= 32768
                        && !text.contains('\0')
                        && !private_literal(text),
                    "MCP credentials require explicit references"
                );
                if target == "headers" {
                    ensure!(HeaderValue::from_str(text).is_ok(), "invalid MCP header");
                }
            }
        }
    }
    Ok(refs
        .and_then(|r| r[target].as_object())
        .is_some_and(|m| !m.is_empty()))
}

fn command(spec: &Value, installed: bool) -> Result<()> {
    let argv = spec["command"]
        .as_array()
        .filter(|args| (1..=256).contains(&args.len()))
        .context("expected a bounded MCP argument array")?;
    for (index, arg) in argv.iter().enumerate() {
        let value = arg.as_str().context("invalid MCP argument")?;
        ensure!(
            value.len() <= 16_384
                && !value.contains('\0')
                && (index > 0 || !value.trim().is_empty()),
            "invalid MCP argument"
        );
        let key = value.split(['=', ':']).next().unwrap_or_default();
        ensure!(
            !private_literal(value)
                && !((value.starts_with('-') || value.contains('=')) && sensitive(key)),
            "MCP credentials require explicit references"
        );
        if let Some((_, url)) = value.split_once("://") {
            ensure!(
                !url.contains(['?', '#'])
                    && !url.split('/').next().unwrap_or_default().contains('@'),
                "MCP arguments must not contain credentials"
            );
        }
    }
    if let Some(cwd) = spec.get("cwd") {
        let cwd = cwd
            .as_str()
            .filter(|v| clean(v, 8192))
            .context("invalid MCP working directory")?;
        let path = Path::new(cwd);
        ensure!(
            if installed {
                path.components()
                    .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
            } else {
                path.is_absolute()
            },
            "invalid MCP working directory"
        );
    }
    Ok(())
}

pub(super) fn normalize(id: &str, raw: &Value, installed: bool) -> Result<Value> {
    identifier(id)?;
    let fields = raw
        .as_object()
        .context("invalid MCP transport configuration")?;
    let transport = match fields.get("transport") {
        None => "stdio".into(),
        Some(t) => t
            .as_str()
            .filter(|v| v.len() <= 32)
            .context("invalid MCP transport")?
            .to_ascii_lowercase(),
    };
    let transport = match transport.as_str() {
        "streamable_http" | "streamable-http" | "http" => "streamable_http",
        "legacy_sse" | "sse" => "sse",
        "stdio" => "stdio",
        _ => bail!("unsupported MCP transport"),
    };
    let selected = if transport == "stdio" {
        &["command", "env", "cwd"][..]
    } else {
        &["url", "headers"][..]
    };
    ensure!(
        fields.keys().all(
            |k| matches!(k.as_str(), "transport" | "credential_refs" | "id")
                || selected.contains(&k.as_str())
                || installed && matches!(k.as_str(), "name" | "description")
        ),
        "unsupported MCP setting"
    );
    ensure!(
        fields.get("id").is_none_or(|value| value == id),
        "MCP identifier mismatch"
    );
    for key in ["name", "description"] {
        ensure!(
            fields
                .get(key)
                .is_none_or(|v| v.as_str().is_some_and(|s| s.len() <= 8192)),
            "invalid MCP metadata"
        );
    }
    if transport == "stdio" {
        settings(raw, "env")?;
        command(raw, installed)?;
    } else {
        let private = settings(raw, "headers")?;
        endpoint(
            raw["url"].as_str().context("missing MCP endpoint")?,
            private,
        )?;
    }
    let mut output = json!({"transport":transport});
    for &field in selected.iter().chain(["credential_refs"].iter()) {
        if let Some(value) = fields.get(field) {
            output[field] = value.clone();
        }
    }
    ensure!(
        canonical(output.clone())?.len() <= MAX_SPEC,
        "MCP configuration too large"
    );
    Ok(output)
}

pub fn validate_spec(id: &str, spec: &Value) -> Result<Value> {
    normalize(id, spec, false)
}

pub fn spec_digest(id: &str, spec: &Value) -> Result<String> {
    digest(&validate_spec(id, spec)?)
}
