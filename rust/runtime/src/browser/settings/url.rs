use anyhow::{ensure, Context, Result};
use percent_encoding::percent_decode_str;
use reqwest::Url;
use std::{
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    time::Duration,
};

pub(super) const CDP: &str =
    "Choose a loopback CDP HTTP(S) or WebSocket endpoint without credentials, query or fragment.";
const NAVIGATION: &str =
    "Choose an HTTP(S) page without embedded credentials or control characters.";

fn host(url: &Url) -> &str {
    url.host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .trim_matches(['[', ']'])
}

fn parse(raw: &str) -> Option<Url> {
    if raw.len() > 16_384
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || percent_decode_str(raw).any(|b| b.is_ascii_control())
    {
        return None;
    }
    let (scheme, parts) = raw.split_once("://")?;
    let authority = parts.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains(['@', '%']) || authority.ends_with(':') {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if !scheme.eq_ignore_ascii_case(url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port() == Some(0)
        || url.host_str()?.ends_with("..")
    {
        return None;
    }
    let name = host(&url);
    if name.parse::<IpAddr>().is_err()
        && (name.len() > 253
            || name.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }))
    {
        return None;
    }
    Some(url)
}

pub(super) fn authority(raw: &str) -> Result<String> {
    let url = parse(raw).context(CDP)?;
    let name = host(&url);
    let local = name == "localhost"
        || name
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback());
    ensure!(
        local && matches!(url.scheme(), "http" | "https" | "ws" | "wss")
            && url.query().is_none() && url.fragment().is_none()
            && raw.len() <= 4096
            && url.path().bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b,b'/'|b'.'|b'_'|b'-'|b'~')),
        CDP
    );
    Ok(format!(
        "localhost:{}",
        url.port_or_known_default().context(CDP)?
    ))
}

pub(super) fn navigation(address: &str) -> Result<Option<Url>> {
    if address == "about:blank" {
        return Ok(None);
    }
    let url = parse(address).context(NAVIGATION)?;
    ensure!(matches!(url.scheme(), "http" | "https"), NAVIGATION);
    Ok(Some(url))
}

fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, c, d] = v4.octets();
            !v4.is_loopback()
                && !v4.is_private()
                && !v4.is_link_local()
                && !v4.is_documentation()
                && a != 0
                && a < 224
                && !matches!(
                    (a, b, c),
                    (100, 64..=127, _) | (192, 88, 99) | (198, 18..=19, _)
                )
                && ((a, b, c) != (192, 0, 0) || matches!(d, 9 | 10))
        }
        IpAddr::V6(v6) => {
            let [a, b, ..] = v6.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

async fn resolved<I: Iterator<Item = SocketAddr>>(
    lookup: impl Future<Output = io::Result<I>>,
    limit: Duration,
) -> bool {
    let Ok(Ok(mut rows)) = tokio::time::timeout(limit, lookup).await else {
        return false;
    };
    rows.next().is_some_and(|row| public(row.ip())) && rows.all(|row| public(row.ip()))
}

pub(super) async fn permitted(address: &str, allow_private: bool) -> bool {
    let url = match navigation(address) {
        Err(_) => return false,
        Ok(None) => return true,
        Ok(Some(url)) => url,
    };
    if allow_private {
        return true;
    }
    let name = host(&url);
    if let Ok(ip) = name.parse::<IpAddr>() {
        return public(ip);
    }
    if name == "localhost" || name.ends_with(".localhost") {
        return false;
    }
    resolved(
        tokio::net::lookup_host((name, url.port_or_known_default().unwrap_or(80))),
        Duration::from_secs(3),
    )
    .await
}

#[cfg(test)]
#[tokio::test]
async fn dns_requires_a_nonempty_result_and_every_address_must_be_public() {
    let answer = |values: &[&str]| {
        std::future::ready(Ok(values
            .iter()
            .map(|s| s.parse().unwrap())
            .collect::<Vec<_>>()
            .into_iter()))
    };
    let limit = Duration::from_secs(1);
    assert!(resolved(answer(&["8.8.8.8:80", "[2606:4700:4700::1111]:443"]), limit).await);
    assert!(!resolved(answer(&["8.8.8.8:80", "[::1]:80"]), limit).await);
    assert!(!resolved(answer(&[]), limit).await);
    type Rows = std::vec::IntoIter<SocketAddr>;
    assert!(!resolved::<Rows>(std::future::pending(), Duration::ZERO).await);
    assert!(
        !resolved::<Rows>(
            std::future::ready(Err(io::ErrorKind::NotFound.into())),
            limit
        )
        .await
    );
}
