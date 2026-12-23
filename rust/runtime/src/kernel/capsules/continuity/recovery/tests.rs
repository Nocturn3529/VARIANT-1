use super::*;

#[test]
fn signed_offer_expires_and_identifies_both_heads_and_the_last_cell() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let artifacts = ArtifactStore::open(temp.path())?;
    let connection = Mutex::new(Connection::open_in_memory()?);
    let store = CapsuleStore::new(&artifacts, &connection)?;
    let db = store.continuity_db()?;
    db.execute_batch("CREATE TABLE kernel_generation_watermark(chat_id TEXT, generation INTEGER);
        CREATE TABLE kernel_cell_ledger(chat_id TEXT, sequence INTEGER, execution_id TEXT, kernel_generation INTEGER);
        CREATE TABLE kernel_cell_admission(payload_json TEXT);")?;
    let prior = json!({"mode":"unavailable","reason":UNVERIFIED,"revision":3,
                       "evidence_ref":format!("artifact://sha256/{}","2".repeat(64))});
    let unsigned = format!("artifact://sha256/{}", "3".repeat(64));
    let change = Change {
        chat: "A",
        owner: "owner",
        generation: 0,
        prior: &prior,
        unsigned: &unsigned,
    };
    let offer = change.issue(&db, 42)?;
    let proof = required(&offer, "proof")?;
    change.verify(&db, proof, 42)?;
    change.verify(&db, proof, 41 + LIFETIME_MS)?;
    assert!(change.verify(&db, proof, 42 + LIFETIME_MS).is_err());
    assert!(change.verify(&db, proof, 41).is_err());
    let mut replaced = prior.clone();
    replaced["evidence_ref"] = json!(format!("artifact://sha256/{}", "4".repeat(64)));
    let replacement = format!("artifact://sha256/{}", "5".repeat(64));
    for other in [
        Change {
            chat: "B",
            ..change
        },
        Change {
            owner: "another-owner",
            ..change
        },
        Change {
            generation: 1,
            ..change
        },
        Change {
            prior: &replaced,
            ..change
        },
        Change {
            unsigned: &replacement,
            ..change
        },
    ] {
        assert!(other.verify(&db, proof, 42).is_err());
    }
    db.execute("INSERT INTO kernel_generation_watermark VALUES ('B',1)", [])?;
    change.verify(&db, proof, 42)?;
    db.execute("INSERT INTO kernel_generation_watermark VALUES ('A',1)", [])?;
    assert!(change.verify(&db, proof, 42).is_err());
    let offer = change.issue(&db, 42)?;
    let proof = required(&offer, "proof")?;
    db.execute(
        "INSERT INTO kernel_cell_ledger VALUES ('A',1,'cell-1',1)",
        [],
    )?;
    assert!(change.verify(&db, proof, 42).is_err());
    Ok(())
}

#[test]
fn corrupt_signed_head_cannot_be_reset_or_replaced_by_an_ordinary_call() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let artifacts = ArtifactStore::open(temp.path())?;
    let connection = Mutex::new(Connection::open_in_memory()?);
    let store = CapsuleStore::new(&artifacts, &connection)?.with_defaults(true, true, None);
    let options = json!({"checkpoint_enabled":true});
    store.configure_checked("A", &options, Some(0))?;
    store.continuity_db()?.execute(
        "INSERT INTO kernel_continuity_evidence
        VALUES (2,'A','kernel_continuity_policy','invalid',zeroblob(32))",
        [],
    )?;
    let state = store.policy("A")?;
    assert_eq!(
        state["override"]["reason"],
        "continuity_policy_evidence_invalid"
    );
    assert_eq!(state["effective"]["restore_on_boot"], false);
    assert_eq!(state["effective"]["checkpoint_enabled"], false);
    assert!(store.policy_review("A", "owner", 0, &state)?.is_none());
    assert!(store.configure_checked("A", &options, None).is_err());
    assert!(store.reset_unverified("A", "owner", 0, 0, "n/a").is_err());
    assert_eq!(artifacts.list_scope("A", 2, POLICY)?.len(), 1);
    Ok(())
}
