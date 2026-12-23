'use strict';

// Run after build:deck. Each invocation owns one disposable profile and one local provider.
// Set VARIANT1_RUST_KERNEL_SUPERVISOR to the absolute supervisor executable for the opt-in run.
// --read-file exercises the broker across reload. VARIANT1_RUST_HOST_SERVICES independently
// selects the absolute path of the host library.
const assert = require('node:assert/strict');
const {execFile} = require('node:child_process');
const {createHash, randomUUID} = require('node:crypto');
const {once} = require('node:events');
const fs = require('node:fs/promises');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const {promisify, parseArgs} = require('node:util');
const {createSmokeProfile, launchDeck} = require('./deck-smoke-launch');
const {connectSmokeBrowser} = require('./native-smoke-cdp');
const {startChatFixture} = require('./packaged-chat-fixture');
const {captureOwnership, verifyStopped} = require('./packaged-process-ownership');
const {createScenario, ready, elapsed, until} = require('./test-desktop-host-scenario');
const {resolveBackendLaunch} = require('../electron-backend');

const {values} = parseArgs({options:{
  chats: {type:'string', default:'2'},
  abrupt: {type:'boolean', default:false},
  'read-file': {type:'boolean', default:false},
  command: {type:'boolean', default:false},
}});
const count = Number(values.chats);
assert.ok(Number.isInteger(count) && count >= 1 && count <= 8, 'Use --chats 1 through 8');
const supervisor = process.env.VARIANT1_RUST_KERNEL_SUPERVISOR;
if (supervisor !== undefined) assert.ok(path.isAbsolute(supervisor), 'Expected an absolute supervisor path');
const services = process.env.VARIANT1_RUST_HOST_SERVICES;
if (services !== undefined) assert.ok(path.isAbsolute(services), 'Expected an absolute host library path');
const rustHost = process.env.VARIANT1_RUST_HOST;
const execution = process.env.VARIANT1_RUST_EXECUTION_HOSTS;
if (rustHost !== undefined) assert.ok(path.isAbsolute(rustHost), 'Expected an absolute host path');
if (execution !== undefined) assert.ok(path.isAbsolute(execution), 'Expected an absolute execution library path');
if (values.command) assert.notEqual(process.platform, 'win32', 'The command fixture requires /usr/bin/printf');
const python = resolveBackendLaunch(path.resolve(__dirname, '..'), null, []).command;

function isolatedEnv() {
  const names = /^(PATH|PATHEXT|SYSTEMROOT|COMSPEC|WINDIR|TEMP|TMP|TMPDIR|LANG|LC_ALL|DISPLAY|WAYLAND_DISPLAY|XAUTHORITY|XDG_RUNTIME_DIR|DBUS_SESSION_BUS_ADDRESS)$/i;
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => names.test(key)));
  if (supervisor) env.VARIANT1_RUST_KERNEL_SUPERVISOR = supervisor;
  if (services) env.VARIANT1_RUST_HOST_SERVICES = services;
  if (rustHost) env.VARIANT1_RUST_HOST = rustHost;
  if (execution) env.VARIANT1_RUST_EXECUTION_HOSTS = execution;
  return {...env, PYTHONDONTWRITEBYTECODE:'1'};
}

// Identity and RSS are sampled only for this fixture's process tree. Do not infer
// interpreter identity from the launcher's PID or count a supervisor as a Python worker.
async function processes(env, input) {
  const {stdout} = await promisify(execFile)(python, ['-I','-B','-c',String.raw`
import json, os, sys, time
import psutil
data = json.loads(sys.argv[1])
if 'stopped' in data:
    remaining = set(map(tuple, data['stopped']))
    deadline = time.monotonic() + 10
    while remaining and time.monotonic() < deadline:
        for pid, created in remaining.copy():
            try:
                p = psutil.Process(pid)
                if p.create_time() == created and p.status() != psutil.STATUS_ZOMBIE:
                    continue
            except psutil.NoSuchProcess:
                pass
            remaining.remove((pid, created))
        if remaining:
            time.sleep(0.05)
    print(json.dumps(len(remaining)))
    sys.exit()
backend = psutil.Process(data['backend'])
assert backend.create_time() == data['started'], 'Backend PID changed'
runtime = backend
host = os.environ.get('VARIANT1_RUST_HOST')
if host:
    assert os.path.samefile(backend.exe(), host)
    server = os.path.realpath('backend/server.py')
    runtimes = [p for p in backend.children() if (args := p.cmdline())[-1:] == ["--host-adapter"] and len(args) >= 2 and os.path.realpath(args[-2]) == server]
    assert len(runtimes) == 1, 'Expected one private runtime for the Rust listener'
    runtime = runtimes[0]
libraries = [os.environ[key] for key in ('VARIANT1_RUST_HOST_SERVICES', 'VARIANT1_RUST_EXECUTION_HOSTS') if key in os.environ]
if libraries:
    if sys.platform == 'darwin':
        import subprocess
        rows = subprocess.check_output(['/usr/sbin/lsof', '-nP', '-p', str(runtime.pid), '-a', '-d', 'txt', '-Fn'], timeout=5)
        paths = [os.fsdecode(row[1:]) for row in rows.splitlines() if row.startswith(b'n/')]
    else:
        paths = [mapping.path for mapping in runtime.memory_maps() if os.path.isabs(mapping.path)]
    assert set(map(os.path.realpath,libraries)) <= set(map(os.path.realpath, paths)), 'Selected Rust library missing from runtime'
owned = {p.pid:p for p in backend.children(recursive=True)}
workers = [owned[pid] for pid in data['workers']]
supervisor = os.environ.get('VARIANT1_RUST_KERNEL_SUPERVISOR')
parents = []
for worker in workers:
    ancestry = []
    parent = worker.ppid()
    while parent in owned:
        ancestry.append(owned[parent])
        parent = owned[parent].ppid()
    assert parent == backend.pid, 'Worker left the application process tree'
    if host:
        assert runtime in ancestry, 'Worker is outside the private service process'
    matches = [p for p in ancestry if p.cmdline()[1:2] == ['--']]
    if supervisor:
        matches = [p for p in matches if os.path.samefile(p.exe(), supervisor)]
        assert len(matches) == 1, 'Selected Rust supervisor does not own this worker'
        parents.extend(matches)
    else:
        assert not matches, 'Unexpected supervisor in the default launch'
assert len({p.pid for p in parents}) == (len(workers) if supervisor else 0)
def rss(p):
    return p.memory_info().rss
print(json.dumps(dict(
    identities=[[p.pid,p.create_time()] for p in owned.values() if p.is_running()],
    python=sys.version.split()[0],
    rssBytes=dict(backend=rss(backend), workers=[rss(p) for p in workers],
                  supervisors=[rss(p) for p in parents], desktop=rss(psutil.Process(data['desktop'])),
                  renderer=[rss(psutil.Process(pid)) for pid in data['renderers']]))))
`, JSON.stringify(input)], {env, timeout:15000, windowsHide:true});
  return JSON.parse(stdout);
}

async function inspectHost(isolated, browser, run, client) {
  const owners = await captureOwnership({child:run.child, profile:isolated.profile, browser});
  const file = path.join(isolated.profile, 'backend.json');
  const record = JSON.parse(await fs.readFile(file, 'utf8'));
  assert.equal(record.ui_pid, owners.desktopPid);
  assert.equal(record.host_runtime === 'rust', !!rustHost);
  assert.equal(record.instance_id, owners.instanceId);
  assert.ok(Number.isFinite(record.process_started_at) && record.process_started_at > 0);
  assert.ok(await client.evaluate("(async () => {const info = await window.variant1Deck.getBackendInfo();"
    + "return info?.pid === " + record.pid + " && info.port === " + record.port
    + " && (await window.variant1Deck.getBackendStatus()).status === 'ready';})()"));
  const denied = await fetch('http://127.0.0.1:' + record.port + '/shutdown', {
    method:'POST', redirect:'error', signal:AbortSignal.timeout(5000),
  });
  assert.equal(denied.status, 401, 'Shutdown requires the launch credential');
  await denied.body?.cancel();
  return {owners, record, file};
}

async function runOnce(isolated, scenario, page) {
  const start = performance.now();
  const run = launchDeck(isolated, null, ['--disable-background-networking', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1, EXCLUDE localhost']);
  let browser, client, host, snapshot;
  const metrics = {};
  try {
    browser = await connectSmokeBrowser(isolated.profile, run.child);
    client = await browser.page('variant1://app/frontend/main-deck/index.html?view=chat', 90000);
    await client.call('Page.enable');
    await client.call('Network.enable');
    await client.call('Emulation.setDeviceMetricsOverride', {width:1440, height:900, deviceScaleFactor:1, mobile:false});
    await until(client, ready, 'initial composer');
    metrics.launchMs = elapsed(start);
    host = await inspectHost(isolated, browser, run, client);
    const {workers, timings} = await scenario.exercise(client, host.record, count, page);
    Object.assign(metrics, timings);
    const after = JSON.parse(await fs.readFile(host.file, 'utf8'));
    assert.equal(after.instance_id, host.owners.instanceId);
    assert.equal(after.pid, host.owners.backendPid);
    const {processInfo} = await browser.call('SystemInfo.getProcessInfo');
    snapshot = await processes(isolated.env, {
      workers, backend:after.pid, started:after.process_started_at, desktop:after.ui_pid,
      renderers:processInfo.filter(row=>row.type.toLowerCase() === 'renderer').map(row=>row.id),
    });
    assert.ok(snapshot.rssBytes.renderer.length);
  } finally {
    const quitStart = performance.now();
    const abrupt = values.abrupt && snapshot;
    if (abrupt) {
      // Limit this to our still-live Electron child, after matching both the browser
      // process and the UI PID in the disposable backend's authenticated launch.
      assert.equal(run.child.pid, host.owners.desktopPid);
      assert.ok(run.child.kill('SIGKILL'));
    } else if (client && !client.closed) {
      await client.evaluate('setTimeout(() => window.variant1Deck.close(), 0); true').catch(() => {});
    } else if (browser && !browser.closed) await browser.call('Browser.close').catch(() => {});
    browser?.close();
    const exit = await run.waitForExit(30000);
    if (!exit) {
      run.child.kill('SIGKILL');
      await run.waitForExit(5000);
      throw new Error('Disposable desktop did not quit normally');
    }
    if (abrupt && process.platform !== 'win32') assert.equal(exit.signal, 'SIGKILL');
    else if (!abrupt) assert.equal(exit.code, 0, 'Abnormal desktop exit');
    if (host) {
      await verifyStopped(host.owners);
      await assert.rejects(fs.stat(host.file), {code:'ENOENT'});
    }
    metrics.shutdownMs = elapsed(quitStart);
    if (snapshot) assert.equal(await processes(isolated.env, {stopped:snapshot.identities}), 0, 'Owned descendants survived desktop exit');
  }
  scenario.check();
  return {schema:'variant1.desktop-baseline.v1', mode:supervisor ? 'rust' : 'python', chats:count,
    os:os.platform(), release:os.release(), arch:os.arch(), node:process.version, python:snapshot.python,
    electron:require('electron/package.json').version, version:host.owners.version, build:'development',
    exit:values.abrupt ? 'abrupt' : 'quit', descendants:snapshot.identities.length,
    metrics, rssBytes:snapshot.rssBytes};
}

async function main() {
  const isolated = createSmokeProfile(isolatedEnv());
  const home = path.dirname(isolated.profile);
  Object.assign(isolated.env, {HOME:home, USERPROFILE:home, XDG_CONFIG_HOME:path.join(home,'config'),
    XDG_CACHE_HOME:path.join(home,'cache'), XDG_DATA_HOME:path.join(home,'data')});
  const scenario = createScenario(values['read-file'] ? isolated.dataDir : undefined, values.command);
  const marker = randomUUID();
  const server = http.createServer((req, res) => {
    if (req.url !== '/probe') return res.writeHead(404).end();
    res.writeHead(200, {'Content-Type':'text/html', 'Cache-Control':'no-store'});
    res.end('<!doctype html><title>Fixture</title><p>' + marker + '</p>');
  });
  let provider;
  try {
    provider = await startChatFixture(isolated.dataDir, scenario);
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const page = {marker, url:'http://127.0.0.1:' + server.address().port + '/probe'};
    const hash = supervisor && createHash('sha256').update(await fs.readFile(supervisor)).digest('hex');
    const servicesHash = services && createHash('sha256').update(await fs.readFile(services)).digest('hex');
    const hostHash = rustHost && createHash('sha256').update(await fs.readFile(rustHost)).digest('hex');
    const executionHash = execution && createHash('sha256').update(await fs.readFile(execution)).digest('hex');
    const report = await runOnce(isolated, scenario, page);
    if (hash) report.supervisorSha256 = hash;
    if (services || values['read-file']) report.hostServices = services ? 'rust' : 'python';
    if (servicesHash) report.hostServicesSha256 = servicesHash;
    if (hostHash) report.rustHostSha256 = hostHash;
    if (executionHash) report.executionSha256 = executionHash;
    console.log(JSON.stringify(report));
  } finally {
    server.close();
    server.closeAllConnections();
    try { await provider?.close(); }
    finally { await isolated.remove(); }
  }
}

main().catch(error => {console.error(error); process.exitCode = 1;});
