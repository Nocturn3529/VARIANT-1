use super::*;
use tokio::sync::mpsc;

fn request(provider: &str, id: &str) -> Request {
    Request::read(&json!({"provider":provider,"request_id":id,"expected_revision":1}))
}

#[tokio::test]
async fn only_the_owning_socket_can_cancel_and_an_old_guard_cannot_retire_its_successor() {
    let (out, _rx) = mpsc::channel(1);
    let oauth = OAuth::new(false);
    let owners = &oauth.owners;
    let first = request("minimax-oauth", "first");
    let next = request("minimax-oauth", "next");
    let other = request("minimax-oauth-cn", "other");
    let original = owners.claim("a", &first, out.clone()).unwrap().unwrap();
    let region = owners.claim("b", &other, out.clone()).unwrap().unwrap();
    assert!(owners.claim("b", &next, out.clone()).unwrap().is_none());
    assert_eq!(owners.cancel("b", &first), None);
    assert_eq!(owners.cancel("a", &next), None);
    assert!(original.live());
    let mut signal = original.cancellation();
    assert_eq!(owners.cancel("a", &first), Some(()));
    assert!(*signal.wait_for(|v| *v).await.unwrap());
    assert!(!original.live());
    assert!(owners.claim("a", &first, out.clone()).is_err());
    let active = owners.claim("b", &next, out.clone()).unwrap().unwrap();
    assert!(original
        .commit::<()>(|| panic!("revoked callback ran"))
        .is_err());
    drop(original);
    oauth.disconnect("a");
    assert!(active.live() && region.live());
    assert_eq!(active.commit(|| Ok(42)).unwrap(), 42);
    assert!(active
        .commit::<()>(|| panic!("duplicate callback ran"))
        .is_err());
    oauth.shutdown();
    assert!(!region.live());
    assert!(owners.claim("c", &first, out).is_err());
}

#[test]
fn cancelled_disconnected_closed_and_failed_saves_cannot_authorize_an_edit() {
    let (out, rx) = mpsc::channel(1);
    let owners = Owners::default();
    let first = request("minimax-oauth", "one");
    let old = owners.claim("peer", &first, out.clone()).unwrap().unwrap();
    owners.end(Some("peer"));
    let current = owners.claim("peer", &first, out.clone()).unwrap().unwrap();
    drop(old);
    assert!(current.live());
    assert!(current
        .commit::<()>(|| anyhow::bail!("simulated full disk"))
        .is_err());
    drop(current);
    assert!(owners.idle(&first.provider));
    assert!(owners.claim("peer", &first, out.clone()).is_err());
    let fresh = owners
        .claim("peer", &request("minimax-oauth", "two"), out)
        .unwrap()
        .unwrap();
    drop(rx);
    assert!(fresh
        .commit::<()>(|| panic!("closed socket committed"))
        .is_err());
}

#[test]
fn request_correlation_never_accepts_supplied_secrets_or_destinations() {
    let base = json!({"type":"cloud:oauth:start","request_id":"account-1","provider":"chatgpt","registration_id":"","open_browser":false,"expected_revision":0});
    assert!(Request::read(&base).accepts(&base));
    for (k, v) in [
        ("token", json!("account-1")),
        ("base_url", json!("http://127.0.0.1")),
        ("expected_revision", json!(true)),
        ("open_browser", json!(1)),
        ("request_id", json!("one\ntwo")),
        ("provider", json!("minimax")),
    ] {
        let mut bad = base.clone();
        bad[k] = v;
        let parsed = Request::read(&bad);
        assert!(!parsed.accepts(&bad));
        if k == "token" {
            assert!(parsed.id.is_empty());
        }
    }
}

#[test]
fn chatgpt_requires_a_display_only_pkce_flow_and_an_explicit_registration_and_revision() {
    let start = json!({"type":"cloud:oauth:start","provider":"chatgpt","registration_id":"",
        "request_id":"plan-1","open_browser":false,"expected_revision":0});
    assert!(Request::read(&start).accepts(&start));
    for key in ["open_browser", "expected_revision", "registration_id"] {
        let mut stale = start.clone();
        stale.as_object_mut().unwrap().remove(key);
        assert!(!Request::read(&stale).accepts(&stale));
    }
    for (key, value) in [
        ("open_browser", json!(true)),
        ("registration_id", json!("arbitrary_client")),
        ("registration_id", json!("A".repeat(16))),
        ("client_id", json!("untrusted")),
        ("auth_flow", json!("codex_cli")),
        ("account_id", json!("other")),
        ("endpoint", json!("http://127.0.0.1:1")),
    ] {
        let mut forged = start.clone();
        forged[key] = value;
        assert!(!Request::read(&forged).accepts(&forged));
    }
}

#[test]
fn packaged_and_source_only_allow_a_local_disconnect_for_legacy_connections() {
    for provider in [
        "xai",
        subscription::google::PROVIDER,
        subscription::WORKSPACE,
        "openai-codex",
        "minimax-oauth",
        "minimax-oauth-cn",
    ] {
        for packaged in [true, false] {
            let auth = OAuth::new(packaged);
            let base = json!({"type":"cloud:oauth:disconnect","provider":provider,"request_id":"local-remove","expected_revision":2});
            assert!(auth.accepts(&Request::read(&base), &base));
            for (key, value) in [
                ("type", json!("cloud:oauth:start")),
                ("expected_revision", json!(-1)),
                ("provider", json!(provider.to_uppercase())),
                ("personal_use_confirmed", json!(true)),
                ("accept_key_fallback", json!(true)),
                ("expected_policy", json!("subscription_only")),
                ("expected_client_id", json!("untrusted")),
                ("allow_free_enrollment", json!(false)),
                ("request_id", json!("")),
            ] {
                let mut msg = base.clone();
                msg[key] = value;
                assert!(
                    !auth.accepts(&Request::read(&msg), &msg),
                    "{provider} {key}"
                );
            }
        }
    }
}

#[tokio::test]
async fn simultaneous_refreshes_share_one_attempt_and_failed_backoff_is_per_login() {
    let gate = Mutex::new(RefreshGate::default());
    let now = Instant::now();
    let attempt = |id: &'static str, at, ok| {
        let gate = &gate;
        async move {
            let mut state = gate.lock().await;
            if !state.ready(id, at) {
                return false;
            }
            state.begin(id.into(), at);
            tokio::task::yield_now().await;
            state.finish(ok, at);
            true
        }
    };
    let at = |seconds| now + Duration::from_secs(seconds);
    assert_eq!(
        tokio::join!(attempt("A", now, false), attempt("A", now, false)),
        (true, false)
    );
    assert!(!attempt("A", at(14), false).await);
    assert!(attempt("A", at(15), false).await);
    assert!(!attempt("A", at(44), false).await);
    assert!(attempt("A", at(45), false).await);
    assert!(attempt("B", at(46), true).await);
    assert!(!attempt("B", at(47), true).await);
    assert!(attempt("B", at(61), true).await);
}

#[test]
fn abandoned_refresh_or_failed_publication_cannot_reuse_a_previous_success() {
    let mut gate = RefreshGate::default();
    let now = Instant::now();
    gate.begin("A".into(), now);
    gate.finish(true, now);
    assert!(gate.usable);
    let second = now + Duration::from_secs(16);
    gate.begin("A".into(), second);
    assert!(!gate.ready("A", second) && !gate.usable);
    gate.finish(false, second);
    assert!(!gate.usable);
    let third = second + Duration::from_secs(20);
    gate.begin("A".into(), third);
    gate.finish(false, third);
    assert!(!gate.ready("A", third) && !gate.usable);
    assert!(gate.ready("B", third));
}
