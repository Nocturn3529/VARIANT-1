use axum::{
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Router,
};
use reqwest::Client;
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle};

pub(in crate::models) fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .unwrap()
}

struct Seen(Method, Uri, HeaderMap, Bytes);

pub(in crate::models) struct Helper {
    pub(in crate::models) base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: JoinHandle<()>,
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Helper {
    pub(in crate::models) async fn start(replies: Vec<Response>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        assert!(!matches!(address.port(), 11434 | 8645 | 1234));
        let base = format!("http://{address}/v1");
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| {
                log.lock().unwrap().push(Seen(method, uri, headers, bytes));
                let response = replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| StatusCode::IM_A_TEAPOT.into_response());
                async { response }
            },
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { base, seen, task }
    }

    pub(in crate::models) fn submitted(&self) -> Vec<Value> {
        self.payloads(None)
    }

    pub(in crate::models) fn payloads(&self, bearer: Option<&str>) -> Vec<Value> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|request| request.0 == Method::POST)
            .map(|Seen(_, uri, headers, body)| {
                assert_eq!(uri.to_string(), "/v1/chat/completions");
                assert!(headers.get("authorization").map(|v| v.to_str().unwrap()) == bearer);
                for name in ["x-api-key", "x-goog-api-key", "cookie", "session_id"] {
                    assert!(!headers.contains_key(name));
                }
                serde_json::from_slice(body).unwrap()
            })
            .collect()
    }

    pub(in crate::models) fn check(&self, paths: &[&str]) {
        self.check_headers(paths, None)
    }

    pub(in crate::models) fn check_authorized(&self, paths: &[&str], bearer: &str) {
        self.check_headers(paths, Some(bearer))
    }

    fn check_headers(&self, paths: &[&str], bearer: Option<&str>) {
        let seen = self.seen.lock().unwrap();
        assert_eq!(seen.len(), paths.len());
        for (Seen(method, uri, headers, body), path) in seen.iter().zip(paths) {
            assert_eq!(method, Method::GET);
            assert_eq!(uri.to_string(), *path);
            assert!(body.is_empty());
            assert_eq!(headers["accept"], "application/json");
            assert!(headers.get("authorization").map(|v| v.to_str().unwrap()) == bearer);
            for name in headers.keys() {
                if name == "authorization" {
                    continue;
                }
                assert!(matches!(
                    name.as_str(),
                    "host" | "accept" | "connection" | "accept-encoding"
                ));
            }
        }
    }
}
