use super::{delay, request, store, stored, Delivery, Link, SendResult, ONLINE};
use crate::gateway::{identifier, text};
use anyhow::{bail, ensure, Context, Result};
use futures_util::{stream::FuturesUnordered, SinkExt, StreamExt};
use reqwest::{
    header::{HeaderValue, AUTHORIZATION},
    StatusCode,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use tokio::{
    net::TcpStream,
    time::{interval_at, timeout, Duration, Instant, MissedTickBehavior},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Message},
    MaybeTlsStream, WebSocketStream,
};
use zeroize::Zeroizing;

const ORIGIN: &str = "wss://gateway.discord.gg";
const HTTP: &str = "https://discord.com";
const WAIT: Duration = Duration::from_secs(20);
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn header(link: &Link) -> Result<HeaderValue> {
    let token = Zeroizing::new(format!("Bot {}", link.credential.as_str()));
    let mut header = HeaderValue::from_str(&token)
        .ok()
        .context("invalid Discord credential")?;
    header.set_sensitive(true);
    Ok(header)
}

pub(super) fn snowflake(value: &str) -> Result<&str> {
    ensure!(
        !value.is_empty()
            && !value.starts_with('0')
            && value.bytes().all(|n| n.is_ascii_digit())
            && value.parse::<u64>().is_ok(),
        "invalid Discord identity"
    );
    Ok(value)
}

pub(super) async fn authenticate(link: &Link) -> Result<String> {
    let url = format!("{}/api/v10/users/@me", link.endpoints.http(HTTP));
    let (code, v) = request(link.client.get(url).header(AUTHORIZATION, header(link)?)).await?;
    ensure!(
        code == StatusCode::OK && v["bot"] == true,
        "Discord bot unavailable"
    );
    Ok(snowflake(text(&v, "id"))?.to_owned())
}

pub(super) fn origin(s: &str) -> Result<String> {
    let candidate = reqwest::Url::parse(s)
        .ok()
        .context("invalid Discord resume URL")?;
    let host = candidate.host_str().context("invalid Discord gateway")?;
    ensure!(
        candidate.scheme() == "wss"
            && candidate.username().is_empty()
            && candidate.password().is_none()
            && candidate.port().is_none()
            && candidate.path() == "/"
            && candidate.query().is_none()
            && candidate.fragment().is_none()
            && (host == "gateway.discord.gg"
                || host
                    .strip_suffix(".discord.gg")
                    .and_then(|v| v.strip_prefix("gateway-"))
                    .is_some_and(|v| !v.is_empty()
                        && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))),
        "untrusted Discord gateway"
    );
    Ok(format!("wss://{host}"))
}

struct Resume {
    url: String,
    session: String,
    sequence: Option<u64>,
}

impl Resume {
    fn new() -> Self {
        Self {
            url: ORIGIN.into(),
            session: String::new(),
            sequence: None,
        }
    }

    async fn load(link: &Link) -> Result<Self> {
        link.transport
            .run(|state, name| {
                let db = &state.writer()?.db;
                let id = stored(db, name, "session_id")?;
                let sequence = stored(db, name, "sequence")?.as_u64();
                let url = stored(db, name, "resume_gateway_url")?;
                let Ok(session) = identifier(id.as_str().unwrap_or_default()) else {
                    return Ok(Self::new());
                };
                let Ok(url) = origin(url.as_str().unwrap_or(ORIGIN)) else {
                    return Ok(Self::new());
                };
                if sequence.is_none() {
                    return Ok(Self::new());
                }
                Ok(Self {
                    url,
                    session: session.into(),
                    sequence,
                })
            })
            .await
    }

    async fn persist(&self, link: &Link, reset: bool) -> Result<()> {
        let session = self.session.clone();
        let url = self.url.clone();
        let sequence = self.sequence;
        link.transport
            .run(move |state, name| {
                state.writer()?.write(|db| {
                    if reset {
                        store(db, name, "session_id", &json!(session))?;
                        store(db, name, "resume_gateway_url", &json!(url))?;
                    } else {
                        ensure!(
                            stored(db, name, "session_id")? == session,
                            "Discord session changed"
                        );
                    }
                    store(db, name, "sequence", &json!(sequence))
                })
            })
            .await
    }
}

pub(super) fn message(
    data: &Value,
    bot: &str,
    mentions_only: bool,
) -> Option<(Value, Vec<super::media::Source>)> {
    let author = &data["author"];
    let user = snowflake(text(author, "id")).ok()?;
    if user == bot || author["bot"] == true || data.get("webhook_id").is_some() {
        return None;
    }
    let guild = if data["guild_id"].is_null() {
        ""
    } else {
        snowflake(text(data, "guild_id")).ok()?
    };
    let mentioned = data["mentions"]
        .as_array()
        .is_some_and(|users| users.iter().any(|a| a["id"] == bot));
    let reply = data["referenced_message"]["author"]["id"] == bot;
    if mentions_only && !guild.is_empty() && !mentioned && !reply {
        return None;
    }
    let content = text(data, "content")
        .replace(&format!("<@{bot}>"), "")
        .replace(&format!("<@!{bot}>"), "");
    let name = author["global_name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(text(author, "username"));
    Some((
        json!({"adapter":"discord","message_id":snowflake(text(data,"id")).ok()?,
        "conversation_id":snowflake(text(data,"channel_id")).ok()?,"user_id":user,"user_name":name,
        "text":content.trim(),"reply_to":text(&data["message_reference"],"message_id"),
        "metadata":{"guild_id":guild,"attachment_count":0,"mentioned":mentioned,"reply_to_bot":reply}}),
        super::media::discord(data)?,
    ))
}

async fn send_frame(socket: &mut Socket, frame: Value) -> Result<()> {
    timeout(WAIT, socket.send(Message::Text(frame.to_string().into())))
        .await?
        .ok()
        .context("Discord gateway unavailable")?;
    Ok(())
}

async fn event(socket: &mut Socket) -> Result<Value> {
    loop {
        match socket.next().await.and_then(Result::ok) {
            Some(Message::Text(text)) => return Ok(serde_json::from_str(&text)?),
            Some(Message::Ping(_) | Message::Pong(_)) => continue,
            Some(Message::Close(Some(reason))) => {
                return Ok(json!({"op":-1,"close":u16::from(reason.code)}));
            }
            _ => bail!("Discord gateway interrupted"),
        }
    }
}

pub(super) async fn session(link: &Link, settings: &Value, bot: &str) -> Result<()> {
    let mut resume = Resume::load(link).await?;
    let gateway = format!(
        "{}/?v=10&encoding=json",
        link.endpoints.websocket(&resume.url)
    );
    let config = WebSocketConfig::default()
        .max_message_size(Some(8 << 20))
        .max_frame_size(Some(8 << 20));
    let (mut socket, _) = timeout(
        WAIT,
        connect_async_with_config(gateway, Some(config), false),
    )
    .await?
    .ok()
    .context("Discord gateway unavailable")?;
    let hello = timeout(WAIT, event(&mut socket)).await??;
    ensure!(hello["op"] == 10, "Discord hello expected");
    let ms = hello["d"]["heartbeat_interval"]
        .as_f64()
        .filter(|n| n.is_finite() && (100.0..=180000.).contains(n))
        .context("invalid Discord heartbeat")?;
    let period = Duration::from_secs_f64(ms / 1000.);
    let mut heart = interval_at(Instant::now() + period, period);
    heart.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut awaiting = false;
    let mut ready = false;
    let auth = if let Some(sequence) = resume.sequence {
        json!({"op":6,"d":{"token":link.credential.as_str(),"session_id":resume.session,"seq":sequence}})
    } else {
        let intents = settings["intents"]
            .as_u64()
            .filter(|n| *n > 0)
            .unwrap_or(512 | 4096 | 32768);
        json!({"op":2,"d":{"token":link.credential.as_str(),"intents":intents,
            "properties":{"os":std::env::consts::OS,"browser":"variant1","device":"variant1"}}})
    };
    send_frame(&mut socket, auth).await?;
    let deadline = Instant::now() + WAIT;
    let mut downloads = FuturesUnordered::new();
    let mut backlog = VecDeque::<Vec<u8>>::new();
    let mut queued = 0;
    loop {
        let pkt = tokio::select! {
            biased;
            _=tokio::time::sleep_until(deadline),if !ready=>bail!("Discord handshake timed out"),
            _=heart.tick()=>{
                ensure!(!awaiting,"Discord heartbeat lost");
                send_frame(&mut socket,json!({"op":1,"d":resume.sequence})).await?;
                awaiting=true;
                continue
            },
            Some(result)=downloads.next(),if !downloads.is_empty()=>{
                resume.sequence=Some(result?);
                resume.persist(link,false).await?;
                continue;
            },
            _=std::future::ready(()),if downloads.is_empty() && !backlog.is_empty()=>{
                let next=backlog.pop_front().context("missing deferred event")?;
                queued-=next.len();
                serde_json::from_slice(&next)?
            }
            packet=event(&mut socket)=>packet?,
        };
        match pkt["op"].as_i64().context("invalid Discord event")? {
            7 => return Ok(()),
            9 => {
                if pkt["d"] != true {
                    Resume::new().persist(link, true).await?;
                }
                return Ok(());
            }
            -1 => {
                if matches!(pkt["close"].as_u64(), Some(4004 | 4010..=4014)) {
                    link.health().set(super::FAILED);
                }
                if matches!(pkt["close"].as_u64(), Some(4007 | 4009)) {
                    Resume::new().persist(link, true).await?;
                }
                bail!("Discord gateway closed");
            }
            1 => send_frame(&mut socket, json!({"op":1,"d":resume.sequence})).await?,
            11 => awaiting = false,
            0 => {
                if !downloads.is_empty() {
                    let encoded = serde_json::to_vec(&pkt)?;
                    queued += encoded.len();
                    ensure!(
                        queued <= 16 << 20 && backlog.len() < 64,
                        "Discord media queue full"
                    );
                    backlog.push_back(encoded);
                    continue;
                }
                let sequence = pkt["s"].as_u64().context("invalid Discord sequence")?;
                let kind = text(&pkt, "t");
                let data = &pkt["d"];
                if kind == "READY" {
                    ensure!(
                        !ready && data["user"]["id"] == bot,
                        "Discord principal changed"
                    );
                    resume.session = identifier(text(data, "session_id"))?.into();
                    resume.url = origin(data["resume_gateway_url"].as_str().unwrap_or(ORIGIN))?;
                } else {
                    ensure!(!resume.session.is_empty(), "missing Discord session");
                    if kind == "RESUMED" {
                        ensure!(
                            !ready && resume.sequence.is_some_and(|last| sequence >= last),
                            "invalid Discord resume sequence"
                        );
                    } else if resume.sequence.is_some_and(|last| sequence <= last) {
                        continue;
                    }
                    if kind == "MESSAGE_CREATE" {
                        let cfg = link.settings().await?;
                        if let Some(input) = message(data, bot, cfg["mention_only"] == true) {
                            if !input.1.is_empty() {
                                downloads.push(async move {
                                    super::media::receive(link, input, None).await?;
                                    Ok::<_, anyhow::Error>(sequence)
                                });
                                continue;
                            }
                            super::media::receive(link, input, None).await?;
                        }
                    }
                }
                resume.sequence = Some(sequence);
                resume.persist(link, kind == "READY").await?;
                if matches!(kind, "READY" | "RESUMED") {
                    ready = true;
                    link.health().set(ONLINE);
                }
            }
            _ => (),
        }
    }
}

pub(super) async fn send(link: &Link, delivery: &Delivery, bot: &str) -> Result<SendResult> {
    let channel = snowflake(&delivery.id.conversation_id)?;
    let id = snowflake(&delivery.id.message_id)?;
    let target = format!(
        "{}/api/v10/channels/{channel}/messages",
        link.endpoints.http(HTTP)
    );
    let body = json!({"content":delivery.text,"message_reference":{"message_id":id,"fail_if_not_exists":false},
        "allowed_mentions":{"parse":[],"replied_user":false}});
    let (status, response) = request(
        link.client
            .post(target)
            .header(AUTHORIZATION, header(link)?)
            .json(&body),
    )
    .await?;
    if status == StatusCode::TOO_MANY_REQUESTS {
        return delay(&response["retry_after"]);
    }
    ensure!(
        status == StatusCode::OK
            && response["channel_id"] == channel
            && response["author"].get("id").is_none_or(|v| v == bot)
            && response["message_reference"]
                .get("message_id")
                .is_none_or(|v| v == id),
        "Discord receipt unavailable"
    );
    Ok(SendResult::Accepted(
        snowflake(text(&response, "id"))?.to_owned(),
    ))
}
