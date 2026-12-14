use super::*;
use tokio::sync::mpsc;

fn request(provider: &str, id: &str) -> Request {
    Request::read(&json!({"provider":provider,"request_id":id,"expected_revision":1}))
}

#[tokio::test]
async fn only_the_owning_socket_can_cancel_and_an_old_guard_cannot_retire_its_successor() {
    let (out, _rx) = mpsc::channel(1);
    let oauth = OAuth::new();
    let owners = &oauth.owners;
    let first = request("minimax-oauth", "first");
    let next = request("minimax-oauth", "next");
    let other = request("minimax-oauth-cn", "other");
    let original = owners.claim("a", &first, out.clone()).unwrap().unwrap();
    let region = owners.claim("b", &other, out.clone()).unwrap().unwrap();
    assert!(owners.claim("b", &next, out.clone()).unwrap().is_none());
    assert!(!owners.cancel("b", &first));
    assert!(!owners.cancel("a", &next));
    assert!(original.live());
    let mut signal = original.cancellation();
    assert!(owners.cancel("a", &first));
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
    let base = json!({"type":"cloud:oauth:start","request_id":"account-1","provider":"minimax-oauth","open_browser":false,"expected_revision":0});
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
