use super::{delay, request, Delivery, Link, SendResult, ONLINE};
use crate::gateway::{config, ingress, text};
use anyhow::{ensure, Context, Result};
use reqwest::StatusCode;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::sleep;
use zeroize::Zeroizing;

fn url(link: &Link, method: &str) -> Zeroizing<String> {
    Zeroizing::new(format!(
        "{}/bot{}/{method}",
        link.endpoints.http("https://api.telegram.org"),
        link.credential.as_str()
    ))
}

fn positive(v: &Value) -> Result<String> {
    Ok(v.as_i64()
        .filter(|n| *n > 0)
        .context("invalid Telegram identity")?
        .to_string())
}

pub(super) async fn authenticate(link: &Link) -> Result<String> {
    let (status, body) = request(link.client.get(url(link, "getMe").as_str())).await?;
    ensure!(
        status == StatusCode::OK && body["ok"] == true && body["result"]["is_bot"] == true,
        "Telegram bot unavailable"
    );
    positive(&body["result"]["id"])
}

pub(super) fn message(update: &Value) -> Option<Value> {
    let m = &update["message"];
    let user = &m["from"];
    let chat = &m["chat"];
    if user["is_bot"] == true
        || !m["text"].is_string()
        || m.get("sender_chat").is_some()
        || [
            "photo",
            "video",
            "audio",
            "document",
            "animation",
            "voice",
            "video_note",
            "sticker",
        ]
        .iter()
        .any(|key| m.get(*key).is_some())
    {
        return None;
    }
    let chat_id = chat["id"].as_i64().filter(|n| *n != 0)?;
    let mut meta = json!({"chat_type":text(chat,"type"),"attachment_count":0});
    if m["is_topic_message"] == true {
        meta["message_thread_id"] = m["message_thread_id"].as_i64().filter(|n| *n > 0)?.into();
    }
    let label = |v: &Value, first: &str, second: &str| {
        v[first]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(text(v, second))
            .to_owned()
    };
    Some(
        json!({"adapter":"telegram","message_id":positive(&m["message_id"]).ok()?,
        "conversation_id":chat_id.to_string(),"user_id":positive(&user["id"]).ok()?,
        "text":text(m,"text").trim(),"user_name":label(user,"username","first_name"),
        "conversation_name":label(chat,"title","username"),"metadata":meta}),
    )
}

pub(super) async fn poll(link: &Link, settings: &Value) -> Result<()> {
    let wait = settings["poll_timeout"]
        .as_i64()
        .filter(|n| *n != 0)
        .unwrap_or(25)
        .clamp(5, 50);
    let mut offset = link.transport.cursor(&*link.proof).await?;
    loop {
        let (status, mut body) = request(
            link.client
                .get(url(link, "getUpdates").as_str())
                .timeout(Duration::from_secs(wait as u64 + 10))
                .query(&[
                    ("offset", offset.to_string()),
                    ("timeout", wait.to_string()),
                    ("allowed_updates", "[\"message\"]".to_owned()),
                ]),
        )
        .await?;
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            link.health().set(super::FAILED);
        }
        ensure!(
            status == StatusCode::OK && body["ok"] == true,
            "Telegram poll rejected"
        );
        let updates = body["result"]
            .as_array_mut()
            .context("invalid Telegram poll response")?;
        link.health().set(ONLINE);
        updates.sort_by_key(|v| v["update_id"].as_i64());
        for update in updates.iter() {
            let id = update["update_id"]
                .as_i64()
                .filter(|n| *n >= 0)
                .context("invalid Telegram update")?;
            if id < offset {
                continue;
            }
            let next = id.checked_add(1).context("invalid Telegram update")?;
            if let Some(envelope) = message(update) {
                link.transport
                    .receive_with_cursor(&*link.proof, &envelope, Some(next))
                    .await?;
            } else {
                link.transport
                    .run(move |state, adapter| {
                        ensure!(
                            config::enabled(&config::load(&state.config)?, adapter),
                            "adapter disabled"
                        );
                        state
                            .writer()?
                            .write(|db| ingress::advance(db, adapter, Some(next)))
                    })
                    .await?;
            }
            offset = next;
        }
        if updates.is_empty() {
            sleep(Duration::from_millis(100)).await;
        }
        link.settings().await?;
    }
}

pub(super) async fn send(link: &Link, delivery: &Delivery, bot: &str) -> Result<SendResult> {
    let id = &delivery.id;
    ensure!(
        id.conversation_id
            .parse::<i64>()
            .is_ok_and(|n| n != 0 && n.to_string() == id.conversation_id)
            && id
                .message_id
                .parse::<i64>()
                .is_ok_and(|n| n > 0 && n.to_string() == id.message_id),
        "invalid Telegram recipient"
    );
    let mut target = json!({"chat_id":id.conversation_id,"text":delivery.text,"reply_to_message_id":id.message_id});
    if let Some(thread) = delivery.route.message_thread_id {
        target["message_thread_id"] = thread.into();
    }
    let (status, body) = request(
        link.client
            .post(url(link, "sendMessage").as_str())
            .json(&target),
    )
    .await?;
    if status == StatusCode::TOO_MANY_REQUESTS && body["ok"] == false && body["error_code"] == 429 {
        return delay(&body["parameters"]["retry_after"]);
    }
    let reply = &body["result"];
    ensure!(
        status == StatusCode::OK
            && body["ok"] == true
            && reply["chat"]["id"]
                .as_i64()
                .is_some_and(|n| n.to_string() == id.conversation_id)
            && reply["message_thread_id"].as_u64() == delivery.route.message_thread_id
            && reply["from"]
                .get("id")
                .is_none_or(|v| positive(v).is_ok_and(|s| s == bot))
            && reply["reply_to_message"]
                .get("message_id")
                .is_none_or(|v| positive(v).is_ok_and(|s| s == id.message_id)),
        "Telegram receipt unavailable"
    );
    Ok(SendResult::Accepted(positive(&reply["message_id"])?))
}
