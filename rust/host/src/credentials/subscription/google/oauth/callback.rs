use super::{valid_scope, visible, ISSUER};
use anyhow::{anyhow, ensure, Result};
use futures_util::{stream::FuturesUnordered, StreamExt};
use std::{
    collections::{HashMap, HashSet},
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use zeroize::Zeroizing;

const UNAVAILABLE: &str = "Google AI sign-in callback unavailable";
const MAX_REQUEST: usize = 16 * 1024;

pub(super) struct Callback {
    listener: TcpListener,
    address: SocketAddr,
}

enum Answer {
    Code(Zeroizing<String>),
    Denied,
}

impl Callback {
    pub(super) async fn bind(port: u16) -> Result<Self> {
        ensure!(port == 0 || port >= 1024, UNAVAILABLE);
        let (listener, expected) = match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Ok(listener) => (listener, port),
            Err(_) if port != 0 => (
                TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                    .await
                    .map_err(|_| anyhow!(UNAVAILABLE))?,
                0,
            ),
            Err(_) => return Err(anyhow!(UNAVAILABLE)),
        };
        let address = listener.local_addr().map_err(|_| anyhow!(UNAVAILABLE))?;
        ensure!(
            address.ip() == Ipv4Addr::LOCALHOST
                && address.port() >= 1024
                && (expected == 0 || expected == address.port()),
            UNAVAILABLE
        );
        Ok(Self { listener, address })
    }

    pub(super) fn redirect(&self) -> String {
        format!("http://{}/oauth-callback", self.address)
    }

    pub(super) async fn receive(self, state: &str) -> Result<Zeroizing<String>> {
        ensure!(
            self.listener.local_addr().ok() == Some(self.address),
            UNAVAILABLE
        );
        let host = self.address.to_string();
        let mut pending = FuturesUnordered::new();
        let (mut stream, answer) = loop {
            tokio::select! {
                biased;
                Some(result) = pending.next(), if !pending.is_empty() => {
                    if let Some(result) = result {
                        break result;
                    }
                }
                accepted = self.listener.accept(), if pending.len() < 8 => {
                    let (stream, peer) = accepted.map_err(|_| anyhow!(UNAVAILABLE))?;
                    if peer.ip() == Ipv4Addr::LOCALHOST && stream.local_addr().ok() == Some(self.address) {
                        pending.push(attempt(stream, &host, state));
                    }
                }
            }
        };
        drop(self.listener);
        drop(pending);
        reply(&mut stream, matches!(answer, Answer::Code(_))).await;
        match answer {
            Answer::Code(code) => Ok(code),
            Answer::Denied => Err(anyhow!("Google AI sign-in was declined")),
        }
    }
}

async fn attempt(mut stream: TcpStream, host: &str, state: &str) -> Option<(TcpStream, Answer)> {
    match timeout(Duration::from_secs(2), read(&mut stream, host, state)).await {
        Ok(Some(answer)) => Some((stream, answer)),
        _ => {
            reply(&mut stream, false).await;
            None
        }
    }
}

async fn read(stream: &mut TcpStream, host: &str, state: &str) -> Option<Answer> {
    let mut bytes = Zeroizing::new(vec![0; MAX_REQUEST]);
    let mut size = 0usize;
    while size < MAX_REQUEST {
        let start = size.saturating_sub(3);
        let count = stream.read(&mut bytes[size..]).await.ok()?;
        if count == 0 {
            break;
        }
        size += count;
        if bytes[start..size]
            .windows(4)
            .any(|chunk| chunk == b"\r\n\r\n")
        {
            return parse(std::str::from_utf8(&bytes[..size]).ok()?, host, state);
        }
    }
    None
}

async fn reply(stream: &mut TcpStream, accepted: bool) {
    let (status, body) = if accepted {
        ("200 OK", "You can close this tab and return to VARIANT-1.")
    } else {
        ("400 Bad Request", "The sign-in request was not accepted.")
    };
    let message = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Cache-Control: no-store\r\nPragma: no-cache\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\n\
         X-Content-Type-Options: nosniff\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let _ = timeout(
        Duration::from_millis(250),
        stream.write_all(message.as_bytes()),
    )
    .await;
}

fn parse(request: &str, host: &str, state: &str) -> Option<Answer> {
    let mut lines = request.strip_suffix("\r\n\r\n")?.split("\r\n");
    let query = lines
        .next()?
        .strip_prefix("GET /oauth-callback?")?
        .strip_suffix(" HTTP/1.1")?;
    if !query
        .bytes()
        .all(|b| b.is_ascii_graphic() && !b"#?;".contains(&b))
    {
        return None;
    }
    let mut seen = HashSet::new();
    for line in lines {
        let (name, value) = line.split_once(':')?;
        if name.len() > 64 || !value.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
            return None;
        }
        let name = name.to_ascii_lowercase();
        let value = value.trim();
        let valid = match name.as_str() {
            "host" => value == host,
            "origin" => value == ISSUER,
            "referer" => value.strip_prefix(ISSUER).is_some_and(|path| {
                path.is_empty() || (path.starts_with('/') && !path.contains(['#', '\\']))
            }),
            "content-length" => value == "0",
            "connection" => {
                value.eq_ignore_ascii_case("close") || value.eq_ignore_ascii_case("keep-alive")
            }
            "user-agent"
            | "accept"
            | "accept-language"
            | "accept-encoding"
            | "cache-control"
            | "pragma"
            | "dnt"
            | "priority"
            | "upgrade-insecure-requests"
            | "sec-gpc"
            | "sec-fetch-site"
            | "sec-fetch-mode"
            | "sec-fetch-user"
            | "sec-fetch-dest"
            | "sec-ch-ua"
            | "sec-ch-ua-mobile"
            | "sec-ch-ua-platform" => true,
            _ => false,
        };
        if !valid || !seen.insert(name) {
            return None;
        }
    }
    if !seen.contains("host") {
        return None;
    }
    let mut fields = HashMap::new();
    for pair in query.split('&') {
        let (name, raw) = pair.split_once('=')?;
        if raw.is_empty() || fields.contains_key(name) {
            return None;
        }
        let value = decode(raw)?;
        let valid = match name {
            "state" => raw == value.as_str() && bool::from(raw.as_bytes().ct_eq(state.as_bytes())),
            "code" => visible(&value, 4096) && !value.contains(['#', '?', '&', ';']),
            "iss" => value.as_str() == ISSUER,
            "scope" => valid_scope(&value),
            "authuser" => value.len() <= 10 && value.bytes().all(|b| b.is_ascii_digit()),
            "prompt" => matches!(
                value.as_str(),
                "consent" | "none" | "select_account" | "consent select_account"
            ),
            "hd" => {
                value.len() <= 255
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
            }
            "error" | "error_subtype" => {
                value.len() <= 128
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            }
            "error_description" => value.len() <= 2048,
            _ => false,
        };
        if !valid {
            return None;
        }
        fields.insert(name, value);
    }
    fields.get("state")?;
    match (fields.remove("code"), fields.contains_key("error")) {
        (Some(code), false)
            if !fields.contains_key("error_description")
                && !fields.contains_key("error_subtype") =>
        {
            Some(Answer::Code(code))
        }
        (None, true) => Some(Answer::Denied),
        _ => None,
    }
}

fn decode(raw: &str) -> Option<Zeroizing<String>> {
    let mut bytes = raw.bytes();
    let mut decoded = Zeroizing::new(Vec::with_capacity(raw.len()));
    while let Some(byte) = bytes.next() {
        decoded.push(match byte {
            b'%' => {
                let high = char::from(bytes.next()?).to_digit(16)?;
                let low = char::from(bytes.next()?).to_digit(16)?;
                ((high << 4) | low) as u8
            }
            b'+' => b' ',
            value => value,
        });
    }
    let value = std::str::from_utf8(&decoded).ok()?;
    (!value.chars().any(char::is_control)).then(|| Zeroizing::new(value.to_owned()))
}
