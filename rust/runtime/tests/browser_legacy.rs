use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};
use variant1_runtime::{
    artifacts::files::Directory, bridge::Cancellation, browser::BrowserRuntime,
};

const OWNER: &str = "chat-α";
const OTHER: &str = "chat-β";
const MARKER: &str = ".variant1-profile-snapshot.json";
const SCHEMA:&str="
    CREATE TABLE browser_preference(
        owner_id TEXT PRIMARY KEY,selection_json TEXT NOT NULL,state_json TEXT NOT NULL DEFAULT '{}',
        revision INTEGER NOT NULL,updated_at REAL NOT NULL);
    CREATE TABLE browser_profile(
        profile_id TEXT PRIMARY KEY,name TEXT NOT NULL,kind TEXT NOT NULL,scope_key TEXT NOT NULL,
        persistent INTEGER NOT NULL,user_data_dir TEXT NOT NULL DEFAULT '',state TEXT NOT NULL,
        revision INTEGER NOT NULL CHECK(revision>0),scope_json TEXT NOT NULL,metadata_json TEXT NOT NULL,
        created_at REAL NOT NULL,updated_at REAL NOT NULL,last_error TEXT NOT NULL DEFAULT '',
        UNIQUE(kind,name,scope_key));
    CREATE TABLE browser_session(
        session_id TEXT PRIMARY KEY,profile_id TEXT NOT NULL REFERENCES browser_profile(profile_id),
        kind TEXT NOT NULL,state TEXT NOT NULL,generation INTEGER NOT NULL CHECK(generation>0),
        revision INTEGER NOT NULL CHECK(revision>0),current_target_id TEXT NOT NULL DEFAULT '',
        headless INTEGER NOT NULL,capabilities_json TEXT NOT NULL,scope_json TEXT NOT NULL,
        metadata_json TEXT NOT NULL,created_at REAL NOT NULL,updated_at REAL NOT NULL,
        closed_at REAL NOT NULL DEFAULT 0,last_error TEXT NOT NULL DEFAULT '');";

fn managed() -> Value {
    json!({"mode":"managed","headed":false,"record_sessions":true})
}

fn personal() -> Value {
    json!({"mode":"personal","headed":false,"browser_id":"browser_0123456789abcdef01234567",
        "profile_id":"personal_0123456789abcdef01234567"})
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    db: PathBuf,
    profiles: PathBuf,
}

struct Row {
    dir: PathBuf,
    session: String,
}

impl Row {
    fn recording(&self, name: &str) -> Result<PathBuf> {
        let dir = self.dir.join("recordings").join(&self.session);
        fs::create_dir_all(&dir)?;
        let file = dir.join(name);
        fs::write(&file, b"legacy")?;
        Ok(file)
    }
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let base = Directory::open(temp.path(), false)?.path;
        let root = base.join("profile Δ");
        let browser = root.join("data/browser");
        let profiles = browser.join("profiles");
        fs::create_dir_all(&profiles)?;
        let db = browser.join("browser-fabric.sqlite3");
        Connection::open(&db)?.execute_batch(SCHEMA)?;
        Ok(Self {
            _temp: temp,
            root,
            db,
            profiles,
        })
    }

    fn insert(&self, id: u32, chat: &str, selection: &Value) -> Result<Row> {
        let profile = format!("profile_{id:032x}");
        let session = format!("browser_{id:032x}");
        let dir = self.profiles.join(&profile);
        fs::create_dir(&dir)?;
        let sorted = selection
            .as_object()
            .unwrap()
            .iter()
            .collect::<BTreeMap<_, _>>();
        let key = digest(serde_json::to_vec(&sorted)?);
        let name = format!("selected-{}", &key[..16]);
        let scope_key = json!({"chat_id":chat}).to_string();
        let scope =
            json!({"chat_id":chat,"workspace_revision":0,"kernel_generation":0}).to_string();
        let mut meta = json!({});
        if selection["mode"] == "personal" {
            let owner =
                json!({"browser_id":selection["browser_id"],"profile_id":selection["profile_id"]});
            fs::create_dir(dir.join("Default"))?;
            fs::write(dir.join(MARKER), owner.to_string())?;
            meta["personal_source"] = owner;
            meta["personal_source"]["user_data_dir"] = json!(self.root.join("unavailable-source"));
            meta["personal_source"]["directory_name"] = json!("Default");
        }
        let session_meta = json!({"owner_kind":"chat","owner_id":chat,
            "selection_key":key,"browser_settings":selection});
        let db = Connection::open(&self.db)?;
        db.execute(
            "INSERT INTO browser_profile VALUES(?,?,'managed',?,1,?,'active',1,?,?,1,1,'')",
            params![
                profile,
                name,
                scope_key,
                dir.to_str().context("Non-UTF8 temp path")?,
                scope,
                meta.to_string()
            ],
        )?;
        db.execute(
            "INSERT INTO browser_session VALUES(?,?,'managed','closed',1,2,'',1,'[]',?,?,1,2,2,'')",
            params![session, profile, scope, session_meta.to_string()],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO browser_preference VALUES(?,?,?,1,2)",
            params![
                chat,
                selection.to_string(),
                json!({"state":"idle","browser_session_id":session}).to_string()
            ],
        )?;
        Ok(Row { dir, session })
    }

    fn passive(&self) -> Result<BrowserRuntime> {
        let app = self.root.with_file_name("synthetic-app");
        Ok(BrowserRuntime::open(&app, &self.root, true)?.loopback_only())
    }
}

#[test]
fn mixed_recordings_are_scoped_to_the_matching_profile_and_session() -> Result<()> {
    let f = Fixture::new()?;
    let first = f.insert(1, OWNER, &managed())?;
    let second = f.insert(2, OTHER, &managed())?;
    Connection::open(&f.db)?.execute(
        "UPDATE browser_session SET state='active',closed_at=0 WHERE session_id=?",
        [&first.session],
    )?;
    let old = first.recording("legacy.webm")?;
    second.recording("foreign.webm")?;
    first.recording("extra.json")?;
    let stray = first.dir.join("recordings").join(&second.session);
    fs::create_dir_all(&stray)?;
    fs::write(stray.join("wrong-session.webm"), b"wrong")?;
    let native_id = format!("session_{:032x}", 3);
    let fresh = f
        .profiles
        .join("native")
        .join(digest(OWNER))
        .join("recordings")
        .join(&native_id);
    fs::create_dir_all(&fresh)?;
    fs::write(fresh.join("current.webm"), b"current")?;
    let db = fs::read(&f.db)?;
    let runtime = f.passive()?;
    let rows = runtime.recordings(OWNER)?;
    ensure!(rows.len() == 2);
    ensure!(rows
        .iter()
        .any(|v| v["path"].as_str().map(Path::new) == Some(old.as_path())
            && v["complete"] == true
            && v["session_id"] == first.session
            && v["bytes"] == 6));
    ensure!(rows.iter().any(|v| v["name"] == "current.webm"
        && v["complete"] == false
        && v["session_id"] == native_id
        && v["bytes"] == 7));
    fs::write(fresh.join("complete"), [])?;
    ensure!(runtime
        .recordings(OWNER)?
        .iter()
        .all(|v| v["complete"] == true));
    let others = runtime.recordings(OTHER)?;
    ensure!(others.len() == 1 && others[0]["name"] == "foreign.webm");
    ensure!(runtime.recordings("unknown")?.is_empty());
    ensure!(runtime.recordings("@default").is_err());
    ensure!(fs::read(&f.db)? == db);
    Ok(())
}

#[test]
fn invalid_recording_ownership_fails_only_for_the_affected_chat() -> Result<()> {
    let updates = [
        "UPDATE browser_session SET metadata_json=json_set(metadata_json,'$.owner_id','stranger') WHERE rowid=1",
        "UPDATE browser_profile SET scope_key='{\"chat_id\":\"stranger\"}' WHERE rowid=1",
        "UPDATE browser_session SET profile_id=(SELECT profile_id FROM browser_profile WHERE rowid=2) WHERE rowid=1",
        "UPDATE browser_profile SET user_data_dir=(SELECT user_data_dir FROM browser_profile WHERE rowid=2) WHERE rowid=1",
        "UPDATE browser_session SET session_id='browser_../elsewhere' WHERE rowid=1",
    ];
    for update in updates {
        let f = Fixture::new()?;
        f.insert(1, OWNER, &managed())?.recording("affected.webm")?;
        f.insert(2, OTHER, &managed())?.recording("other.webm")?;
        Connection::open(&f.db)?.execute_batch(update)?;
        let db = fs::read(&f.db)?;
        let runtime = f.passive()?;
        ensure!(runtime.recordings(OWNER).is_err());
        let valid = runtime.recordings(OTHER)?;
        ensure!(valid.len() == 1 && valid[0]["name"] == "other.webm");
        ensure!(fs::read(&f.db)? == db && !f.profiles.join("native").exists());
    }
    Ok(())
}

fn eligible(runtime: &BrowserRuntime, chat: &str, selection: &Value) -> bool {
    runtime.available_catalog_for(chat, selection)["modes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "personal")
}

fn verify_personal(f: &Fixture, runtime: &BrowserRuntime) -> Result<()> {
    let who = personal();
    let row = f.insert(3, OWNER, &who)?;
    let db = fs::read(&f.db)?;
    ensure!(eligible(runtime, OWNER, &who));
    ensure!(!eligible(runtime, OTHER, &who) && !eligible(runtime, "@default", &who));
    for key in ["browser_id", "profile_id"] {
        let mut changed = who.clone();
        changed[key] = json!(format!("different_{key}"));
        ensure!(!eligible(runtime, OWNER, &changed));
    }
    let marker = row.dir.join(MARKER);
    let original = fs::read(&marker)?;
    fs::write(
        &marker,
        json!({"browser_id":"other","profile_id":who["profile_id"]}).to_string(),
    )?;
    ensure!(!eligible(runtime, OWNER, &who));
    fs::remove_file(&marker)?;
    ensure!(!eligible(runtime, OWNER, &who));
    fs::write(&marker, original)?;
    fs::remove_dir(row.dir.join("Default"))?;
    ensure!(!eligible(runtime, OWNER, &who));
    fs::create_dir(row.dir.join("Default"))?;
    ensure!(eligible(runtime, OWNER, &who));
    ensure!(fs::read(&f.db)? == db && !f.root.join("unavailable-source").exists());
    let conn = Connection::open(&f.db)?;
    conn.execute(
        "UPDATE browser_session SET scope_json='{\"chat_id\":\"stranger\"}' WHERE session_id=?",
        [row.session],
    )?;
    drop(conn);
    ensure!(!eligible(runtime, OWNER, &who) && !eligible(runtime, "stranger", &who));
    Ok(())
}

async fn page(mut socket: TcpStream) -> Result<()> {
    let mut data = [0; 8192];
    let mut size = 0;
    while !data[..size].windows(4).any(|w| w == b"\r\n\r\n") {
        let n = socket.read(&mut data[size..]).await?;
        ensure!(n != 0);
        size += n;
    }
    let script = if data[..size].starts_with(b"GET /seed ") {
        "localStorage.fixture='prior-profile';"
    } else {
        ""
    };
    let body = format!(
        "<!doctype html><script>{script}document.title=localStorage.fixture || 'fresh-profile';</script>"
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await?;
    Ok(())
}

async fn pages() -> Result<(String, JoinSet<()>)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        let mut requests = JoinSet::new();
        while let Ok((socket, peer)) = listener.accept().await {
            while requests.try_join_next().is_some() {}
            if peer.ip().is_loopback() && requests.len() < 16 {
                requests.spawn(timeout(Duration::from_secs(2), page(socket)));
            }
        }
    });
    Ok((url, tasks))
}

async fn open(runtime: &BrowserRuntime, chat: &str, url: &str, expected: &str) -> Result<()> {
    let command = json!({"action":"new_page","owner_chat_id":chat,"run_id":"run-test",
        "tab_id":"url:fixture","url":url});
    let response = runtime
        .execute_scoped(
            command,
            managed(),
            json!({"chat_id":chat,"workspace_revision":3,"kernel_generation":1}),
            Cancellation::default(),
        )
        .await?;
    ensure!(
        response["ok"] == true && response["target"]["shown"] == false,
        "Headless launch failed ({})",
        response["code"]
    );
    ensure!(
        response["target"]["title"] == expected,
        "Unexpected persistent browser state"
    );
    if chat == OWNER {
        let stale = runtime
            .execute_scoped(
                json!({"owner_chat_id":chat,"run_id":"run-test","action":"tabs"}),
                managed(),
                json!({"chat_id":chat,"workspace_revision":4,"kernel_generation":1}),
                Cancellation::default(),
            )
            .await?;
        ensure!(
            stale["code"] == "PROFILE_SCOPE_CHANGED",
            "A new workspace cannot observe a pinned browser"
        );
    }
    runtime.release(chat).await
}

async fn run(app: &Path, profile: &Path, origin: &str, seed: bool) -> Result<Vec<Value>> {
    let runtime = BrowserRuntime::open(app, profile, false)?.loopback_only();
    let result = timeout(Duration::from_secs(60), async {
        if seed {
            open(&runtime, OWNER, &format!("{origin}/seed"), "prior-profile").await?;
        } else {
            open(&runtime, OWNER, &format!("{origin}/read"), "prior-profile").await?;
            open(&runtime, OTHER, &format!("{origin}/read"), "fresh-profile").await?;
        }
        runtime.recordings(OWNER)
    })
    .await;
    timeout(Duration::from_secs(25), runtime.shutdown()).await??;
    result?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires VARIANT1_TEST_PLAYWRIGHT_ROOT, pinned headless Chromium and ffmpeg"]
async fn existing_python_profile_reopens_in_place_and_preserves_recordings() -> Result<()> {
    let app = PathBuf::from(
        env::var_os("VARIANT1_TEST_PLAYWRIGHT_ROOT").context("Explicit local driver required")?,
    );
    ensure!(
        app.is_absolute()
            && app.canonicalize()?
                == Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .canonicalize()?
    );
    for key in [
        "VARIANT1_BROWSER_PROFILE_ROOT",
        "VARIANT1_BROWSER_FABRIC_DB",
    ] {
        ensure!(
            env::var_os(key).is_none(),
            "Browser storage overrides must be unset"
        );
    }
    let f = Fixture::new()?;
    let first = f.insert(1, OWNER, &managed())?;
    let second = f.insert(2, OTHER, &managed())?;
    second.recording("foreign.webm")?;
    let (origin, mut tasks) = pages().await?;
    let seed = f.root.with_file_name("seed");
    let recorded = run(&app, &seed, &origin, true).await?;
    let video = recorded
        .first()
        .and_then(|v| v["path"].as_str())
        .context("No seed recording")?;
    let sources = seed
        .join("data/browser/profiles/native")
        .join(digest(OWNER))
        .join("profiles");
    let compact = cfg!(windows) && !sources.try_exists()?;
    let mut dirs = fs::read_dir(if compact {
        seed.join("data/browser/profiles/chromium")
    } else {
        sources
    })?;
    let data = dirs.next().context("Missing seed directory")??.path();
    let data = if compact { data } else { data.join("chromium") };
    ensure!(dirs.next().is_none() && data.join("Default").is_dir());
    fs::remove_dir(&first.dir)?;
    fs::rename(data, &first.dir)?;
    let prior = first.recording("prior.webm")?;
    fs::copy(video, &prior)?;
    let db = fs::read(&f.db)?;
    let rows = run(&app, &f.root, &origin, false).await?;
    tasks.shutdown().await;
    ensure!(
        fs::read(&f.db)? == db
            && !f
                .profiles
                .join("native")
                .join(digest(OWNER))
                .join("profiles")
                .exists()
    );
    ensure!(rows.iter().any(|r| r["session_id"] == first.session
        && r["path"].as_str().map(Path::new) == Some(prior.as_path())));
    ensure!(rows.iter().any(|r| r["session_id"]
        .as_str()
        .is_some_and(|id| id.starts_with("session_"))));
    for row in rows {
        ensure!(row["complete"] == true && row["name"] != "foreign.webm");
        let bytes = fs::read(row["path"].as_str().context("Missing recording path")?)?;
        ensure!(bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) && row["bytes"] == bytes.len());
    }
    let runtime = BrowserRuntime::open(&app, &f.root, false)?.loopback_only();
    verify_personal(&f, &runtime)?;
    runtime.shutdown().await?;
    Ok(())
}
