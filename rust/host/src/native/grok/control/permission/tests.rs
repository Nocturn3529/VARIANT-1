use super::*;

fn receipt(until: Instant) -> (Inbox, oneshot::Receiver<()>) {
    let (done, result) = oneshot::channel();
    let slot = Request {
        offer: Offer::parse(
            &json!({"id":3, "method":"session/request_permission",
            "params":{"sessionId":"sample", "toolCall":{"title":"Check availability"},
            "options":[{"optionId":"no","kind":"reject_once","name":"Refuse"}]}}),
            "sample",
        )
        .unwrap(),
        key: secret().unwrap(),
        until,
        answer: Some(Delivery {
            payload: vec![42],
            until,
            done,
        }),
    };
    (Inbox(Arc::new(Mutex::new(Some(slot)))), result)
}

#[test]
fn expiration_between_confirmation_and_dispatch_never_releases_the_answer() {
    let (expired, mut reply) = receipt(Instant::now());
    assert!(expired.next().is_err());
    drop(expired);
    assert_eq!(reply.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    let (live, mut reply) = receipt(Instant::now() + LIFETIME);
    let frame = live.next().unwrap().unwrap();
    assert!(live.next().unwrap().is_none());
    assert_eq!(frame.payload, [42]);
    frame.done.send(()).unwrap();
    assert_eq!(reply.try_recv(), Ok(()));
}

#[test]
fn ambiguous_keys_are_rejected_even_inside_arrays_and_after_decoding() {
    let original = br#"{"rawInput":[{"file":"first","retries":2},true,false,null,-1,2.5]}"#;
    assert!(serde_json::from_slice::<unique::Unambiguous>(original).is_ok());
    let changed = br#"{"rawInput":[{"file":"first","fil\u0065":"other"}]}"#;
    assert!(serde_json::from_slice::<unique::Unambiguous>(changed).is_err());
}
