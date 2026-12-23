use anyhow::{anyhow, ensure, Result};
use futures_util::{stream::FuturesUnordered, StreamExt};
use std::{
    collections::HashSet,
    net::{Ipv4Addr, SocketAddr, TcpListener as Listener},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use zeroize::Zeroizing;

const UNAVAILABLE: &str = "xAI sign-in callback unavailable";
const MAX_REQUEST: usize = 16 * 1024;
const ORIGINS: [&str; 2] = ["https://accounts.x.ai", "https://auth.x.ai"];

pub(super) struct Callback {
    listener: Listener,
    address: SocketAddr,
}

enum Answer {
    Code(Zeroizing<String>),
    Denied,
}

impl Callback {
    pub(super) fn bind() -> Result<Self> {
        Self::open(56121)
    }

    #[cfg(test)]
    pub(super) fn bind_fixture() -> Result<Self> {
        Self::open(0)
    }

    #[cfg(test)]
    pub(super) fn addr(&self) -> SocketAddr {
        self.address
    }

    fn open(port: u16) -> Result<Self> {
        let listener =
            Listener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|_| anyhow!(UNAVAILABLE))?;
        listener
            .set_nonblocking(true)
            .map_err(|_| anyhow!(UNAVAILABLE))?;
        let address = listener.local_addr().map_err(|_| anyhow!(UNAVAILABLE))?;
        Ok(Self { listener, address })
    }

    pub(super) async fn receive(self, state: &str) -> Result<Zeroizing<String>> {
        ensure!(
            state.len() == 43
                && state
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            UNAVAILABLE
        );
        let host = self.address.to_string();
        let listener = TcpListener::from_std(self.listener).map_err(|_| anyhow!(UNAVAILABLE))?;
        let mut pending = FuturesUnordered::new();
        let (mut stream, answer) = loop {
            tokio::select! {
                biased;
                Some(result) = pending.next(), if !pending.is_empty() => {
                    if let Some(answer) = result {
                        break answer;
                    }
                }
                accepted = listener.accept(), if pending.len() < 8 => {
                    let (stream, peer) = accepted.map_err(|_| anyhow!(UNAVAILABLE))?;
                    if peer.ip() == Ipv4Addr::LOCALHOST {
                        pending.push(attempt(stream, &host, state));
                    }
                }
            }
        };
        drop(listener);
        drop(pending);
        reply(&mut stream, true).await;
        match answer {
            Answer::Code(code) => Ok(code),
            Answer::Denied => Err(anyhow!("xAI sign-in declined")),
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
        ("400 Bad Request", "Invalid sign-in request.")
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
        .strip_prefix("GET /callback?")?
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
            "origin" => ORIGINS.contains(&value),
            "referer" => ORIGINS.iter().any(|&origin| {
                value.strip_prefix(origin).is_some_and(|path| {
                    path.is_empty() || (path.starts_with('/') && !path.contains(['#', '\\']))
                })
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
    let (mut supplied, mut code, mut error, mut description) = (None, None, None, None);
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=')?;
        let slot = match name {
            "state" => &mut supplied,
            "code" => &mut code,
            "error" => &mut error,
            "error_description" => &mut description,
            _ => return None,
        };
        if value.is_empty() || slot.replace(value).is_some() {
            return None;
        }
    }
    if !bool::from(supplied?.as_bytes().ct_eq(state.as_bytes())) {
        return None;
    }
    match (code, error, description) {
        (Some(raw), None, None) => {
            let code = decode(raw)?;
            if code.len() > 4096
                || !code
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && !b"#?&;".contains(&b))
            {
                return None;
            }
            Some(Answer::Code(code))
        }
        (None, Some(error), info)
            if error.len() <= 128
                && error
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)) =>
        {
            if let Some(info) = info {
                decode(info)?;
            }
            Some(Answer::Denied)
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    const STATE: &str = "0123456789abcdefghijklmnopqrstuvwxyzABCDE-_";
    const HOST: &str = "127.0.0.1:47815";

    fn request(host: &str, query: &str) -> String {
        format!("GET /callback?{query} HTTP/1.1\r\nHost: {host}\r\n\r\n")
    }

    #[test]
    fn requires_a_single_bound_local_get_without_body_or_proxy() {
        let base = request(HOST, &format!("code=demo&state={STATE}"));
        for origin in ORIGINS {
            let valid = base.replace("Host:", &format!(
                "Origin: {origin}\r\nReferer: {origin}/\r\nSec-Fetch-Mode: navigate\r\nContent-Length: 0\r\nhOsT:"
            ));
            assert!(matches!(parse(&valid, HOST, STATE), Some(Answer::Code(_))));
        }
        for changed in [
            base.replace("GET ", "POST "),
            base.replace("GET ", "OPTIONS "),
            base.replace("/callback", "/callback/"),
            base.replace("/callback", "/cb/../callback"),
            base.replace("/callback", "/%63allback"),
            base.replace("/callback", &format!("http://{HOST}/callback")),
            base.replace(" HTTP/", "#fragment HTTP/"),
            base.replace("HTTP/1.1", "HTTP/1.0"),
            base.replace(HOST, "localhost:47815"),
            base.replace(HOST, "127.0.0.1:47816"),
            base.replace(HOST, "127.0.0.1:47815.example.invalid"),
            base.replace("Host:", "Host :"),
            base.replace("Host:", "Other:"),
            base.replace("\r\n", "\n"),
            format!("{base}body"),
            format!("{base}{base}"),
        ] {
            assert!(parse(&changed, HOST, STATE).is_none());
        }
        for header in [
            "HOST: 127.0.0.1:47815",
            "Origin: null",
            "Origin: https://auth.x.ai.evil.invalid",
            "Origin: https://auth.x.ai\r\norigin: https://auth.x.ai",
            "Referer: https://accounts.x.ai@other.invalid/",
            "Content-Length: 1",
            "Content-Type: application/json",
            "Transfer-Encoding: chunked",
            "Forwarded: for=127.0.0.1",
            "X-Forwarded-Host: 127.0.0.1:47815",
            "X-Original-URL: /callback",
            "Via: 1.1 proxy",
            "Connection: upgrade",
            "User-Agent: browser\r\n continuation",
            "Accept: text/plain\ninvalid",
        ] {
            let changed = base.replace("Host:", &format!("{header}\r\nHost:"));
            assert!(parse(&changed, HOST, STATE).is_none());
        }
    }

    #[test]
    fn rejects_ambiguous_or_malformed_responses() {
        let check = |query: &str| parse(&request(HOST, query), HOST, STATE);
        for fields in [
            "",
            "code=",
            "code=+",
            "code=a+b",
            "code=%",
            "code=%0",
            "code=%gg",
            "code=%FF",
            "code=%0d%0a",
            "code=%00",
            "code=%23fragment",
            "code=x%26code=y",
            "code=x;code=y",
            "code=x&code=y",
            "code=x&%63ode=y",
            "code=x&state=other",
            "code=x&error=denied",
            "error=",
            "error=&code=x",
            "error=denied&error=denied",
            "code=x&error_description=extra",
            "error=denied&error_description=%00",
            "error=denied&error_description=x&error_description=y",
            "code=x&redirect_uri=other",
            "code=x&",
            "code=x&scope=a",
        ] {
            assert!(check(&format!("state={STATE}&{fields}")).is_none());
        }
        for fields in [
            "code=x".to_string(),
            format!("state={STATE}"),
            format!("code=x&state={STATE}&state={STATE}"),
            format!("error=denied&state={STATE}x"),
            format!("code={}&state={STATE}", "x".repeat(4097)),
        ] {
            assert!(check(&fields).is_none());
        }
        assert!(matches!(
            check(&format!(
                "error=access_denied&state={STATE}&error_description=no+thanks"
            )),
            Some(Answer::Denied)
        ));
    }

    async fn send(address: SocketAddr, query: &str, code: u16) {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = request(&address.to_string(), query);
        let (head, end) = request.as_bytes().split_at(request.len() - 2);
        stream.write_all(head).await.unwrap();
        tokio::task::yield_now().await;
        stream.write_all(end).await.unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with(&format!("HTTP/1.1 {code} ")));
        for header in [
            "Connection: close",
            "Cache-Control: no-store",
            "Referrer-Policy: no-referrer",
            "Content-Security-Policy: default-src 'none'",
        ] {
            assert!(reply.contains(header));
        }
        assert!(!reply.contains(STATE));
        assert!(!reply.contains("private"));
    }

    #[tokio::test]
    async fn stale_and_duplicate_submissions_do_not_consume_the_first_valid_answer() {
        let callback = Callback::bind_fixture().unwrap();
        let addr = callback.addr();
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
        assert!(Listener::bind(addr).is_err());
        let (code, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(callback.receive(STATE), async {
                let _preconnect = TcpStream::connect(addr).await.unwrap();
                let stale = STATE.replace('A', "a");
                send(addr, &format!("state={stale}&error=private"), 400).await;
                send(addr, &format!("state={stale}&code=private"), 400).await;
                send(addr, &format!("state={STATE}&code=private&code=x"), 400).await;
                send(addr, &format!("state={STATE}&code=private%2B%2f%3D"), 200).await;
            })
        })
        .await
        .unwrap();
        assert_eq!(code.unwrap().as_str(), "private+/=");
        assert!(TcpStream::connect(addr).await.is_err());
    }

    #[tokio::test]
    async fn authenticated_denial_stops_without_echoing_private_fields() {
        let callback = Callback::bind_fixture().unwrap();
        let addr = callback.addr();
        let query = format!("state={STATE}&error=access_denied&error_description=private");
        let (response, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(callback.receive(STATE), send(addr, &query, 200))
        })
        .await
        .unwrap();
        let error = response.unwrap_err();
        assert_eq!(error.to_string(), "xAI sign-in declined");
        assert!(!format!("{error:?}").contains("private"));
        assert!(TcpStream::connect(addr).await.is_err());
    }

    #[tokio::test]
    async fn cancellation_releases_the_listener_and_partial_requests() {
        let callback = Callback::bind_fixture().unwrap();
        let addr = callback.addr();
        timeout(Duration::from_secs(5), async {
            let mut pending = Box::pin(callback.receive(STATE));
            let mut stream = tokio::select! {
                _ = &mut pending => panic!("incomplete request ended the callback"),
                partial = async {
                    let mut stream = TcpStream::connect(addr).await.unwrap();
                    stream.write_all(b"GET /callback?code=private").await.unwrap();
                    send(addr, "state=stale&code=private", 400).await;
                    stream
                } => partial,
            };
            drop(pending);
            assert!(!matches!(stream.read(&mut [0; 1]).await, Ok(1)));
            assert!(TcpStream::connect(addr).await.is_err());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn invalid_expected_states_drop_the_bound_port_immediately() {
        for invalid in [
            String::new(),
            "a".repeat(42),
            "a".repeat(44),
            STATE.replace('_', "="),
        ] {
            let callback = Callback::bind_fixture().unwrap();
            let addr = callback.addr();
            let response = timeout(Duration::from_secs(1), callback.receive(&invalid))
                .await
                .unwrap();
            assert_eq!(response.unwrap_err().to_string(), UNAVAILABLE);
            assert!(TcpStream::connect(addr).await.is_err());
        }
    }
}
