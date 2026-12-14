use super::*;
use crate::models::{desktop::fixture::Helper, ChatClient, ChatOptions};
use axum::{
    response::{IntoResponse, Response},
    Json,
};
use std::future::pending;
use tokio::sync::mpsc;

fn listing(helper: DesktopProvider) -> Vec<Response> {
    let model = helper.default_model();
    let models = Json(json!({"object":"list","data":[{"id":model}]})).into_response();
    match helper {
        DesktopProvider::Ollama => vec![
            Json(json!({"version":"0.15.1"})).into_response(),
            Json(json!({"models":[{"name":model,"model":model}]})).into_response(),
        ],
        DesktopProvider::Hermes => vec![
            Json(json!({"status":"ok","upstream":"Nous Portal","authenticated":true}))
                .into_response(),
            models,
        ],
        DesktopProvider::LmStudio => vec![models],
    }
}

fn close(response: &mut Response) {
    response
        .headers_mut()
        .insert("connection", HeaderValue::from_static("close"));
}

#[tokio::test]
async fn helper_check_never_combines_health_and_inventory_from_different_connections() {
    for helper in [DesktopProvider::Hermes, DesktopProvider::Ollama] {
        for disconnect in [false, true] {
            let mut replies = listing(helper);
            if disconnect {
                close(&mut replies[0]);
            }
            let server = Helper::start(replies).await;
            let mut check = Discovery::desktop(&json!({"cloud":{}}), helper).unwrap();
            check.target = server.base.clone();
            let models = check.fetch().await.models;
            if disconnect {
                server.check(&[match helper {
                    DesktopProvider::Ollama => "/api/version",
                    _ => "/health",
                }]);
                assert!(models.is_none());
            } else {
                assert_eq!(models.unwrap(), [helper.default_model()]);
            }
        }
    }
}

async fn send(helper: DesktopProvider, disconnect: bool) {
    let model = helper.default_model();
    let mut replies = listing(helper);
    if disconnect {
        close(replies.last_mut().unwrap());
    }
    replies.push(([("content-type","text/event-stream")],"data: {\"choices\":[{\"delta\":{\"content\":\"reply\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n").into_response());
    let server = Helper::start(replies).await;
    let mut profile = helper.profile(model, &json!({"id":model})).unwrap();
    profile.url = format!("{}/chat/completions", server.base);
    profile.base_url = server.base.clone();
    let request = profile
        .prepare(
            &[json!({"role":"user","content":"synthetic-private-text"})],
            &ChatOptions::default(),
        )
        .unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let result = ChatClient::loopback()
        .unwrap()
        .stream(request, tx, pending())
        .await;
    if disconnect {
        assert!(
            server.submitted().is_empty(),
            "{helper:?} transmitted after verification expired"
        );
        assert!(matches!(result, Err(ResponseError::Transport)));
    } else {
        assert_eq!(result.unwrap().text, "reply");
        assert_eq!(server.submitted().len(), 1);
    }
}

#[tokio::test]
async fn ollama_must_keep_its_verified_connection() {
    send(DesktopProvider::Ollama, false).await;
    send(DesktopProvider::Ollama, true).await;
}

#[tokio::test]
async fn lmstudio_must_keep_its_verified_connection() {
    send(DesktopProvider::LmStudio, false).await;
    send(DesktopProvider::LmStudio, true).await;
}

#[tokio::test]
async fn hermes_must_keep_its_verified_connection() {
    send(DesktopProvider::Hermes, false).await;
    send(DesktopProvider::Hermes, true).await;
}
