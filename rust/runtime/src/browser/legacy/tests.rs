use super::*;
use rusqlite::params;
use std::fs;
use tempfile::{tempdir, TempDir};

const CHAT: &str = "chat-δ";
const ID: &str = "profile_0123456789abcdef0123456789abcdef";
const SESSION: &str = "browser_fedcba9876543210fedcba9876543210";
const OTH_ID: &str = "profile_fedcba9876543210fedcba9876543210";
const OTH_SESSION: &str = "browser_0123456789abcdef0123456789abcdef";

struct Fixture {
    _root: TempDir,
    db: PathBuf,
    profiles: PathBuf,
    dir: PathBuf,
    selection: Value,
}

impl Fixture {
    fn new(selection: Value) -> Self {
        let root = tempdir().unwrap();
        let home = Directory::open(root.path(), false).unwrap().path;
        let db = home.join("browser-fabric.sqlite3");
        let profiles = home.join("profiles");
        let dir = profiles.join(ID);
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("
            CREATE TABLE browser_profile(profile_id TEXT PRIMARY KEY, name TEXT, kind TEXT,scope_key TEXT,persistent INTEGER,
                user_data_dir TEXT,state TEXT,revision INTEGER,scope_json TEXT,metadata_json TEXT);
            CREATE TABLE browser_session(session_id TEXT PRIMARY KEY,profile_id TEXT,kind TEXT,state TEXT,generation INTEGER,
                revision INTEGER,scope_json TEXT,metadata_json TEXT);
            CREATE TABLE browser_preference(owner_id TEXT PRIMARY KEY,selection_json TEXT,state_json TEXT);
        ").unwrap();
        let value = Self {
            _root: root,
            db,
            profiles,
            dir,
            selection,
        };
        value.insert(CHAT, ID, SESSION);
        value
    }

    fn open(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn insert(&self, chat: &str, id: &str, session: &str) {
        let conn = self.open();
        let path = self.profiles.join(id);
        fs::create_dir_all(&path).unwrap();
        let key = format!(
            "{:x}",
            Sha256::digest(canonical(self.selection.clone()).unwrap())
        );
        let name = format!("selected-{}", &key[..16]);
        let scope = json!({"chat_id":chat}).to_string();
        let mut metadata = json!({});
        if self.selection["mode"] == "personal" {
            let source = json!({"browser_id":self.selection["browser_id"],"profile_id":self.selection["profile_id"]});
            fs::create_dir(path.join("Default")).unwrap();
            fs::write(path.join(SNAPSHOT), source.to_string()).unwrap();
            metadata["personal_source"] = source;
            metadata["personal_source"]["user_data_dir"] =
                "/unavailable-source-no-discovery".into();
        }
        let session_meta = json!({"owner_kind":"chat","owner_id":chat,"selection_key":key,"browser_settings":self.selection});
        conn.execute(
            "INSERT INTO browser_profile VALUES(?,?,'managed',?,1,?,'active',1,?,?)",
            params![
                id,
                name,
                scope,
                path.to_str().unwrap(),
                scope,
                metadata.to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO browser_session VALUES(?,?,'managed','active',1,1,?,?)",
            params![session, id, scope, session_meta.to_string()],
        )
        .unwrap();
    }

    fn profile(&self) -> Result<Option<PathBuf>> {
        profile(&self.db, &self.profiles, CHAT, &self.selection)
    }
    fn recordings(&self) -> Result<Vec<(PathBuf, String, bool)>> {
        recordings(&self.db, &self.profiles, CHAT)
    }
}

#[test]
fn exact_owner_and_selection_only_from_existing_read_only_store() {
    let f = Fixture::new(json!({"mode":"managed","headed":false}));
    let data = fs::read(&f.db).unwrap();
    assert_eq!(f.profile().unwrap().as_ref(), Some(&f.dir));
    assert_eq!(
        profile(&f.db, &f.profiles, "other", &f.selection).unwrap(),
        None
    );
    assert_eq!(
        profile(&f.db, &f.profiles, CHAT, &json!({"mode":"managed"})).unwrap(),
        None
    );
    assert_eq!(fs::read(&f.db).unwrap(), data);
    assert_eq!(fs::read_dir(f.db.parent().unwrap()).unwrap().count(), 2);
    let absent = f.profiles.join("missing/absent.sqlite3");
    assert_eq!(
        profile(&absent, &f.profiles, CHAT, &f.selection).unwrap(),
        None
    );
    assert!(!absent.parent().unwrap().exists());
    f.insert(CHAT, OTH_ID, OTH_SESSION);
    assert!(f.profile().is_err());
}

#[test]
fn exact_chat_and_settings_required_across_all_provenance_fields() {
    for change in [
        "UPDATE browser_profile SET scope_json='{\"chat_id\":\"other\"}'",
        "UPDATE browser_profile SET scope_key='{\"chat_id\":\"other\"}'",
        "UPDATE browser_session SET scope_json='{\"chat_id\":\"other\"}'",
        "UPDATE browser_session SET metadata_json=json_set(metadata_json,'$.owner_id','other')",
        "UPDATE browser_session SET metadata_json=json_set(metadata_json,'$.owner_kind','goal')",
        "UPDATE browser_session SET metadata_json=json_set(metadata_json,'$.browser_settings.mode','personal')",
        "UPDATE browser_session SET metadata_json=json_set(metadata_json,'$.selection_key','wrong')",
        "UPDATE browser_profile SET name='unverified'",
        "UPDATE browser_profile SET state='retired'",
        "UPDATE browser_profile SET user_data_dir='/outside'",
        "UPDATE browser_profile SET profile_id='..'; UPDATE browser_session SET profile_id='..'",
        "UPDATE browser_session SET session_id='browser_../other'",
        "DELETE FROM browser_session",
    ] {
        let f=Fixture::new(json!({"mode":"managed"}));
        f.open().execute_batch(change).unwrap();
        assert!(f.profile().is_err(),"{change}");
    }
}

#[test]
fn explicit_adoption_is_only_for_a_plain_managed_profile() {
    let f = Fixture::new(json!({"mode":"managed"}));
    let conn = f.open();
    conn.execute_batch(
        "UPDATE browser_profile SET name='earlier';
        UPDATE browser_session SET metadata_json='{}'",
    )
    .unwrap();
    assert_eq!(f.profile().unwrap(), None);
    conn.execute(
        "INSERT INTO browser_preference VALUES(?,?,?)",
        params![
            CHAT,
            f.selection.to_string(),
            json!({"adopted_profile_id":ID}).to_string()
        ],
    )
    .unwrap();
    assert_eq!(f.profile().unwrap().as_ref(), Some(&f.dir));
    assert_eq!(
        profile(
            &f.db,
            &f.profiles,
            CHAT,
            &json!({"mode":"managed","record_sessions":false})
        )
        .unwrap(),
        None
    );
    fs::write(f.dir.join(SNAPSHOT), "{}").unwrap();
    assert!(f.profile().is_err());
}

#[test]
fn copy_picker_checks_ownership_scope_marker_identity_and_ambiguity() {
    let f = Fixture::new(
        json!({"mode":"personal","browser_id":"browser_A","profile_id":"personal_B","headed":false,"click_timeout_s":3}),
    );
    let scope = json!({"chat_id":CHAT});
    let list = || copies(&f.db, &f.profiles, CHAT, &scope).unwrap();
    assert_eq!(list(), vec![f.selection.clone()]);
    assert!(copies(&f.db, &f.profiles, "other", &scope).is_err());
    assert!(
        copies(&f.db, &f.profiles, "other", &json!({"chat_id":"other"}))
            .unwrap()
            .is_empty()
    );
    let marker = f.dir.join(SNAPSHOT);
    let bytes = fs::read(&marker).unwrap();
    fs::write(&marker, "{}").unwrap();
    assert!(list().is_empty());
    fs::write(&marker, bytes).unwrap();
    f.open()
        .execute(
            "UPDATE browser_session SET scope_json=json_set(scope_json,'$.branch_id','old')",
            [],
        )
        .unwrap();
    assert!(list().is_empty());
    let current = json!({"chat_id":CHAT,"branch_id":"old"});
    assert_eq!(copies(&f.db, &f.profiles, CHAT, &current).unwrap().len(), 1);
    f.insert(CHAT, OTH_ID, OTH_SESSION);
    assert!(copies(&f.db, &f.profiles, CHAT, &current)
        .unwrap()
        .is_empty());
}

#[test]
fn personal_snapshot_requires_matching_owner_marker_and_existing_default() {
    let f =
        Fixture::new(json!({"mode":"personal","browser_id":"browser_A","profile_id":"personal_B"}));
    assert_eq!(f.profile().unwrap().as_ref(), Some(&f.dir));
    let marker = f.dir.join(SNAPSHOT);
    let bytes = fs::read(&marker).unwrap();
    fs::remove_file(&marker).unwrap();
    assert!(f.profile().is_err());
    fs::write(
        &marker,
        r#"{"profile_id":"personal_B","browser_id":"browser_C"}"#,
    )
    .unwrap();
    assert!(f.profile().is_err());
    fs::write(&marker, bytes).unwrap();
    fs::remove_dir(f.dir.join("Default")).unwrap();
    assert!(f.profile().is_err());
    fs::create_dir(f.dir.join("Default")).unwrap();
    f.open()
        .execute("UPDATE browser_profile SET metadata_json='{}'", [])
        .unwrap();
    assert!(f.profile().is_err());
}

#[test]
fn cloud_prior_holder_is_retained_across_interruption_and_must_match_provider() {
    let f = Fixture::new(json!({"mode":"cloud","cloud_provider":"browser-use"}));
    assert!(f.profile().unwrap().is_none());
    let lease = f.dir.join("cloud-lease.json");
    for state in ["creating", "unknown", "active", "closed"] {
        let mut receipt = json!({"provider":"browser-use","state":state});
        if state == "active" {
            receipt["id"] = "known".into();
        }
        let raw = receipt.to_string();
        fs::write(&lease, &raw).unwrap();
        assert_eq!(
            f.profile().unwrap().as_ref(),
            (state != "closed").then_some(&f.dir)
        );
        assert_eq!(fs::read_to_string(&lease).unwrap(), raw);
    }
    fs::write(
        &lease,
        r#"{"provider":"firecrawl","state":"active","id":"unrelated"}"#,
    )
    .unwrap();
    assert!(f.profile().is_err());
}

#[test]
fn recording_folders_are_limited_to_matching_session_and_both_chat_scopes() {
    let f = Fixture::new(json!({"mode":"managed","record_sessions":true}));
    f.insert("other", OTH_ID, OTH_SESSION);
    let owned = f.dir.join("recordings").join(SESSION);
    fs::create_dir_all(&owned).unwrap();
    fs::create_dir_all(f.profiles.join(OTH_ID).join("recordings").join(OTH_SESSION)).unwrap();
    fs::create_dir_all(f.dir.join("recordings").join(OTH_SESSION)).unwrap();
    assert_eq!(
        f.recordings().unwrap(),
        vec![(owned.clone(), SESSION.to_owned(), true)]
    );
    f.open()
        .execute(
            "UPDATE browser_session SET state='closed' WHERE session_id=?",
            [SESSION],
        )
        .unwrap();
    assert_eq!(
        f.recordings().unwrap(),
        vec![(owned, SESSION.to_owned(), true)]
    );
    f.open()
        .execute(
            "UPDATE browser_session SET profile_id=? WHERE session_id=?",
            [OTH_ID, SESSION],
        )
        .unwrap();
    assert!(f.recordings().is_err());
}

#[test]
fn reads_durable_wal_updates_without_inventing_missing_sidecars() {
    let f = Fixture::new(json!({"mode":"managed"}));
    let conn = f.open();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
        UPDATE browser_session SET metadata_json=json_set(metadata_json,'$.owner_id','other')",
    )
    .unwrap();
    assert!(f.profile().is_err());
    conn.execute(
        "UPDATE browser_session SET metadata_json=json_set(metadata_json,'$.owner_id',?)",
        [CHAT],
    )
    .unwrap();
    assert_eq!(f.profile().unwrap().as_ref(), Some(&f.dir));
    let folder = f.db.parent().unwrap();
    let orphan = folder.join("orphan.sqlite3");
    fs::copy(&f.db, &orphan).unwrap();
    fs::copy(
        folder.join("browser-fabric.sqlite3-wal"),
        folder.join("orphan.sqlite3-wal"),
    )
    .unwrap();
    assert!(profile(&orphan, &f.profiles, CHAT, &f.selection).is_err());
    assert!(!folder.join("orphan.sqlite3-shm").exists());
    drop(conn);
    assert!(f.profile().unwrap().is_some());
    for suffix in ["wal", "shm", "journal"] {
        assert!(!folder
            .join(format!("browser-fabric.sqlite3-{suffix}"))
            .exists());
    }
}

#[cfg(unix)]
#[test]
fn no_database_directory_or_recording_link_can_escape_the_owned_root() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new(json!({"mode":"managed"}));
    let link = f.profiles.join("database-link");
    symlink(&f.db, &link).unwrap();
    assert!(profile(&link, &f.profiles, CHAT, &f.selection).is_err());
    let outside = f.profiles.join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, f.dir.join("recordings")).unwrap();
    assert!(f.recordings().is_err());
    symlink(&outside, f.dir.join("Default")).unwrap();
    assert!(f.profile().is_err());
    fs::rename(&f.dir, f.profiles.join("old")).unwrap();
    symlink(&outside, &f.dir).unwrap();
    assert!(f.profile().is_err());
}

#[test]
fn a_timeout_change_cannot_duplicate_a_pending_project_lease() {
    let f =
        Fixture::new(json!({"mode":"cloud","cloud_provider":"browserbase","project_id":"first"}));
    let lease = f.dir.join("cloud-lease.json");
    fs::write(
        &lease,
        r#"{"provider":"browserbase","state":"active","id":"known"}"#,
    )
    .unwrap();
    let mut changed = f.selection.clone();
    changed["command_timeout_s"] = 25.into();
    assert!(profile(&f.db, &f.profiles, CHAT, &changed).is_err());
    let mut other = changed.clone();
    other["project_id"] = "second".into();
    assert!(profile(&f.db, &f.profiles, CHAT, &other).unwrap().is_none());
    fs::write(
        &lease,
        r#"{"provider":"browserbase","state":"closed","id":"known"}"#,
    )
    .unwrap();
    assert!(profile(&f.db, &f.profiles, CHAT, &changed)
        .unwrap()
        .is_none());
}

#[test]
fn mismatched_branch_workspace_and_session_scope_are_never_reused() {
    let f = Fixture::new(json!({"mode":"managed"}));
    let scope = json!({"chat_id":CHAT,"branch_id":"one","workspace_revision":5});
    let key = json!({"chat_id":CHAT,"branch_id":"one"});
    let conn = f.open();
    conn.execute(
        "UPDATE browser_profile SET scope_json=?,scope_key=?",
        params![scope.to_string(), key.to_string()],
    )
    .unwrap();
    assert!(f.recordings().is_err());
    let other = json!({"chat_id":CHAT,"branch_id":"two","workspace_revision":5});
    conn.execute(
        "UPDATE browser_session SET scope_json=?",
        [other.to_string()],
    )
    .unwrap();
    assert!(f.recordings().is_err());
    conn.execute(
        "UPDATE browser_session SET scope_json=?",
        [scope.to_string()],
    )
    .unwrap();
    let (_, pins) = bound_profile(&f.db, &f.profiles, CHAT, &f.selection)
        .unwrap()
        .unwrap();
    assert!(permits(&pins, &scope));
    assert!(!permits(&pins, &other));
    assert!(!permits(&pins, &key));
    conn.execute(
        "UPDATE browser_profile SET scope_key=?",
        [other.to_string()],
    )
    .unwrap();
    assert!(f.recordings().is_err());
}
