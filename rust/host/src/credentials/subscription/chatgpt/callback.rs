use super::{identity::ISSUER, registration::client_id, INVALID};
use anyhow::{ensure, Result};
use futures_util::{stream::FuturesUnordered, StreamExt};
use std::{collections::HashSet, net::Ipv4Addr, time::Duration};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use zeroize::Zeroizing;

pub(super) struct Callback {
    listener: TcpListener,
    host: String,
}

pub(super) struct Code {
    pub client: String,
    pub code: Zeroizing<String>,
}

enum Outcome {
    Authorized(Code),
    Denied,
}

impl Callback {
    pub(super) async fn bind() -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let host = listener.local_addr()?.to_string();
        Ok(Self { listener, host })
    }

    pub(super) fn redirect(&self) -> String {
        format!("http://{}/auth/callback", self.host)
    }

    pub(super) async fn receive(self, state: &str, issued: Option<&str>) -> Result<Code> {
        ensure!(state.len() == 43, INVALID);
        // Browsers may preconnect without sending a request. Keep the socket count,
        // per-connection lifetime and memory bounded. Dropping this future closes all.
        let mut sockets = FuturesUnordered::new();
        loop {
            tokio::select! {
                biased;
                Some(answer) = sockets.next(), if !sockets.is_empty() => match answer {
                    Some(Outcome::Authorized(value)) => return Ok(value),
                    Some(Outcome::Denied) => anyhow::bail!("ChatGPT access declined."),
                    None => continue,
                },
                incoming = self.listener.accept(), if sockets.len() < 8 => {
                    let (stream, peer) = incoming?;
                    if peer.ip() == Ipv4Addr::LOCALHOST {
                        sockets.push(attempt(stream, &self.host, state, issued));
                    }
                }
            }
        }
    }
}

async fn attempt(
    mut stream: TcpStream,
    host: &str,
    state: &str,
    issued: Option<&str>,
) -> Option<Outcome> {
    let result = timeout(Duration::from_secs(2), async {
        let mut bytes = Zeroizing::new(vec![0; 16 * 1024]);
        let mut used: usize = 0;
        while used < bytes.len() {
            let start = used.saturating_sub(3);
            let count = stream.read(&mut bytes[used..]).await.ok()?;
            if count == 0 {
                return None;
            }
            used += count;
            if bytes[start..used].windows(4).any(|v| v == b"\r\n\r\n") {
                return parse(
                    std::str::from_utf8(&bytes[..used]).ok()?,
                    host,
                    state,
                    issued,
                );
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    let (status, body) = if result.is_some() {
        (
            "200 OK",
            "Return to VARIANT-1 to check the sign-in result. You can close this tab.",
        )
    } else {
        ("400 Bad Request", "Invalid sign-in response.")
    };
    let message = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: text/plain; charset=utf-8\r\n\
        Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
        Content-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    let _ = timeout(
        Duration::from_millis(250),
        stream.write_all(message.as_bytes()),
    )
    .await;
    result
}

fn parse(request: &str, host: &str, state: &str, issued: Option<&str>) -> Option<Outcome> {
    let mut lines = request.strip_suffix("\r\n\r\n")?.split("\r\n");
    let target = lines
        .next()?
        .strip_prefix("GET /auth/callback?")?
        .strip_suffix(" HTTP/1.1")?;
    if !target
        .bytes()
        .all(|b| b.is_ascii_graphic() && !b"?#;\\ ".contains(&b))
    {
        return None;
    }
    let mut headers = HashSet::new();
    for line in lines {
        let (name, value) = line.split_once(':')?;
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !value.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
        {
            return None;
        }
        let name = name.to_ascii_lowercase();
        let value = value.trim();
        let valid = match name.as_str() {
            "host" => value == host,
            "origin" => value == ISSUER,
            "referer" => {
                value == ISSUER
                    || value
                        .strip_prefix(ISSUER)
                        .is_some_and(|path| path.starts_with('/'))
            }
            "content-length" => value == "0",
            "transfer-encoding" | "forwarded" | "upgrade" | "expect" | "trailer" => false,
            _ => !name.starts_with("x-forwarded-") && !name.starts_with("proxy-"),
        };
        if !valid || !headers.insert(name) {
            return None;
        }
    }
    if !headers.contains("host") {
        return None;
    }
    let mut seen = HashSet::new();
    let mut response_client = None;
    let mut code = None;
    for pair in target.split('&') {
        let (name, raw) = pair.split_once('=')?;
        if !seen.insert(name) || raw.is_empty() {
            return None;
        }
        let decoded = decode(raw)?;
        match name {
            "state" if bool::from(decoded.as_bytes().ct_eq(state.as_bytes())) => {}
            "iss" if decoded.as_str() == ISSUER => {}
            "client_id"
                if client_id(&decoded) && issued.is_none_or(|id| id == decoded.as_str()) =>
            {
                response_client = Some(decoded.to_string());
            }
            "code" if decoded.len() <= 4096 && decoded.bytes().all(|b| b.is_ascii_graphic()) => {
                code = Some(decoded);
            }
            "scope" | "error" | "error_description" | "error_uri" => {}
            _ => return None,
        }
    }
    if !seen.contains("state") {
        return None;
    }
    if seen.contains("error") {
        return Some(Outcome::Denied);
    }
    if seen.contains("error_description") || seen.contains("error_uri") {
        return None;
    }
    Some(Outcome::Authorized(Code {
        code: code?,
        client: response_client.or_else(|| issued.map(str::to_owned))?,
    }))
}

fn decode(value: &str) -> Option<Zeroizing<String>> {
    let mut input = value.bytes();
    let mut bytes = Zeroizing::new(Vec::with_capacity(value.len()));
    while let Some(next) = input.next() {
        bytes.push(match next {
            b'%' => {
                let high = char::from(input.next()?).to_digit(16)?;
                let low = char::from(input.next()?).to_digit(16)?;
                ((high << 4) | low) as u8
            }
            b'+' => b' ',
            other => other,
        });
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    (!text.chars().any(char::is_control)).then(|| Zeroizing::new(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_the_exact_callback_origin_state_client_and_unique_fields() {
        let host = "127.0.0.1:50890";
        let client = "oaiapp_returning";
        let attempt = |query: &str, headers: &str, issued| {
            let wire =
                format!("GET /auth/callback?{query} HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n");
            parse(&wire, host, "original", issued)
        };
        let grant = "state=original&code=one%2Btime";
        let returned = attempt(grant, "", Some(client));
        assert!(matches!(returned, Some(Outcome::Authorized(code))
            if code.client == client && code.code.as_str() == "one+time"));
        assert!(attempt(grant, "", None).is_none());
        assert!(matches!(
            attempt("state=original&error=access_denied", "", None),
            Some(Outcome::Denied)
        ));
        for extra in [
            "&client_id=different",
            "&state=original",
            "&code=more",
            "&iss=https%3A%2F%2Fother.invalid",
            "&redirect_uri=http%3A%2F%2Flocalhost",
            "&scope=invalid%00value",
        ] {
            assert!(attempt(&format!("{grant}{extra}"), "", Some(client)).is_none());
        }
        for header in [
            "Host: 127.0.0.1:50890",
            "Origin: https://other.invalid",
            "Referer: https://auth.openai.com.other.invalid/",
            "Transfer-Encoding: chunked",
            "X-Forwarded-Host: other.invalid",
        ] {
            assert!(attempt(grant, &format!("{header}\r\n"), Some(client)).is_none());
        }
        assert!(attempt("state=other&error=access_denied", "", Some(client)).is_none());
    }
}
