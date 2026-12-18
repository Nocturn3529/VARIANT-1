use super::super::identity::{expected_bot, pin_bot, require_fresh};
use super::{
    config, fixture, json, resolve, store, stored, view, Endpoints, Gateway, Result, Router,
};

fn inert_router() -> Router {
    Router {
        create: std::sync::Arc::new(|_| panic!("unexpected session creation")),
        dispatch: std::sync::Arc::new(|_| panic!("unexpected dispatch")),
        lookup: std::sync::Arc::new(|_| panic!("unexpected reconciliation")),
    }
}

#[tokio::test]
async fn unbound_cursor_is_quarantined_before_authentication_across_reopen() -> Result<()> {
    let (dir, gateway) = fixture("telegram")?;
    drop(gateway.transport("telegram", &[1; 32])?);
    {
        let mut state = gateway.state.lock().unwrap();
        let mut cfg = config::load(&state.config)?;
        cfg["adapters"]["discord"] = json!({"enabled":true});
        config::save(&state.config, &cfg)?;
        state.writer()?.db.execute(
            "INSERT INTO messaging_adapter_cursor VALUES('telegram',42,1)",
            [],
        )?;
    }
    drop(gateway);
    for _ in 0..2 {
        let gateway = Gateway::open(dir.path())?;
        let startup = || {
            gateway.start_with(
                inert_router(),
                std::sync::Arc::new(|name| match name {
                    "telegram" => resolve("telegram")(name),
                    "discord" => Ok(None),
                    _ => panic!("unexpected adapter"),
                }),
                Endpoints::Offline,
            )
        };
        let links = startup().await?;
        let listener = startup().await?;
        assert!(links.tasks.lock().await.is_empty());
        assert!(listener.tasks.lock().await.is_empty());
        let row = view(&gateway, "telegram").await;
        assert_eq!(row["running"], false);
        assert_eq!(row["connected"], false);
        assert_ne!(row["last_error"], "");
        let discord = gateway.transport("discord", &[2; 32])?;
        assert!(discord.enabled(&[2; 32]).await?);
        assert_eq!(view(&gateway, "discord").await["last_error"], "");
        listener.shutdown().await?;
        links.shutdown().await?;
        let mut state = gateway.state.lock().unwrap();
        let db = &state.writer()?.db;
        assert!(stored(db, "telegram", "bot_user_id")?.is_null());
        assert_eq!(
            db.query_row(
                "SELECT cursor FROM messaging_adapter_cursor WHERE adapter='telegram'",
                [],
                |row| row.get::<_, i64>(0),
            )?,
            42
        );
    }
    Ok(())
}

#[test]
fn prior_routes_pairings_and_each_durable_ledger_block_unowned_adoption() -> Result<()> {
    let (_dir, gateway) = fixture("telegram")?;
    drop(gateway.transport("telegram", &[3; 32])?);
    let mut state = gateway.state.lock().unwrap();
    let cfg = config::load(&state.config)?;
    let db = &state.writer()?.db;
    for name in ["telegram", "slack"] {
        for group in ["pending", "approved"] {
            let mut paired = cfg.clone();
            paired["pairing"][group] = json!([{"platform":name,"user_id":"7","request_id":"p"}]);
            assert!(require_fresh(db, &paired, name, None).is_err());
            require_fresh(db, &paired, "discord", None)?;
        }
        let mut routes = cfg.clone();
        routes["sessions"][format!("{name}:room:topic:12")] = "owned".into();
        assert!(require_fresh(db, &routes, name, None).is_err());
        require_fresh(db, &routes, "discord", None)?;
        for insert in [
            "INSERT INTO messaging_adapter_cursor VALUES(?1,0,1)",
            "INSERT INTO messaging_adapter_state VALUES(?1,'orphan','null',1)",
            "INSERT INTO messaging_ingress(adapter,conversation_id,message_id,request_fingerprint,payload_json,status,created_at,updated_at) VALUES(?1,'room','1','fingerprint','{}','admitted',1,1)",
            "INSERT INTO messaging_outbox(adapter,conversation_id,message_id,reply,status,created_at,updated_at) VALUES(?1,'room','1','pending','unknown_effect',1,1)",
            "INSERT INTO messaging_native_ticket VALUES('ticket','fingerprint',?1||':room','session')",
        ] {
            let tx = db.unchecked_transaction()?;
            tx.execute(insert, [name])?;
            assert!(require_fresh(&tx, &cfg, name, None).is_err(), "{insert}");
            require_fresh(&tx, &cfg, "discord", None)?;
            tx.rollback()?;
        }
    }
    Ok(())
}

#[test]
fn telegram_pin_rechecks_settings_and_preserves_existing_account() -> Result<()> {
    let (_dir, gateway) = fixture("telegram")?;
    drop(gateway.transport("telegram", &[4; 32])?);
    let mut state = gateway.state.lock().unwrap();
    let original = config::load(&state.config)?;
    let before = expected_bot(&mut state)?;
    assert!(before.is_none());
    let mut changed = original.clone();
    changed["sessions"]["telegram:room"] = "prior".into();
    config::save(&state.config, &changed)?;
    assert!(pin_bot(&mut state, before, "99").is_err());
    config::save(&state.config, &original)?;
    pin_bot(&mut state, None, "99")?;
    let pinned = expected_bot(&mut state)?;
    pin_bot(&mut state, pinned.clone(), "99")?;
    assert!(pin_bot(&mut state, pinned.clone(), "88").is_err());
    assert_eq!(expected_bot(&mut state)?, pinned);
    store(&state.writer()?.db, "telegram", "bot_user_id", &json!("88"))?;
    assert!(pin_bot(&mut state, pinned, "88").is_err());
    for bad in [json!(null), json!(""), json!("01"), json!("0"), json!(99)] {
        store(&state.writer()?.db, "telegram", "bot_user_id", &bad)?;
        assert!(expected_bot(&mut state).is_err());
        assert!(pin_bot(&mut state, None, "99").is_err());
    }
    Ok(())
}
