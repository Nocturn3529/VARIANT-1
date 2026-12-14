mod control;
mod exit;

use super::*;
use std::fs;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

const FAKE: &str = r#"#!/usr/bin/python3 -I
import json,os,sys,time
from pathlib import Path
root = Path(__file__).parent
args = sys.argv[1:]
assert not any(k.startswith(('VARIANT1_', 'DOCKER_AUTH', 'AWS_', 'OPENAI_')) for k in os.environ)
if Path(__file__).name == 'docker':
    assert args[:2] == ['--host','unix:///private/fake.sock']
    args = args[2:]
else:
    assert args.pop(0) == '--remote=false'
with (root/'calls').open('a') as log:
    print(json.dumps(args),file=log)
control = root/'mode'
mode = control.read_text() if control.exists() else ''
state = root/'row'
row = json.loads(state.read_text()) if state.is_file() else None
digest = 'sha256:' + 'b'*64
if args[:2] == ['image','inspect']:
    if mode == 'missing':
        print('private-sentinel',file=sys.stderr)
        sys.exit(1)
    if mode == 'overflow':
        print('too big'*200000)
        sys.exit(0)
    print(json.dumps([{'Id':digest}]))
    sys.exit(0)
if args[:2] == ['container','inspect']:
    if row is None or args[-1] not in (row['Id'],row['Name'].lstrip('/')):
        print('No such container',file=sys.stderr)
        sys.exit(1)
    if mode=='switched':
        (root/'profile/config/tools.json').write_text('{}')
    print(json.dumps([row]))
    sys.exit(0)
if args[0]=='run':
    def opt(k): return args[args.index(k)+1]
    assert '--pull=never' in args and args[-1]==digest and opt('--restart')=='no'
    labels = dict(args[i+1].split('=',1) for i,v in enumerate(args) if v=='--label')
    host,port,target = opt('-p').split(':')
    assert host=='127.0.0.1' and target=='8080'
    mount = opt('--mount').split(',')[1].split('=',1)[1]
    row={'Id':'a'*64,'Name':'/'+opt('--name'),'Image':digest,'Config':{'Labels':labels},
        'Mounts':[{'Type':'bind','Destination':'/etc/searxng','Source':mount}],
        'HostConfig':{'PortBindings':{'8080/tcp':[{'HostIp':host,'HostPort':port}]}},
        'State':{'Running':True}}
    if mode=='foreign':
        labels['com.variant1.launch']='other'
    with Path(opt('--cidfile')).open('x') as cid:
        print(row['Id'],file=cid)
else:
    assert args[0] in ('start','stop') and args[-1]==row['Id']
    if mode=='refuse-stop' and args[0]=='stop':
        sys.exit(3)
    row['State']['Running'] = args[0]=='start'
state.write_text(json.dumps(row))
if args[0] in ('run','start'):
    (root/'launched').write_text('ready')
    if mode=='delay':
        time.sleep(30)
    if mode=='partial':
        sys.exit(1)
"#;

struct Fixture {
    _temp: tempfile::TempDir,
    dir: PathBuf,
    cfg: Value,
    addr: SocketAddr,
    runtime: Runtime,
}

impl Fixture {
    fn new(kind: &'static str) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        fs::create_dir(dir.join("profile"))?;
        let binary = dir.join(kind);
        fs::write(&binary, FAKE)?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let runtime = Runtime::pin(
            kind,
            binary,
            (kind == "docker").then(|| "unix:///private/fake.sock".to_owned()),
        )
        .unwrap();
        let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let cfg = json!({"provider":"searxng","searxng":{"base_url":format!("http://{addr}"),
            "managed":true,"docker_image":"localhost:5000/fixture/search:v1","container_name":"fixture-search"}});
        Ok(Self {
            _temp: temp,
            dir,
            cfg,
            addr,
            runtime,
        })
    }
    fn manager(&self) -> Result<ManagedSearxng> {
        ManagedSearxng::open(
            &self.dir.join("profile"),
            &self.cfg,
            vec![self.runtime.clone()],
            Duration::from_secs(5),
        )
    }
    fn marker(&self) -> PathBuf {
        self.dir.join("launched")
    }
    fn proof(&self) -> PathBuf {
        self.dir
            .join(format!("profile/data/searxng/{}.cid", self.runtime.kind))
    }
    fn settings(&self) -> PathBuf {
        self.dir.join("profile/config/searxng/settings.yml")
    }
    fn calls(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .filter(|v| v[0] == name)
            .collect()
    }
    fn mode(&self, name: &str) -> Result<()> {
        fs::write(self.dir.join("mode"), name)?;
        Ok(())
    }
    fn row(&self) -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(self.dir.join("row"))?)?)
    }
    fn set_row(&self, value: &Value) -> Result<()> {
        fs::write(self.dir.join("row"), value.to_string())?;
        Ok(())
    }
    async fn wait_launch(&self) -> Result<()> {
        timeout(Duration::from_secs(12), async {
            while !self.marker().is_file() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        fs::remove_file(self.marker())?;
        Ok(())
    }
    async fn start(&self, mgr: &ManagedSearxng, manual: bool) -> Result<(Value, JoinHandle<()>)> {
        let live = mgr.clone();
        let mut task = tokio::spawn(async move { live.start(manual).await });
        tokio::select! {
            result=&mut task=>{let row=result??; bail!("startup finished without launch {row}")}
            result=self.wait_launch()=>result?,
        }
        let listener = serve(self.addr).await?;
        Ok((task.await??, listener))
    }
}

async fn serve(addr: SocketAddr) -> Result<JoinHandle<()>> {
    let listener = TcpListener::bind(addr).await?;
    Ok(tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0; 2048];
            let size = stream.read(&mut request).await.unwrap();
            let head = String::from_utf8_lossy(&request[..size]);
            assert!(head.starts_with("GET /config "));
            assert!(!head.to_ascii_lowercase().contains("authorization"));
            let body = r#"{"engines":[],"categories":[]}"#;
            let response=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    }))
}

#[test]
fn config_normalization_and_publish_failures_leave_the_prior_target_intact() -> Result<()> {
    let mut fixture = Fixture::new("docker")?;
    let original = fixture.cfg.clone();
    let manager = fixture.manager()?;
    for block in [
        json!({"container_name":"--bad"}),
        json!({"managed":"false"}),
        json!({"port":0}),
        json!({"docker_image":"--privileged"}),
        json!({"docker_image":"local/img@sha256:bad"}),
        json!({"base_url":"http://127.1:8888"}),
        json!({"base_url":"http://127.0.0.1:8888/instance/.."}),
        json!({"base_url":"http://user:pass@127.0.0.1"}),
        json!({"base_url":"http://127.0.0.1:8888/?secret=bad"}),
    ] {
        assert!(manager.configure(&json!({"searxng":block})).is_err());
    }
    fixture.cfg["searxng"]["base_url"] = "http://localhost:8888".into();
    fixture.cfg["searxng"]["port"] = fixture.addr.port().into();
    fixture.cfg["searxng"]["docker_image"] = format!("fixture@sha256:{}", "f".repeat(64)).into();
    assert_eq!(
        normalized_config(&fixture.cfg)?["searxng"]["base_url"],
        original["searxng"]["base_url"]
    );
    let before = manager.public_status();
    let result: Result<()> = manager.configure_with(&fixture.cfg, || bail!("failed publication"));
    assert!(result.is_err());
    assert_eq!(before, manager.public_status());
    manager.configure(&fixture.cfg)?;
    assert_eq!(
        manager.public_status()["docker_image"],
        fixture.cfg["searxng"]["docker_image"]
    );
    assert!(!fixture.dir.join("calls").exists());
    Ok(())
}

#[tokio::test]
async fn cold_defaults_no_autostart_and_unowned_loopback_service_stay_independent() -> Result<()> {
    let fixture = Fixture::new("docker")?;
    let mgr = fixture.manager()?;
    let server = serve(fixture.addr).await?;
    assert_eq!(mgr.start(false).await?["ready"], false);
    let ready = mgr.probe().await?;
    assert_eq!(ready["ready"], true);
    assert_eq!(ready["owned"], false);
    assert_eq!(mgr.start(true).await?["running"], false);
    assert_eq!(mgr.stop().await?["ready"], true);
    let mut local = fixture.cfg.clone();
    local["provider"] = "disabled".into();
    local["searxng"]["managed"] = false.into();
    mgr.configure(&local)?;
    assert_eq!(mgr.probe().await?["ready"], false);
    local["provider"] = "searxng".into();
    mgr.configure(&local)?;
    assert_eq!(mgr.probe().await?["ready"], true);
    for address in [
        format!("http://{}/instance", fixture.addr),
        "https://example.invalid/instance".to_owned(),
    ] {
        let external = json!({"provider":"searxng","searxng":{"base_url":address,"managed":true,"autostart":true}});
        mgr.configure(&external)?;
        assert_eq!(
            normalized_config(&external)?["searxng"]["base_url"],
            address
        );
        assert_eq!(mgr.public_status()["base_url"], address);
        assert_eq!(mgr.probe().await?["ready"], false);
        assert!(mgr.start(true).await.is_err());
    }
    for config in [
        Value::Null,
        json!({}),
        json!({"provider":"disabled","searxng":{"managed":true,"autostart":true,"base_url":format!("http://{}",fixture.addr)}}),
        json!({"provider":"searxng","searxng":{"managed":true,"autostart":true,"base_url":"https://example.invalid","host":"127.0.0.1"}}),
    ] {
        mgr.configure(&config)?;
        assert_eq!(mgr.start(false).await?["ready"], false);
        assert_eq!(mgr.probe().await?["ready"], false);
        if config["provider"] != "disabled" {
            assert!(mgr.start(true).await.is_err());
        }
    }
    mgr.shutdown().await?;
    assert!(!fixture.dir.join("profile/data").exists());
    assert!(!fixture.dir.join("calls").exists());
    server.abort();
    Ok(())
}

#[tokio::test]
async fn verified_start_restart_stop_and_shutdown_pin_the_local_image_and_container() -> Result<()>
{
    for kind in ["docker", "podman"] {
        let mut fixture = Fixture::new(kind)?;
        fixture.cfg["searxng"]["autostart"] = true.into();
        let mgr = fixture.manager()?;
        let (status, server) = fixture.start(&mgr, false).await?;
        for key in ["running", "ready", "owned"] {
            assert_eq!(status[key], true);
        }
        assert_eq!(status["runtime"], kind);
        assert_eq!(mgr.start(true).await?["ready"], true);
        assert_eq!(fixture.calls("run").len(), 1);
        let settings = fs::read_to_string(fixture.settings())?;
        assert!(settings.contains("- json") && settings.contains("secret_key:"));
        assert!(!settings.contains("replace-on-first-run"));
        assert!(mgr.configure(&Value::Null).is_err());
        assert!(fixture.manager()?.stop().await.is_err());
        assert!(fixture.calls("stop").is_empty());
        fixture.mode("refuse-stop")?;
        assert!(mgr.stop().await.is_err());
        assert_eq!(mgr.public_status()["owned"], true);
        fixture.mode("")?;
        assert_eq!(mgr.stop().await?["running"], false);
        server.abort();
        let _ = server.await;
        fs::write(fixture.settings(), "KEEP")?;
        let fresh = fixture.manager()?;
        let (_, server) = fixture.start(&fresh, true).await?;
        assert_eq!(fs::read_to_string(fixture.settings())?, "KEEP");
        let mut renamed = fixture.row()?;
        renamed["Name"] = "/renamed".into();
        fixture.set_row(&renamed)?;
        fresh.shutdown().await?;
        fresh.shutdown().await?;
        assert!(fresh.start(true).await.is_err());
        assert_eq!(fixture.calls("start").len(), 1);
        assert_eq!(fixture.calls("stop").len(), 3);
        for command in fixture
            .calls("stop")
            .into_iter()
            .chain(fixture.calls("start"))
        {
            assert_eq!(command.as_array().unwrap().last().unwrap(), &"a".repeat(64));
        }
        assert_eq!(fixture.row()?["State"]["Running"], false);
        assert_eq!(fs::read_to_string(fixture.proof())?.trim(), "a".repeat(64));
        server.abort();
    }
    Ok(())
}

#[tokio::test]
async fn cancellation_and_partial_run_reap_only_the_exact_new_owner() -> Result<()> {
    for mode in ["delay", "partial", "foreign", "timeout"] {
        let fixture = Fixture::new("docker")?;
        fixture.mode(mode)?;
        let mut mgr = fixture.manager()?;
        Arc::get_mut(&mut mgr.0).unwrap().ready_timeout = Duration::from_millis(350);
        let start = mgr.clone();
        let task = tokio::spawn(async move { start.start(true).await });
        fixture.wait_launch().await?;
        if mode == "delay" {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            assert!(task.await?.is_err());
        }
        timeout(Duration::from_secs(6), mgr.shutdown()).await??;
        assert_eq!(
            fixture.calls("stop").len(),
            usize::from(mode != "foreign"),
            "{mode}"
        );
        assert_eq!(fixture.row()?["State"]["Running"], mode == "foreign");
    }
    Ok(())
}

#[tokio::test]
async fn queued_starts_cannot_cross_an_explicit_stop() -> Result<()> {
    let fixture = Fixture::new("docker")?;
    fixture.mode("delay")?;
    let mgr = fixture.manager()?;
    let host = mgr.clone();
    let first = tokio::spawn(async move { host.start(true).await });
    fixture.wait_launch().await?;
    assert!(mgr.configure(&Value::Null).is_err());
    let (queued, stop) = tokio::join!(biased; mgr.start(true), mgr.stop());
    assert!(first.await?.is_err());
    assert!(queued.is_err());
    assert_eq!(stop?["running"], false);
    assert_eq!(fixture.calls("run").len(), 1);
    assert_eq!(fixture.calls("stop").len(), 1);
    assert!(fixture.calls("start").is_empty());
    Ok(())
}

#[tokio::test]
async fn changed_cid_ownership_and_restart_bindings_never_authorize_a_command() -> Result<()> {
    let fixture = Fixture::new("docker")?;
    let mgr = fixture.manager()?;
    let (_, server) = fixture.start(&mgr, true).await?;
    let id = fs::read(fixture.proof())?;
    fs::write(fixture.proof(), "f".repeat(64))?;
    assert!(mgr.stop().await.is_err());
    assert!(fixture.calls("stop").is_empty());
    fs::write(fixture.proof(), id)?;
    mgr.stop().await?;
    server.abort();
    let _ = server.await;
    let stored = fixture.row()?;
    for (pointer, value) in [
        ("/Image", json!("sha256:000")),
        ("/Mounts/0/Source", json!("/different")),
        (
            "/HostConfig/PortBindings/8080~1tcp/0/HostIp",
            json!("0.0.0.0"),
        ),
        ("/HostConfig/PortBindings/8080~1tcp/0/HostPort", json!("0")),
        (
            "/Config/Labels/com.variant1.profile",
            json!("another-profile"),
        ),
    ] {
        let mut row = stored.clone();
        *row.pointer_mut(pointer).unwrap() = value;
        fixture.set_row(&row)?;
        assert!(fixture.manager()?.start(true).await.is_err());
    }
    assert!(fixture.calls("start").is_empty());
    assert_eq!(fixture.calls("run").len(), 1);
    assert_eq!(fixture.calls("stop").len(), 1);
    Ok(())
}

#[tokio::test]
async fn refused_image_and_unverified_ownership_never_start_or_stop_containers() -> Result<()> {
    for mode in [
        "missing",
        "overflow",
        "occupied",
        "bad-cid",
        "foreign-profile",
        "wrong-id",
        "linked",
    ] {
        let fixture = Fixture::new("docker")?;
        fixture.mode(mode)?;
        let mgr = fixture.manager()?;
        let key = "c".repeat(64);
        let mut row = json!({"Id":key,"Name":"/fixture-search","State":{"Running":true},
            "Config":{"Labels":{"com.variant1.managed":"searxng","com.variant1.profile":mgr.0.profile.label}}});
        if mode == "foreign-profile" {
            row["Config"]["Labels"]["com.variant1.profile"] = "foreign".into();
        }
        if mode == "linked" {
            let settings = fixture.settings();
            fs::create_dir_all(settings.parent().unwrap())?;
            let other = fixture.dir.join("other");
            fs::write(&other, "unchanged")?;
            std::os::unix::fs::symlink(other, settings)?;
        } else if !matches!(mode, "missing" | "overflow") {
            fixture.set_row(&row)?;
            if mode != "occupied" {
                fs::create_dir_all(fixture.proof().parent().unwrap())?;
                let cid = match mode {
                    "bad-cid" => "c".repeat(12),
                    "wrong-id" => "d".repeat(64),
                    _ => key,
                };
                fs::write(fixture.proof(), cid)?;
            }
        }
        assert!(mgr.start(true).await.is_err(), "{mode}");
        assert!(!mgr.public_status().to_string().contains("private-sentinel"));
        let _ = mgr.stop().await;
        mgr.shutdown().await?;
        if mode == "linked" {
            assert_eq!(fs::read_to_string(fixture.settings())?, "unchanged");
        }
        for kind in ["start", "run", "stop"] {
            assert!(fixture.calls(kind).is_empty(), "{mode}");
        }
    }
    Ok(())
}
