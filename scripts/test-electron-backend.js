'use strict';

const assert = require('assert');
const {EventEmitter} = require('events');
const exec = require('node:util').promisify(require('node:child_process').execFile);
const {sweepPosixEngines} = require('../electron-backend-posix-engines');
const fs = require('fs');
const http = require('http');
const os = require('os');
const path = require('path');
const {
  validPortRecord,
  resolveBackendLaunch,
  backendIdentityMatches,
  backendSpawnEnv,
  createBackendManager,
  registerBackendIpc,
  requestBackendShutdown,
  resolvePosixEngineExecutable,
  isOwnedPosixEnginePath,
} = require('../electron-backend');
const {createBeforeQuitHandler} = require('../electron-app-boot');

const VERSION = '0.1.0';

function assertIdentityContracts() {
  const record = {
    port: 43125,
    token: 'secret-token',
    pid: 1234,
    version: VERSION,
    instance_id: 'instance-a',
  };
  const health = {
    status: 'ok',
    version: VERSION,
    instance_id: 'instance-a',
  };

  assert.strictEqual(validPortRecord(record, VERSION), true);
  for (const port of [0, -1, 0.5, 65536]) assert.equal(validPortRecord({...record, port}), false);
  assert.strictEqual(validPortRecord({...record, version: ''}, VERSION), false);
  assert.strictEqual(validPortRecord({...record, instance_id: ''}, VERSION), false);
  assert.strictEqual(validPortRecord(record, '0.2.0'), false);

  assert.strictEqual(backendIdentityMatches(record, health, VERSION), true);
  const rustRecord = {...record,host_runtime:'rust'};
  const rustHealth = {...health,host_runtime:'rust'};
  assert.equal(backendIdentityMatches(rustRecord,rustHealth),true);
  assert.equal(backendIdentityMatches(rustRecord,{...rustHealth,ready:false}),false);
  assert.equal(backendIdentityMatches(record,rustHealth),false);
  assert.equal(backendIdentityMatches(rustRecord,health),false);
  assert.strictEqual(
    backendIdentityMatches(record, {...health, status: 'starting'}, VERSION),
    false,
  );
  assert.strictEqual(
    backendIdentityMatches(record, {...health, version: '0.2.0'}, VERSION),
    false,
  );
  assert.strictEqual(
    backendIdentityMatches(record, {...health, instance_id: 'instance-b'}, VERSION),
    false,
  );
  assert.strictEqual(backendIdentityMatches(record, {status: 'ok'}, VERSION), false);

  const spawnEnv = backendSpawnEnv(
    {PATH: 'C:\\Windows'},
    'C:\\VARIANT-1 Data',
    42,
    'launch-a',
    'C:\\VARIANT-1 Data\\runtimes\\playwright',
  );
  assert.strictEqual(spawnEnv.PATH, 'C:\\Windows');
  assert.strictEqual(spawnEnv.VARIANT1_DATA_DIR, 'C:\\VARIANT-1 Data');
  assert.strictEqual(spawnEnv.VARIANT1_UI_PID, '42');
  assert.strictEqual(spawnEnv.VARIANT1_BACKEND_INSTANCE_ID, 'launch-a');
  assert.strictEqual(spawnEnv.PYTHONUTF8, '1');
  assert.strictEqual(spawnEnv.PYTHONIOENCODING, 'utf-8');
  const sourceClient = 'private-client.json';
  const clientEnv = (mode, rust) => backendSpawnEnv({
    VARIANT1_RUST_GOOGLE_OAUTH_CLIENT: sourceClient,
    VARIANT1_RUST_HOST_MODE: mode,
  }, spawnEnv.VARIANT1_DATA_DIR, 42, '', '', rust).VARIANT1_RUST_GOOGLE_OAUTH_CLIENT;
  assert.strictEqual(clientEnv('native', true), sourceClient);
  assert.strictEqual(clientEnv('adapter', true), undefined);
  assert.strictEqual(clientEnv('native', false), undefined);
  assert.strictEqual(
    spawnEnv.PLAYWRIGHT_BROWSERS_PATH,
    'C:\\VARIANT-1 Data\\runtimes\\playwright',
  );
}

function listen(server) {
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      server.removeListener('error', reject);
      resolve(server.address().port);
    });
  });
}

function closeServer(server) {
  return new Promise((resolve, reject) => {
    server.close((err) => err ? reject(err) : resolve());
  });
}

function healthServer(instanceId, isHealthy = () => true) {
  return http.createServer((_req, res) => {
    res.writeHead(200, {'content-type': 'application/json'});
    res.end(JSON.stringify({
      status: isHealthy() ? 'ok' : 'starting',
      version: VERSION,
      instance_id: instanceId,
    }));
  });
}

function writeRecord(portFile, record) {
  fs.writeFileSync(portFile, JSON.stringify({process_started_at: 1234.5, ...record}), 'utf8');
}

function managerFor(portFile, overrides = {}) {
  const logs = overrides.logs || [];
  const killed = overrides.killed || [];
  const manager = createBackendManager({
    app: {isPackaged: false, getVersion: () => VERSION},
    appRoot: path.join(__dirname, '..'),
    getDataDir: () => path.dirname(portFile),
    log: (line) => logs.push(line),
    logStream: () => {},
    getStatusWindows: () => [],
    killProcessTree: (pid) => killed.push(pid),
    runFile: async (_command, args) => {
      const check = args.indexOf('--check-backend-owner');
      assert.ok(check >= 0 && args[check + 2] === '1234.5', 'fixture authorizes only its own simulated process');
      return {stdout: JSON.stringify({ui_pid: process.pid, ui_alive: true})};
    },
    killVariant1EngineProcesses: () => {},
    requestGracefulShutdown: async () => false,
    timings: {
      cachedHealthTtlMs: 0,
      probeTimeoutMs: 50,
      healthTimeoutMs: 100,
      restartBaseMs: 10000,
      restartMaxMs: 10000,
      shutdownRequestTimeoutMs: 50,
      shutdownGraceMs: 50,
      forceKillTimeoutMs: 25,
      shutdownPollMs: 1,
      ...overrides.timings,
    },
    ...overrides.deps,
  });
  manager.setPortFile(portFile);
  return {manager, logs, killed};
}

async function testDevelopmentHost(tempDir) {
  const previous = process.env.VARIANT1_RUST_HOST;
  const previousMode = process.env.VARIANT1_RUST_HOST_MODE;
  const portFile = path.join(tempDir,'rust-host.json');
  const args = ['--port-file',portFile];
  const binary = process.execPath;
  try {
    const dev = resolveBackendLaunch(tempDir,null,args,binary);
    assert.equal(dev.command,binary);
    assert.deepEqual(dev.args,[...args,'--app-root',tempDir]);
    for (const flag of ['--check-backend-owner','--check-backend-group','--engine-identity']) {
      const call = resolveBackendLaunch(tempDir,null,[flag,'123'],binary);
      assert.equal(call.command,binary);
      assert.deepEqual(call.args,[flag,'123']);
    }
    for (const input of [
      ['--cleanup-searxng', tempDir],
      ['--workbench-file', 'rename', tempDir, tempDir],
      ['--workbench-file', 'metadata', tempDir, tempDir],
    ]) {
      const native = resolveBackendLaunch(tempDir, null, input, binary, 'native');
      assert.equal(native.command, binary);
      assert.deepEqual(native.args, input);
      assert.throws(() => resolveBackendLaunch(tempDir, null, input, 'relative', 'native'), /absolute/);
      for (const mode of [undefined, 'adapter', 'native-trial']) {
        const call = resolveBackendLaunch(tempDir, null, input, binary, mode);
        assert.equal(path.basename(call.args[0]), 'server.py');
      }
      assert.equal(path.basename(resolveBackendLaunch(tempDir, null, input, undefined, 'native').args[0]), 'server.py');
    }
    const other = resolveBackendLaunch(tempDir, null, ['--extension-worker'], binary, 'native');
    assert.equal(path.basename(other.args[0]), 'server.py');
    assert.throws(()=>resolveBackendLaunch(tempDir,null,args,'relative-path'),/absolute/);
    assert.throws(()=>resolveBackendLaunch(tempDir,null,args,tempDir),/executable/);
    assert.throws(()=>resolveBackendLaunch(tempDir,tempDir,args,binary),/Packaged backend executable is missing/);
    assert.equal(backendSpawnEnv({VARIANT1_RUST_HOST:binary},tempDir,123).VARIANT1_RUST_HOST,undefined);
    process.env.VARIANT1_RUST_HOST_MODE = 'native';
    process.env.VARIANT1_RUST_HOST='invalid';
    const {workbenchFileOperations} = require('../electron-workbench-files');
    const files = workbenchFileOperations(tempDir, null);
    let spawned = 0;
    const invalid = managerFor(portFile,{deps:{spawnProcess:()=>{spawned++;}}});
    await invalid.manager.startBackend();
    assert.equal(spawned,0,'An invalid opt-in must not fall back to the default backend');
    process.env.VARIANT1_RUST_HOST=binary;
    await assert.rejects(files('rename', portFile, portFile), /absolute/);
    await testProfileSearchCleanup(path.join(tempDir, 'rust helpers'), true);
    for(const rust of [false,true]) {
      const checked = [];
      writeRecord(portFile,{pid:process.pid,port:12345,instance_id:'other',version:VERSION,token:'other',
        ...(rust && {host_runtime:'rust'})});
      const other = managerFor(portFile,{deps:{
        runFile:async(command,argv)=>{
          checked.push({command,argv});
          return {stdout:JSON.stringify({ui_pid:process.pid+10,ui_alive:true})};
        },
        spawnProcess:()=>{spawned++;},
      }});
      await other.manager.startBackend();
      assert.equal(checked.length,1);
      assert.equal(checked[0].command===binary,rust,'Verify the existing process using its own runtime');
      assert.equal(checked[0].argv.includes('--check-backend-owner'),true);
      assert.deepEqual(other.killed,[]);
      assert.equal(spawned,0);
    }
  } finally {
    if (previous===undefined) delete process.env.VARIANT1_RUST_HOST;
    else process.env.VARIANT1_RUST_HOST=previous;
    if (previousMode === undefined) delete process.env.VARIANT1_RUST_HOST_MODE;
    else process.env.VARIANT1_RUST_HOST_MODE = previousMode;
    fs.rmSync(portFile,{force:true});
  }
}

async function testProfileSearchCleanup(tempDir, native = false) {
  for (const runtime of ['external', 'docker', 'podman']) {
    const profile = path.join(tempDir, 'search ' + runtime);
    const receipts = path.join(profile, 'data', 'searxng');
    fs.mkdirSync(receipts, {recursive: true});
    const owned = runtime !== 'external';
    const receipt = path.join(receipts, runtime + '.cid');
    if (owned) fs.writeFileSync(receipt, 'fixture-id');
    const packaged = runtime === 'podman';
    const binary = path.join(profile, 'backend', process.platform === 'win32' ? 'Variant1Backend.exe' : 'Variant1Backend');
    if (packaged) { fs.mkdirSync(path.dirname(binary)); fs.writeFileSync(binary, 'fixture'); }
    const calls = [];
    let exited = true;
    const {manager} = managerFor(path.join(profile, 'port.json'), {deps: {
      app: {isPackaged: packaged, getVersion: () => VERSION}, resourcesPath: profile,
      killVariant1EngineProcesses: undefined,
      waitForBackendExit: async () => exited,
      runFile: async (command, args, options) => {
        if (command === 'powershell.exe' || command === 'ps') return {stdout:''};
        if (['docker','podman'].includes(path.basename(command).replace(/\.exe$/i,''))) {
          calls.push('unexpected direct container command');
          return {stdout:''};
        }
        assert.deepEqual(args.slice(-2), ['--cleanup-searxng', profile]);
        if (packaged) {
          assert.equal(command, binary);
          assert.equal(options.env, undefined);
        } else if (native) {
          assert.equal(command, process.execPath);
          assert.equal(args.length, 2);
          assert.equal(options.env.VARIANT1_RUST_PACKAGED, '0');
        } else {
          assert.equal(path.basename(args[0]), 'server.py');
          assert.equal(options.env, undefined);
        }
        assert.ok(options.windowsHide);
        await Promise.resolve();
        calls.push('cleanup');
      },
      spawnProcess: () => { calls.push('launch'); throw new Error('fixture launch complete'); },
    }});
    await manager.startBackend();
    assert.deepEqual(calls, owned ? ['cleanup', 'launch'] : ['launch']);
    await manager.stopBackend();
    assert.equal(calls.filter(step => step === 'cleanup').length, owned ? 2 : 0);
    assert.ok(!calls.includes('unexpected direct container command'));
    exited = false;
    await manager.stopBackend();
    assert.equal(calls.filter(step => step === 'cleanup').length, owned ? 2 : 0);
    if (owned) assert.equal(fs.readFileSync(receipt, 'utf8'), 'fixture-id');
  }
}

async function testMissingPackagedBackendNeverSpawnsPython(tempDir) {
  for (const withVenv of [false, true]) {
    const resourcesPath = path.join(tempDir, withVenv ? 'missing-exe-with-venv' : 'missing-exe-without-venv');
    const backendDir = path.join(resourcesPath, 'backend');
    fs.mkdirSync(backendDir, {recursive: true});
    fs.writeFileSync(path.join(backendDir, 'server.py'), '# fixture only; must never execute');
    if (withVenv) {
      const pythonPath = path.join(backendDir, '.venv', process.platform === 'win32' ? 'Scripts' : 'bin', process.platform === 'win32' ? 'python.exe' : 'python');
      fs.mkdirSync(path.dirname(pythonPath), {recursive: true});
      fs.writeFileSync(pythonPath, 'fixture only; must never execute');
    }
    const bundledExe = path.join(backendDir, process.platform === 'win32' ? 'Variant1Backend.exe' : 'Variant1Backend');
    assert.strictEqual(fs.existsSync(bundledExe), false);
    const spawns = [], subprocesses = [], timers = [], statuses = [];
    const result = managerFor(path.join(resourcesPath, 'port.json'), {deps: {
      app: {isPackaged: true, getVersion: () => VERSION}, resourcesPath, appRoot: resourcesPath,
      spawnProcess: (...args) => {spawns.push(args); throw new Error('Fixture forbids process launch');},
      runFile: (...args) => {subprocesses.push(args); return {stdout: ''};},
      killVariant1EngineProcesses: () => {},
      setTimer: (callback, delay) => {timers.push({callback, delay}); return timers.length;},
      clearTimer: () => {},
      getStatusWindows: () => [{isDestroyed: () => false, webContents: {send: (_channel, payload) => statuses.push(payload)}}],
    }});
    try {
      await result.manager.startBackend();
      assert.strictEqual(await result.manager.getInfo(), null);
      assert.ok(result.logs.some(line => line.includes('Packaged backend executable is missing: ' + bundledExe)
        && line.includes('Repair or reinstall VARIANT-1.')), 'corrupt packaged install reports a specific repair diagnostic');
      assert.ok(statuses.some(item => item.status === 'failed'), 'boot reports failed instead of an endless starting state');
      const handlers = new Map();
      registerBackendIpc({ipcMain: {handle: (id, fn) => handlers.set(id, fn)}, isTrustedIpcSender: event => event.trusted,
        getInfo: result.manager.getInfo, getStatus: result.manager.getStatus, retryBackend: result.manager.retryBackend});
      const current = handlers.get('backend:getStatus'), retry = handlers.get('backend:retry');
      assert.strictEqual(current({trusted: false}), null);
      assert.deepStrictEqual(await retry({trusted: false}), {ok: false});
      const failure = current({trusted: true});
      assert.strictEqual(failure.status, 'failed');
      assert.strictEqual(failure.terminal, true);
      assert.match(failure.detail, /Repair or reinstall VARIANT-1/);
      assert.ok(!('info' in failure), 'replayed launch status needs no credentials');
      assert.strictEqual(statuses.at(-1).terminal, true);
      assert.strictEqual(statuses.at(-1).detail, failure.detail);
      const manual = retry({trusted: true});
      assert.strictEqual(current({trusted: true}).status, 'starting');
      assert.deepStrictEqual(await retry({trusted: true}), {ok: false}, 'only one manual retry at a time');
      assert.deepStrictEqual(await manual, {ok: true});
      assert.deepStrictEqual(current({trusted: true}), failure, 'a newly opened window can read the last failure');
      assert.deepStrictEqual(spawns, [], 'neither ambient nor bundled-venv Python may be spawned');
      assert.deepStrictEqual(subprocesses, [], 'the fixture must not execute helper processes');
      assert.deepStrictEqual(timers, [], 'missing executable must not schedule a respawn loop');
    } finally {
      await result.manager.stopBackend();
    }
    assert.deepStrictEqual(result.killed, [], 'no real process identity is touched');
  }
}

async function testAdoptedBackendLivenessAndQuitOwnership(tempDir) {
  const firstServer = healthServer('adopted-liveness');
  const firstPort = await listen(firstServer);
  const firstFile = path.join(tempDir, 'liveness.json');
  writeRecord(firstFile, {
    port: firstPort,
    token: 'live-token',
    pid: 41001,
    version: VERSION,
    instance_id: 'adopted-liveness',
  });
  const first = managerFor(firstFile);

  await first.manager.startBackend();
  assert.deepStrictEqual(await first.manager.getInfo(), {
    port: firstPort,
    token: 'live-token',
    pid: 41001,
  });

  await closeServer(firstServer);
  assert.strictEqual(await first.manager.getInfo(), null,
    'a dead adopted backend must be evicted from the renderer cache');
  assert.deepStrictEqual(first.killed, [41001],
    'a failed adopted backend must be terminated before replacement');
  assert.strictEqual(fs.existsSync(firstFile), false,
    'the stale identity file must not remain reconnectable');
  await first.manager.stopBackend();

  const secondServer = healthServer('adopted-quit');
  const secondPort = await listen(secondServer);
  const secondFile = path.join(tempDir, 'quit.json');
  writeRecord(secondFile, {
    port: secondPort,
    token: 'quit-token',
    pid: 41002,
    version: VERSION,
    instance_id: 'adopted-quit',
  });
  const second = managerFor(secondFile);
  await second.manager.startBackend();
  await second.manager.stopBackend();
  assert.deepStrictEqual(second.killed, [41002],
    'quit must terminate a health-verified backend even without a ChildProcess handle');
  assert.strictEqual(fs.existsSync(secondFile), false);
  await closeServer(secondServer);
}

async function testLiveBackendGetsHealthMissGraceBeforeTermination(tempDir) {
  let healthy = true;
  let clock = 1000;
  const instanceId = 'health-miss-grace';
  const server = healthServer(instanceId, () => healthy);
  const port = await listen(server);
  const portFile = path.join(tempDir, 'health-miss-grace.json');
  writeRecord(portFile, {
    port,
    token: 'grace-token',
    pid: 41101,
    version: VERSION,
    instance_id: instanceId,
  });
  const killed = [];
  const result = managerFor(portFile, {
    killed,
    timings: {unhealthyGraceMs: 5000},
    deps: {
      now: () => clock,
      isProcessAlive: pid => !killed.includes(pid),
    },
  });

  try {
    await result.manager.startBackend();
    healthy = false;
    clock += 1;

    assert.deepStrictEqual(await result.manager.getInfo(), {
      port,
      token: 'grace-token',
      pid: 41101,
    });
    assert.deepStrictEqual(result.killed, [],
      'one health miss must not kill a still-live backend');
    assert.strictEqual(fs.existsSync(portFile), true);

    clock += 5001;
    assert.strictEqual(await result.manager.getInfo(), null,
      'a continuously unhealthy backend is evicted after the grace window');
    assert.deepStrictEqual(result.killed, [41101]);
    assert.strictEqual(fs.existsSync(portFile), false);
  } finally {
    await result.manager.stopBackend();
    await closeServer(server);
  }
}

async function testStaleRecordNeedsIndependentOwnership(tempDir) {
  for (const kind of ['legacy', 'different process', 'owned']) {
    const server = healthServer('fresh');
    const port = await listen(server);
    const portFile = path.join(tempDir, kind + '.json');
    const stale = {port, pid: process.pid, version: VERSION, token: 'old', instance_id: 'stale'};
    writeRecord(portFile, {...stale, process_started_at: kind === 'legacy' ? undefined : 111});
    const child = new EventEmitter();
    child.pid = 45019;
    let checks = 0;
    const fixture = managerFor(portFile, {timings: {healthTimeoutMs: 12, unhealthyGraceMs: 12, healthRetryMs: 2}, deps: {
      isProcessAlive: pid => !fixture.killed.includes(pid),
      runFile: async (_command, args) => {
        assert.deepEqual(args.slice(-5), ['--check-backend-owner', String(process.pid), '111', 'stale', portFile]);
        checks++;
        if (kind !== 'owned') throw new Error('OS identity mismatch');
        return {stdout: JSON.stringify({ui_pid: process.pid, ui_alive: true})};
      },
      createInstanceId: () => 'fresh',
      spawnProcess: () => {
        writeRecord(portFile, {port, pid: child.pid, version: VERSION, token: 'fresh', instance_id: 'fresh'});
        return child;
      },
    }});
    try {
      await fixture.manager.startBackend();
      assert.equal((await fixture.manager.getInfo()).pid, child.pid, 'stale identity retires and a fresh launch is usable');
      assert.equal(checks, kind === 'legacy' ? 0 : 2,
        'inspect the previous UI before reuse and independently reverify before signalling');
      assert.deepEqual(fixture.killed, kind === 'owned' ? [process.pid] : [], 'an unrelated PID receives zero signals');
    } finally {
      await fixture.manager.stopBackend();
      await closeServer(server);
    }
  }
}

async function testPriorVersionHandoff(tempDir) {
  for (const mode of ['graceful', 'owned', 'unverified', 'reused', 'replaced']) {
    const portFile = path.join(tempDir, 'prior-version-' + mode + '.json');
    const previous = {pid: 46001, instance_id: 'prior', version: '0.0.9', token: 'old-token'};
    const current = {pid: 46002, instance_id: 'current', version: VERSION, token: 'new-token'};
    let serving = mode === 'reused' ? {...previous, instance_id: 'unrelated'} : previous;
    let acceptShutdown = mode === 'graceful' || mode === 'replaced';
    let previousAlive = true;
    let launched = 0;
    const signals = [], shutdowns = [];
    const server = http.createServer((req, res) => {
      if (req.url === '/shutdown') {
        shutdowns.push(req.headers.authorization);
        if (acceptShutdown) {
          previousAlive = false;
          serving = null;
          if (mode === 'replaced' && req.headers.authorization === 'Bearer old-token') {
            serving = current;
            writeRecord(portFile, {...current, port});
          }
        }
        res.writeHead(acceptShutdown ? 202 : 503).end();
      } else {
        res.end(JSON.stringify(serving && {status: 'ok', version: serving.version, instance_id: serving.instance_id}));
      }
    });
    const port = await listen(server);
    writeRecord(portFile, {...previous, port});
    const fixture = managerFor(portFile, {timings: {probeTimeoutMs: 1500, healthTimeoutMs: 2000, shutdownRequestTimeoutMs: 1500}, deps: {
      createInstanceId: () => current.instance_id,
      requestGracefulShutdown: requestBackendShutdown,
      isProcessAlive: pid => pid === previous.pid && previousAlive,
      runFile: async (_command, args) => {
        assert.deepEqual(args.slice(-5), ['--check-backend-owner', String(previous.pid), '1234.5', previous.instance_id, portFile]);
        if (mode !== 'owned') throw new Error('OS ownership unavailable');
        return {stdout: JSON.stringify({ui_pid: process.pid, ui_alive: true})};
      },
      killProcessTree: (pid, signal) => {
        signals.push([pid, signal]);
        if (pid === previous.pid && signal === 'SIGKILL') { previousAlive = false; serving = null; }
      },
      spawnProcess: () => {
        assert.ok(!previousAlive || mode === 'reused', 'a verified prior backend must exit before the replacement launches');
        launched++;
        serving = current;
        writeRecord(portFile, {...current, port});
        const child = new EventEmitter();
        child.pid = current.pid;
        return child;
      },
    }});
    try {
      assert.equal(await fixture.manager.getInfo(), null, 'renderer IPC never adopts a prior-version record');
      await fixture.manager.startBackend();
      if (mode === 'unverified') {
        assert.equal(launched, 0, 'a matching live endpoint with unverifiable PID blocks the replacement');
        assert.equal(JSON.parse(fs.readFileSync(portFile)).instance_id, previous.instance_id);
        assert.equal(await fixture.manager.getInfo(), null);
        assert.deepEqual(signals, []);
        acceptShutdown = true;
        await fixture.manager.startBackend();
      }
      assert.equal(launched, mode === 'replaced' ? 0 : 1);
      assert.equal((await fixture.manager.getInfo()).token, current.token);
      assert.deepEqual(shutdowns, mode === 'reused' ? [] : Array(mode === 'unverified' ? 2 : 1).fill('Bearer old-token'));
      assert.deepEqual(signals, mode === 'owned' ? [[previous.pid, 'SIGTERM'], [previous.pid, 'SIGKILL']] : []);
    } finally {
      await fixture.manager.stopBackend();
      await closeServer(server);
    }
  }
}

async function testHealthAttemptsSettleOnce(tempDir) {
  for (const succeeds of [true, false]) {
    const portFile = path.join(tempDir, 'health-attempts-' + succeeds + '.json');
    const timers = new Set();
    let probes = 0;
    writeRecord(portFile, {port: 41000, version: VERSION, token: 'health', instance_id: 'health', process_started_at: undefined});
    const fixture = managerFor(portFile, {timings: {healthTimeoutMs: succeeds ? 500 : 30, healthRetryMs: 2}, deps: {
      httpGet: (_options, response) => {
        const req = new EventEmitter();
        req.destroy = () => queueMicrotask(() => req.emit('error', new Error('closed after timeout')));
        probes++;
        if (succeeds) queueMicrotask(() => {
          if (probes < 4) return req.emit('timeout');
          const res = Object.assign(new EventEmitter(), {statusCode: 200});
          response(res);
          res.emit('data', JSON.stringify({version: VERSION, instance_id: 'health', status: 'ok'}));
          res.emit('end');
        });
        return req;
      },
      spawnProcess: () => { throw new Error('fixture complete'); },
      setTimer: (fn, ms) => {
        const id = setTimeout(() => { timers.delete(id); fn(); }, ms);
        timers.add(id);
        return id;
      },
      clearTimer: id => { timers.delete(id); clearTimeout(id); },
    }});
    try {
      await fixture.manager.startBackend();
      const atSettlement = probes;
      await new Promise(resolve => setTimeout(resolve, 15));
      assert.equal(probes, atSettlement, 'no probe survives success or a deadline');
      assert.equal(probes, succeeds ? 4 : 1);
      assert.equal(timers.size, succeeds ? 0 : 1, 'only the failed launch can have a restart timer');
    } finally {
      await fixture.manager.stopBackend();
    }
    assert.equal(timers.size, 0);
  }
}

async function testAdoptedPidRecheckedOnEvictionAndQuit(tempDir) {
  for (const operation of ['eviction', 'quit']) {
    let healthy = true, checked = 0;
    const server = healthServer(operation, () => healthy);
    const port = await listen(server);
    const portFile = path.join(tempDir, 'adopted-reused-' + operation + '.json');
    writeRecord(portFile, {port, pid: process.pid, version: VERSION, token: 'fixture', instance_id: operation});
    const fixture = managerFor(portFile, {deps: {
      isProcessAlive: () => false,
      runFile: async () => { checked++; throw new Error('PID now belongs to another process'); },
    }});
    try {
      await fixture.manager.startBackend();
      healthy = false;
      if (operation === 'eviction') assert.equal(await fixture.manager.getInfo(), null);
      else await fixture.manager.stopBackend();
      assert.equal(checked, 1);
      assert.deepEqual(fixture.killed, [], 'an earlier health response cannot authorize the current PID');
      assert.equal(fs.existsSync(portFile), false);
    } finally {
      await fixture.manager.stopBackend();
      await closeServer(server);
    }
  }
}

async function testQuitCancelsAnInFlightStartupProbe(tempDir) {
  let seenResolve, count = 0;
  const seen = new Promise(resolve => { seenResolve = resolve; });
  const server = http.createServer((_request, response) => {
    count++;
    if (count === 1) return seenResolve(); // Leave startup's probe outstanding.
    response.writeHead(503); response.end();
  });
  const port = await listen(server);
  const portFile = path.join(tempDir, 'in-flight-quit.json');
  writeRecord(portFile, {port, pid: process.pid, token: 'fixture', version: VERSION, instance_id: 'quit', process_started_at: undefined});
  const fixture = managerFor(portFile, {timings: {probeTimeoutMs: 1000, healthTimeoutMs: 1000, healthRetryMs: 1}});
  try {
    const starting = fixture.manager.startBackend();
    await seen;
    await fixture.manager.stopBackend();
    await starting;
    await new Promise(resolve => setTimeout(resolve, 10));
    assert.equal(count, 1, 'quit cancels the startup probe and does not adopt an unverified live process');
    assert.ok(fs.existsSync(portFile), 'the unverified process retains its record');
    assert.deepEqual(fixture.killed, []);
  } finally {
    await fixture.manager.stopBackend();
    server.closeAllConnections();
    await closeServer(server);
  }
}

async function testAliveStartingBackendRecoversDuringStartupGrace(tempDir) {
  let healthy = false;
  const instanceId = 'startup-grace-recovery';
  const server = healthServer(instanceId, () => healthy);
  const port = await listen(server);
  const portFile = path.join(tempDir, 'startup-grace-recovery.json');
  writeRecord(portFile, {
    port,
    token: 'startup-grace-token',
    pid: 41151,
    version: VERSION,
    instance_id: instanceId,
  });
  let spawnCount = 0;
  const result = managerFor(portFile, {
    timings: {
      healthTimeoutMs: 5,
      healthRetryMs: 2,
      unhealthyGraceMs: 250,
    },
    deps: {
      isProcessAlive: () => true,
      spawnProcess: () => {
        spawnCount += 1;
        throw new Error('an alive backend must not be replaced during grace');
      },
    },
  });

  try {
    setTimeout(() => { healthy = true; }, 30);
    await result.manager.startBackend();
    assert.strictEqual(spawnCount, 0);
    assert.deepStrictEqual(await result.manager.getInfo(), {
      port,
      token: 'startup-grace-token',
      pid: 41151,
    });
    assert.deepStrictEqual(result.killed, [],
      'an exact live backend that becomes ready during grace must be adopted');
    assert.ok(result.logs.some((line) => line.includes('reusing') && line.includes('backend')),
      'the exact live backend may recover during either the initial or grace probe');
  } finally {
    await result.manager.stopBackend();
    await closeServer(server);
  }
}

async function testProbeFailureFallsBackToOs(tempDir) {
  let healthy=true,clock=1000;
  const instanceId='failed-process-probe',server=healthServer(instanceId,()=>healthy),port=await listen(server);
  const portFile=path.join(tempDir,'failed-process-probe.json');
  // Signal zero checks this process without modifying it. Termination is a test stub.
  writeRecord(portFile,{port,token:'test-probe',pid:process.pid,version:VERSION,instance_id:instanceId});
  const result=managerFor(portFile,{timings:{unhealthyGraceMs:20},deps:{now:()=>clock,isProcessAlive:()=>{throw new Error('probe unavailable');}}});
  try {
    await result.manager.startBackend();healthy=false;clock++;
    assert.ok(await result.manager.getInfo(),'OS-confirmed live process retains bounded grace');
    assert.ok(result.logs.some(line=>line.includes('checking OS liveness')),'probe exception is observable');
    clock+=21;assert.equal(await result.manager.getInfo(),null);
    assert.deepEqual(result.killed,[process.pid,process.pid]);
    assert.equal(fs.existsSync(portFile),true,'a verified process surviving termination retains its ownership record');
  } finally {await result.manager.stopBackend();await closeServer(server);}
}

async function testOwnedCompletionsProtectWorkButOrdinaryOutputDoesNot(tempDir) {
  const backend = path.join(__dirname, '..', 'backend');
  const venvPython = path.join(backend, '.venv', process.platform === 'win32' ? 'Scripts/python.exe' : 'bin/python');
  const python = fs.existsSync(venvPython) ? venvPython : process.platform === 'win32' ? 'python' : 'python3';
  const emitter = path.join(backend, 'observability', 'operational_log.py');
  const {stdout} = await exec(python, ['-I', '-B', '-c', [
    'import runpy, sys',
    'op = runpy.run_path(sys.argv[1])',
    'op["mirror_activity"]({"event":"task:start", "run_id":"fixture"})',
    'op["mirror_model_usage"]({"run":{"run_id":"fixture"}})',
  ].join('\n'), emitter], {windowsHide:true, timeout:10000});
  const [start, completion] = stdout.trimEnd().split(/\r?\n/);
  const boundary = completion.indexOf('request_complete') + 'request_'.length;
  assert.ok(completion.includes('request_complete'));
  let healthy=true,clock=1000,instanceId='owned-progress-1',child;
  const killed=[],children=new Map();
  const server=http.createServer((_req,res)=>{
    if(!healthy)return; // A real transport deadline, not a changed identity.
    res.end(JSON.stringify({status:'ok',version:VERSION,instance_id:instanceId}));
  });
  const port=await listen(server),portFile=path.join(tempDir,'owned-progress.json');
  const result=managerFor(portFile,{killed,timings:{probeTimeoutMs:10,unhealthyGraceMs:20},deps:{
    now:()=>clock,isProcessAlive:()=>true,createInstanceId:()=>instanceId,
    spawnProcess:()=>{
      child=new EventEmitter();child.pid=44501+children.size;
      child.stdout=new EventEmitter();child.stderr=new EventEmitter();children.set(child.pid,child);
      writeRecord(portFile,{port,pid:child.pid,token:'fixture-token',version:VERSION,instance_id:instanceId});return child;
    },
    killProcessTree:pid=>{const target=children.get(pid);killed.push(pid);target.exitCode=0;queueMicrotask(()=>target.emit('exit',0,null));},
  }});
  try {
    await result.manager.startBackend();healthy=false;clock++;
    assert.ok(await result.manager.getInfo());
    clock+=21;
    child.stdout.emit('data',completion.slice(0,boundary));
    child.stdout.emit('data',completion.slice(boundary)+'\r');
    child.stdout.emit('data','\n');
    assert.ok(await result.manager.getInfo(),'fresh completed work survives an expired health grace interval');
    assert.deepEqual(killed,[]);
    assert.ok(result.logs.some(line=>line.includes('owned work still completing')));
    const {watchdog} = require('./fixtures/desktop-host.json');
    for (const line of watchdog.completed) {
      clock += 21;
      const bytes = Buffer.from(line + ' chat_id=fixture\n');
      child.stdout.emit('data', bytes.subarray(0, 26));
      child.stdout.emit('data', bytes.subarray(26));
      assert.ok(await result.manager.getInfo(), 'progress on the current launch should defer retirement: ' + line);
    }
    clock+=21;
    child.stderr.emit('data', watchdog.insufficient.join('\n') + '\n');
    child.stdout.emit('data','ordinary output\n'+start+'\n');
    assert.equal(await result.manager.getInfo(),null,'expired progress retains bounded hung-backend recovery');
    assert.deepEqual(killed,[child.pid]);
    const retired=child;
    await result.manager.stopBackend();
    healthy=true;instanceId='owned-progress-2';
    await result.manager.startBackend();
    assert.notEqual(child,retired);healthy=false;clock++;
    assert.ok(await result.manager.getInfo(),'replacement gets its own ordinary health grace');
    clock+=21;
    retired.stdout.emit('data',completion+'\n');
    child.stdout.emit('data',completion.slice(0,boundary));
    child.stderr.emit('data',completion.slice(boundary)+'\n');
    child.stdout.emit('data','\n');
    assert.equal(await result.manager.getInfo(),null,'a retired child or mismatched pipe fragments cannot extend the replacement grace');
    assert.deepEqual(killed,[retired.pid,child.pid]);
  } finally {await result.manager.stopBackend();server.closeAllConnections();await closeServer(server);}
}


async function testPosixEnginePathWithSpaces() {
  const spaced = '/opt/VARIANT-1 App/bin/llama-server';
  const exe = await resolvePosixEngineExecutable(4242, 'ignored argv', undefined, {
    platform: 'linux',
    readlink: (target) => {
      assert.strictEqual(target, '/proc/4242/exe');
      return spaced;
    },
  });
  assert.strictEqual(exe, spaced,
    'POSIX engine path must keep directories that contain spaces');
  assert.strictEqual(
    isOwnedPosixEnginePath(exe, ['/opt/VARIANT-1 App']),
    true,
  );
  assert.strictEqual(
    isOwnedPosixEnginePath(exe, ['/opt/other-root']),
    false,
  );
  const whisper = await resolvePosixEngineExecutable(7, '', undefined, {
    platform: 'linux',
    readlink: () => '/data/speech models/whisper-server',
  });
  assert.strictEqual(whisper, '/data/speech models/whisper-server');
}

async function testPosixEngineIgnoresArgvLookalikes() {
  const enginePath = '/opt/VARIANT-1 App/bin/llama-server';
  const decoys = [
    `tail -f ${enginePath}`,
    `cat ${enginePath}`,
    `python3 -c "print('${enginePath}')"`,
  ];
  for (const command of decoys) {
    const exe = await resolvePosixEngineExecutable(501, command, undefined, {
      platform: 'linux',
      readlink: () => '/usr/bin/tail',
    });
    assert.strictEqual(exe, '',
      `argv lookalike must not select an engine: ${command}`);
  }
  // Even if argv names the engine path, unverified identity skips cleanup.
  const fromArgvOnly = await resolvePosixEngineExecutable(502, enginePath + ' --port 1', undefined, {
    platform: 'linux',
    readlink: () => { const err = new Error('ENOENT'); err.code = 'ENOENT'; throw err; },
  });
  assert.strictEqual(fromArgvOnly, '',
    'stale/missing /proc/pid/exe must not fall back to argv');
}

async function testPosixEngineMultipleAndStalePids() {
  const map = {
    10: '/opt/app/bin/llama-server',
    11: '/opt/app/bin/whisper-server',
    12: '/opt/app/bin/llama-server',
  };
  const deps = {
    platform: 'linux',
    readlink: (target) => {
      const pid = Number(String(target).split('/')[2]);
      if (!(pid in map)) {
        const err = new Error('ENOENT');
        err.code = 'ENOENT';
        throw err;
      }
      return map[pid];
    },
  };
  assert.strictEqual(await resolvePosixEngineExecutable(10, '', undefined, deps), map[10]);
  assert.strictEqual(await resolvePosixEngineExecutable(11, '', undefined, deps), map[11]);
  assert.strictEqual(await resolvePosixEngineExecutable(12, '', undefined, deps), map[12]);
  assert.strictEqual(await resolvePosixEngineExecutable(99, 'llama-server', undefined, deps), '');
  assert.strictEqual(await resolvePosixEngineExecutable(0, '', undefined, deps), '');
  assert.strictEqual(
    await resolvePosixEngineExecutable(10, '', undefined, {platform: 'win32'}),
    '',
    'Windows has no POSIX executable identity lookup',
  );
}

async function testDarwinEngineUsesLsofTextNotArgv() {
  const engine = '/Applications/VARIANT-1.app/Contents/Resources/bin/llama-server';
  const calls = [];
  const exe = await resolvePosixEngineExecutable(4242, `tail -f ${engine}`, undefined, {
    platform: 'darwin',
    runFile(command, args) {
      calls.push({command, args});
      return {stdout: ['p4242', 'ftxt', 'n' + engine].join('\n')};
    },
  });
  assert.strictEqual(exe, engine);
  assert.deepStrictEqual(calls, [{
    command: '/usr/sbin/lsof',
    args: ['-a', '-p', '4242', '-d', 'txt', '-F', 'n'],
  }]);
  assert.strictEqual(isOwnedPosixEnginePath(exe, ['/Applications/VARIANT-1.app']), true);
  assert.strictEqual(await resolvePosixEngineExecutable(7, engine + ' --port 1', undefined, {
    platform: 'darwin',
    runFile() { return {stdout: 'n/usr/bin/tail\n'}; },
  }), '');
  assert.strictEqual(await resolvePosixEngineExecutable(8, engine, undefined, {
    platform: 'darwin',
    runFile() { throw new Error('lsof missing'); },
  }), '');
  assert.strictEqual(await resolvePosixEngineExecutable(9, '', undefined, {
    platform: 'darwin',
    runFile() { return {stdout: 'n/bin/llama-server\nn/bin/whisper-server\n'}; },
  }), '');
}
async function testPackagedEngineCleanupUsesOwnedRoots(tempDir) {
  if (process.platform !== 'win32') return;
  const calls = [];
  const resourcesPath = path.join(tempDir, 'packaged-resources');
  const dataDir = path.join(tempDir, 'user-data');
  const appRoot = path.join(tempDir, 'developer-root');
  const manager = createBackendManager({
    app: {isPackaged: true, getVersion: () => VERSION},
    appRoot,
    resourcesPath,
    getDataDir: () => dataDir,
    log: () => {},
    logStream: () => {},
    getStatusWindows: () => [],
    runFile: async (command, args) => { calls.push({command, args}); return {stdout: ''}; },
  });

  await manager.killVariant1EngineProcesses();
  const powershell = calls.find((call) => call.command === 'powershell.exe');
  assert.ok(powershell, 'Windows cleanup must execute the owned-process query');
  const script = powershell.args.at(-1);
  assert.match(script, new RegExp(resourcesPath.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')),
    'packaged resources must be an owned cleanup root');
  assert.match(script, new RegExp(
    path.join(dataDir, 'models', 'speech', 'whisper').replace(/[.*+?^${}()|[\]\\]/g, '\\$&'),
  ), 'the user-data speech runtime must be an owned cleanup root');
  assert.match(script, /\.Equals\(\$root,[\s\S]*\.StartsWith\(\$prefix/,
    'cleanup must use exact-root or subtree boundaries instead of a loose prefix');
  // Run only the read-only WQL on this machine. Exercise the sweep itself with
  // synthetic rows and a local Stop-Process stub, including a PID reused mid-scan.
  const query = script.match(/Get-CimInstance Win32_Process -Filter "[^"]+" -ErrorAction Stop/)[0];
  const shellOptions = {windowsHide: true, timeout: 10000};
  await exec('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', query + ' | Out-Null'], shellOptions);
  const quote = value => "'" + value.replace(/'/g, "''") + "'";
  const fixture = [
    '$birth = [datetime]"2026-01-01T10:00:00Z"',
    '$rows = @(',
    ...[resourcesPath, resourcesPath + '-other', resourcesPath].map((base, index) =>
      `[pscustomobject]@{ProcessId=${2100000000 + index}; ExecutablePath=${quote(path.join(base, 'llama-server.exe'))}; CreationDate=$birth}`),
    ')',
    'function Get-CimInstance { $rows }',
    'function Get-Process { param($Id) $original = $rows | Where-Object { $_.ProcessId -eq $Id };',
    '  [pscustomobject]@{Id=$Id; Path=$original.ExecutablePath; StartTime=$birth.AddSeconds([int]($Id -eq 2100000002))} }',
    'function Stop-Process { param($InputObject,[switch]$Force) Write-Output $InputObject.Id }',
    script,
  ].join('\n');
  const {stdout} = await exec('powershell.exe', ['-NoProfile','-NonInteractive','-Command',fixture], shellOptions);
  assert.equal(stdout.trim(), '2100000000');
}

async function testManagedMacEngineIdentity(tempDir) {
  if (process.platform !== 'darwin') return;
  const root = fs.realpathSync(tempDir), runtime = path.join(root, 'runtime', 'llamacpp');
  fs.mkdirSync(runtime, {recursive:true});
  const executable = path.join(runtime, 'llama-server');
  const source = path.join(root, 'engine-fixture.c');
  fs.writeFileSync(source, '#include <unistd.h>\nint main(void) { sleep(10); return 0; }\n');
  await exec('/usr/bin/cc', [source, '-o', executable]);
  const child = require('node:child_process').spawn(executable);
  const stopped = new Promise(resolve => child.once('exit', (_code, signal) => resolve(signal)));
  const backend = path.resolve(__dirname, '../backend');
  const python = path.join(backend, '.venv/bin/python');
  const identity = async pid => JSON.parse((await exec(python, [path.join(backend,'server.py'),'--engine-identity',String(pid)])).stdout);
  try {
    assert.equal((await identity(child.pid)).path, executable);
    let reads = 0, signals = 0;
    const runFile = async () => ({stdout: child.pid + ' ' + executable});
    await sweepPosixEngines([runtime], {platform:'darwin',runFile,log(){},readMacIdentity:async pid => {
      const value = await identity(pid);
      return {...value,started: value.started + reads++};
    }, signal: () => { signals++; }});
    assert.equal(reads, 2);
    assert.equal(signals, 0);
    await sweepPosixEngines([runtime], {platform:'darwin',runFile,log(){},readMacIdentity:identity});
    assert.equal(await stopped, 'SIGTERM');
  } finally {
    if (child.exitCode == null && child.signalCode == null) child.kill();
  }
}

async function testMacEngineSweepFiltersBeforeIdentity() {
  const roots = ['/Applications/VARIANT-1 App'];
  const engine = roots[0] + '/bin/llama-server';
  const rows = Array.from({length: 600}, (_, n) => `${n + 2} unrelated`);
  rows.push('700 ' + engine, '701 /elsewhere/whisper-server');
  const lookups = [], signals = [];
  let mainLoopTurn = false;
  await sweepPosixEngines(roots, {platform: 'darwin', timeout: 1000, log() {},
    signal: pid => signals.push(pid),
    runFile: async (file, args) => {
      if (file === 'ps') return {stdout: rows.join('\n')};
      assert.equal(file, '/usr/sbin/lsof');
      lookups.push(args[2]);
      await new Promise(resolve => setImmediate(() => { mainLoopTurn = true; resolve(); }));
      return {stdout: 'n' + (args[2] === '700' ? engine : '/elsewhere/whisper-server')};
    },
  });
  assert.deepEqual(lookups, ['700', '701']);
  assert.deepEqual(signals, [700]);
  assert.equal(mainLoopTurn, true);
}

async function testDeckReceivesOnlyRequiredBackendInfo(tempDir) {
  const instanceId = 'scoped-deck-status';
  const server = healthServer(instanceId);
  const port = await listen(server);
  const portFile = path.join(tempDir, 'scoped-deck-status.json');
  writeRecord(portFile, {
    port,
    token: 'main-deck-secret',
    activity_token: 'presence-only-secret',
    pid: 41501,
    version: VERSION,
    instance_id: instanceId,
  });
  const deckMessages = [];
  const overlayMessages = [];
  const windowFor = (messages) => ({
    isDestroyed: () => false,
    webContents: {send: (...args) => messages.push(args)},
  });
  const result = managerFor(portFile, {
    deps: {
      getStatusWindows: () => [windowFor(deckMessages)],
      getActivityWindows: () => [windowFor(overlayMessages)],
    },
  });
  try {
    await result.manager.startBackend();
    assert.deepStrictEqual(deckMessages.at(-1), ['backend:status', {
      status: 'ready',
      info: {
        port,
        token: 'main-deck-secret',
        pid: 41501,
      },
    }]);
    assert.deepStrictEqual(overlayMessages, [], 'the retired overlay channel is not used');
    assert.doesNotMatch(JSON.stringify([deckMessages, await result.manager.getInfo()]), /presence-only-secret/);
  } finally {
    await result.manager.stopBackend();
    await closeServer(server);
  }
}

async function testReplacementWaitsForAChildIgnoringTerm(tempDir) {
  if (process.platform === 'win32') return;
  const children = [];
  const file = path.join(tempDir, 'retiring-backend.json');
  let healthy = true;
  let previousAliveAtSpawn = false;
  const server = http.createServer((_request, response) => {
    response.end(JSON.stringify({status: healthy ? 'ok' : 'starting', instance_id: 'child-' + children.length, version: VERSION}));
  });
  const port = await listen(server);
  const {manager} = managerFor(file, {timings: {unhealthyGraceMs: 5, forceKillTimeoutMs: 300,
    portFilePollMs: 5, restartBaseMs: 10, restartMaxMs: 10}, deps: {
    killProcessTree: undefined,
    createInstanceId: () => 'child-' + (children.length + 1),
    spawnProcess: (_command, _args, options) => {
      const previous = children.at(-1);
      if (previous) {
        try { process.kill(previous.pid, 0); previousAliveAtSpawn = true; } catch {}
        healthy = true;
      }
      const script = "process.on('SIGTERM', () => {}); process.stdout.write('ready'); setInterval(() => {}, 1000);";
      const child = require('node:child_process').spawn(process.execPath, ['-e', script], options);
      children.push(child);
      child.stdout.once('data', () => writeRecord(file, {port, pid: child.pid, token:'local', version: VERSION,
        instance_id: options.env.VARIANT1_BACKEND_INSTANCE_ID}));
      return child;
    },
  }});
  try {
    await manager.startBackend();
    healthy = false;
    await manager.getInfo();
    await new Promise(resolve => setTimeout(resolve, 10));
    const recovery = manager.getInfo();
    await new Promise(resolve => setTimeout(resolve, 15));
    assert.equal(children.length, 1);
    assert.equal(JSON.parse(fs.readFileSync(file)).pid, children[0].pid);
    await recovery;
    const deadline = Date.now() + 2000;
    while (children.length < 2 && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 10));
    assert.equal(children.length, 2);
    assert.equal(previousAliveAtSpawn, false);
    assert.equal(children[0].signalCode, 'SIGKILL');
    await manager.startBackend();
    assert.equal((await manager.getInfo()).pid, children[1].pid);
    fs.unlinkSync(file);
    await manager.startBackend();
    assert.equal(children.length, 3);
    assert.equal(previousAliveAtSpawn, false);
    assert.equal(children[1].signalCode, 'SIGKILL');
    assert.equal((await manager.getInfo()).pid, children[2].pid);
    assert.equal(await manager.stopBackend(), true);
    assert.equal(children[2].signalCode, 'SIGKILL', 'ordinary quit waits for the TERM-resistant backend to exit');
    assert.equal(fs.existsSync(file), false);
  } finally {
    for (const child of children) if (child.exitCode == null && child.signalCode == null) child.kill('SIGKILL');
    await manager.stopBackend();
    await closeServer(server);
  }
}

async function testReadinessFailureSchedulesOnlyOneRestart(tempDir) {
  const portFile = path.join(tempDir, 'failed-readiness.json');
  const timerDelays = [];
  const children = new Map();
  let spawnCount = 0;
  const {manager} = managerFor(portFile, {
    timings: {
      portFileTimeoutMs: 5,
      portFilePollMs: 1,
      restartBaseMs: 100,
      restartMaxMs: 100,
    },
    deps: {
      spawnProcess: () => {
        spawnCount += 1;
        const child = new EventEmitter();
        child.pid = 42000 + spawnCount;
        child.stdout = new EventEmitter();
        child.stderr = new EventEmitter();
        children.set(child.pid, child);
        return child;
      },
      killProcessTree: (pid) => {
        const child = children.get(pid);
        if (child) queueMicrotask(() => child.emit('exit', 1, null));
      },
      setTimer: (fn, delay) => {
        timerDelays.push(delay);
        return setTimeout(fn, delay);
      },
      clearTimer: (timer) => clearTimeout(timer),
    },
  });

  await manager.startBackend();
  await new Promise((resolve) => setImmediate(resolve));

  assert.strictEqual(spawnCount, 1);
  assert.strictEqual(
    timerDelays.filter((delay) => delay === 100).length,
    1,
    'readiness catch and child exit must converge on one restart timer',
  );
  await manager.stopBackend();
}

async function testReadinessRestartWaitsForTreeTermination(tempDir) {
  const portFile = path.join(tempDir, 'failed-readiness-kill-fence.json');
  const timers = [];
  let spawnCount = 0;
  let releaseKill;
  const killGate = new Promise((resolve) => { releaseKill = resolve; });
  const {manager} = managerFor(portFile, {
    timings: {
      portFileTimeoutMs: 5,
      portFilePollMs: 1,
      restartBaseMs: 100,
      restartMaxMs: 100,
    },
    deps: {
      spawnProcess: () => {
        spawnCount += 1;
        const child = new EventEmitter();
        child.pid = 42500 + spawnCount;
        child.stdout = new EventEmitter();
        child.stderr = new EventEmitter();
        return child;
      },
      killProcessTree: async () => {
        await killGate;
      },
      setTimer: (fn, delay) => {
        const handle = setTimeout(fn, delay);
        const timer = {handle, delay, cleared: false};
        timers.push(timer);
        return timer;
      },
      clearTimer: (timer) => {
        if (!timer) return;
        timer.cleared = true;
        clearTimeout(timer.handle);
      },
    },
  });

  const starting = manager.startBackend();
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.strictEqual(spawnCount, 1);
  assert.strictEqual(
    timers.some((timer) => !timer.cleared && timer.delay === 100),
    false,
    'replacement restart must not be armed while tree termination is pending',
  );

  releaseKill();
  await starting;
  assert.strictEqual(
    timers.filter((timer) => !timer.cleared && timer.delay === 100).length,
    1,
    'one restart may be armed only after process-tree termination settles',
  );
  await manager.stopBackend();
}

async function testSpawnIdentityDoesNotAssumeLauncherPid(tempDir) {
  const instanceId = 'spawned-instance';
  const server = healthServer(instanceId);
  const port = await listen(server);
  const portFile = path.join(tempDir, 'spawned.json');
  let spawnEnv = null;
  const child = new EventEmitter();
  child.pid = 43001; // venv launcher
  child.stdout = new EventEmitter();
  child.stderr = new EventEmitter();
  const result = managerFor(portFile, {
    timings: {portFileTimeoutMs: 100, portFilePollMs: 1},
    deps: {
      createInstanceId: () => instanceId,
      spawnProcess: (_command, _args, options) => {
        spawnEnv = options.env;
        writeRecord(portFile, {
          port,
          token: 'spawn-token',
          pid: 43099, // real interpreter; intentionally not child.pid
          version: VERSION,
          instance_id: instanceId,
        });
        return child;
      },
    },
  });

  await result.manager.startBackend();

  assert.strictEqual(spawnEnv.VARIANT1_BACKEND_INSTANCE_ID, instanceId);
  assert.deepStrictEqual(await result.manager.getInfo(), {
    port,
    token: 'spawn-token',
    pid: 43099,
  });
  await result.manager.stopBackend();
  assert.deepStrictEqual(result.killed.sort(), [43001, 43099]);
  await closeServer(server);
}

async function testShutdownHttpContract() {
  const seen = {};
  const server = http.createServer((req, res) => {
    seen.method = req.method;
    seen.url = req.url;
    seen.authorization = req.headers.authorization;
    seen.contentLength = req.headers['content-length'];
    req.resume();
    res.writeHead(202, {'content-type': 'application/json'});
    res.end('{"ok":true}');
  });
  const port = await listen(server);
  try {
    assert.strictEqual(await requestBackendShutdown({port, token: 'shutdown-token'}), true);
    assert.deepStrictEqual(seen, {
      method: 'POST',
      url: '/shutdown',
      authorization: 'Bearer shutdown-token',
      contentLength: '0',
    });
    assert.strictEqual(await requestBackendShutdown({port: 0, token: 'shutdown-token'}, 50), false);
    assert.strictEqual(await requestBackendShutdown({port, token: ''}, 50), false);
  } finally {
    await closeServer(server);
  }
}

async function testGracefulShutdownAndForceFallback(tempDir) {
  const gracefulServer = healthServer('graceful-quit');
  const gracefulPort = await listen(gracefulServer);
  const gracefulFile = path.join(tempDir, 'graceful-quit.json');
  const gracefulRecord = {
    port: gracefulPort,
    token: 'graceful-token',
    pid: 44001,
    version: VERSION,
    instance_id: 'graceful-quit',
  };
  writeRecord(gracefulFile, gracefulRecord);
  const gracefulSteps = [];
  const graceful = managerFor(gracefulFile, {
    deps: {
      requestGracefulShutdown: async (info) => {
        gracefulSteps.push('request');
        assert.strictEqual(info.token, gracefulRecord.token);
        return true;
      },
      waitForBackendExit: async () => {
        gracefulSteps.push('wait');
        return true;
      },
      killProcessTree: (pid) => gracefulSteps.push(`kill:${pid}`),
    },
  });
  await graceful.manager.startBackend();
  await graceful.manager.stopBackend();
  assert.deepStrictEqual(gracefulSteps, ['request', 'wait'],
    'a healthy backend must get a graceful request and bounded exit wait before any force kill');
  assert.strictEqual(fs.existsSync(gracefulFile), false);
  await closeServer(gracefulServer);

  const fallbackServer = healthServer('fallback-quit');
  const fallbackPort = await listen(fallbackServer);
  const fallbackFile = path.join(tempDir, 'fallback-quit.json');
  writeRecord(fallbackFile, {
    port: fallbackPort,
    token: 'fallback-token',
    pid: 44002,
    version: VERSION,
    instance_id: 'fallback-quit',
  });
  const fallbackSteps = [];
  const fallback = managerFor(fallbackFile, {
    deps: {
      requestGracefulShutdown: async () => {
        fallbackSteps.push('request');
        return true;
      },
      waitForBackendExit: async () => {
        fallbackSteps.push('wait');
        return false;
      },
      killProcessTree: (pid) => fallbackSteps.push(`kill:${pid}`),
    },
  });
  await fallback.manager.startBackend();
  await fallback.manager.stopBackend();
  assert.deepStrictEqual(fallbackSteps, ['request', 'wait', 'kill:44002'],
    'force kill must remain a fallback after the graceful wait expires');
  assert.strictEqual(fs.existsSync(fallbackFile), false);
  await closeServer(fallbackServer);
}

// An update installs only once the stopped backend's processes are really gone.
async function testUpdateConfirmsBackendStopped(tempDir) {
  for (const survives of [true, false]) {
    const server = healthServer(`update-stop-${survives}`);
    const port = await listen(server);
    const portFile = path.join(tempDir, `update-stop-${survives}.json`);
    writeRecord(portFile, {port, token: 'update-token', pid: 44003, version: VERSION, instance_id: `update-stop-${survives}`});
    let alive = true;
    const result = managerFor(portFile, {deps: {
      isProcessAlive: () => alive,
      killProcessTree: () => { if (!survives) alive = false; },
    }});
    await result.manager.startBackend();
    await result.manager.stopBackend();
    assert.deepStrictEqual(await result.manager.confirmBackendStopped(20),
      survives ? {stopped: false, remaining: [44003]} : {stopped: true, remaining: []},
      survives ? 'a backend that survives the force kill blocks the installer' : 'a stopped backend lets the installer run');
    await closeServer(server);
  }
  const idle = managerFor(path.join(tempDir, 'update-never-started.json'));
  assert.deepStrictEqual(await idle.manager.confirmBackendStopped(20), {stopped: true, remaining: []},
    'nothing to stop is stopped');
}

async function testQuitDuringReadinessUsesVerifiedPortRecord(tempDir) {
  const instanceId = 'readiness-quit';
  const server = healthServer(instanceId);
  const port = await listen(server);
  const portFile = path.join(tempDir, 'readiness-quit.json');
  const child = new EventEmitter();
  child.pid = 44501;
  child.stdout = new EventEmitter();
  child.stderr = new EventEmitter();
  const steps = [];
  const result = managerFor(portFile, {
    timings: {portFileTimeoutMs: 100, portFilePollMs: 1},
    deps: {
      createInstanceId: () => instanceId,
      spawnProcess: () => {
        writeRecord(portFile, {
          port,
          token: 'readiness-token',
          pid: 44599,
          version: VERSION,
          instance_id: instanceId,
        });
        return child;
      },
      requestGracefulShutdown: async (info) => {
        steps.push(`request:${info.pid}`);
        return true;
      },
      waitForBackendExit: async () => {
        steps.push('wait');
        return true;
      },
      killProcessTree: (pid) => steps.push(`kill:${pid}`),
    },
  });
  try {
    const starting = result.manager.startBackend();
    const until = Date.now() + 1000;
    while (!fs.existsSync(portFile) && Date.now() < until) await new Promise(resolve => setImmediate(resolve));
    assert.ok(fs.existsSync(portFile), 'the child published before quit');
    await result.manager.stopBackend();
    await starting;
    assert.deepStrictEqual(steps, ['request:44599', 'wait'],
      'quit must verify and gracefully stop a backend whose readiness adoption is in flight');
    assert.strictEqual(fs.existsSync(portFile), false);
  } finally {
    await result.manager.stopBackend();
    await closeServer(server);
  }
}

async function testRestartBudgetNeedsSustainedHealth(tempDir) {
  const instanceId = 'restart-stability';
  let stabilityHealthy = true;
  const server = healthServer(instanceId, () => stabilityHealthy);
  const port = await listen(server);
  const portFile = path.join(tempDir, 'restart-stability.json');
  const timers = [];
  const children = [];
  let spawnCount = 0;
  const result = managerFor(portFile, {
    timings: {
      portFileTimeoutMs: 100,
      portFilePollMs: 1,
      restartBaseMs: 100,
      restartMaxMs: 1000,
      restartResetMs: 5000,
    },
    deps: {
      createInstanceId: () => instanceId,
      spawnProcess: () => {
        spawnCount += 1;
        const child = new EventEmitter();
        child.pid = 45000 + spawnCount;
        child.stdout = new EventEmitter();
        child.stderr = new EventEmitter();
        children.push(child);
        writeRecord(portFile, {
          port,
          token: `restart-token-${spawnCount}`,
          pid: child.pid,
          version: VERSION,
          instance_id: instanceId,
        });
        return child;
      },
      setTimer: (fn, delay) => {
        const timer = {fn, delay, cleared: false, fired: false};
        timers.push(timer);
        return timer;
      },
      clearTimer: (timer) => { if (timer) timer.cleared = true; },
    },
  });

  try {
    await result.manager.startBackend();
    fs.unlinkSync(portFile);
    children[0].emit('exit', 1, null);
    const firstRestart = timers.find((timer) => !timer.cleared && timer.delay === 100);
    assert.ok(firstRestart, 'first crash must consume restart attempt #1');
    firstRestart.fired = true;
    firstRestart.fn();

    for (let i = 0; i < 50 && spawnCount < 2; i += 1) {
      await new Promise((resolve) => setImmediate(resolve));
    }
    for (let i = 0; i < 50
      && !timers.some((timer) => !timer.cleared && timer.delay === 5000); i += 1) {
      await new Promise((resolve) => setImmediate(resolve));
    }
    assert.strictEqual(spawnCount, 2);
    const stabilityReset = timers.find((timer) => !timer.cleared && timer.delay === 5000);
    assert.ok(stabilityReset, 'readiness must arm a delayed stability reset');

    stabilityHealthy = false;
    stabilityReset.fired = true;
    await stabilityReset.fn();
    const rearmedStabilityReset = timers.find((timer) => (
      timer !== stabilityReset && !timer.cleared && timer.delay === 5000
    ));
    assert.ok(rearmedStabilityReset,
      'a transient failed stability probe must re-arm one full reset interval');

    fs.unlinkSync(portFile);
    children[1].emit('exit', 1, null);
    assert.strictEqual(rearmedStabilityReset.cleared, true,
      'a pre-stability crash must cancel the re-armed budget reset');
    assert.ok(timers.some((timer) => !timer.cleared && timer.delay === 200),
      'a quick post-ready crash must back off as restart attempt #2');
  } finally {
    await result.manager.stopBackend();
    await closeServer(server);
  }
}

async function testBeforeQuitWaitsExactlyOnce() {
  let resolveStop;
  const stopGate = new Promise((resolve) => { resolveStop = resolve; });
  let stopCalls = 0;
  let quitCalls = 0;
  const handler = createBeforeQuitHandler({
    setQuitting: () => {},
    stopBackend: () => {
      stopCalls += 1;
      return stopGate;
    },
    unregisterShortcuts: () => {},
    quit: () => { quitCalls += 1; },
    log: () => {},
  });
  const first = {prevented: false, preventDefault() { this.prevented = true; }};
  const duplicate = {prevented: false, preventDefault() { this.prevented = true; }};
  handler(first);
  handler(duplicate);
  await Promise.resolve();
  assert.strictEqual(first.prevented, true);
  assert.strictEqual(duplicate.prevented, true);
  assert.strictEqual(stopCalls, 1, 'duplicate before-quit events must share one shutdown');
  assert.strictEqual(quitCalls, 0, 'app quit must wait for backend shutdown to settle');

  resolveStop();
  await new Promise((resolve) => setImmediate(resolve));
  assert.strictEqual(quitCalls, 1);
  const recursive = {prevented: false, preventDefault() { this.prevented = true; }};
  handler(recursive);
  assert.strictEqual(recursive.prevented, false,
    'the recursive app.quit event must pass after cleanup completes');
  assert.strictEqual(stopCalls, 1);
  assert.strictEqual(quitCalls, 1);
}

async function testBeforeQuitCanRetryAfterShutdownFailure() {
  for (const failure of ['survived', 'error']) {
    let attempts = 0, quits = 0, shortcutsRemoved = 0;
    const states = [], failures = [];
    const handler = createBeforeQuitHandler({
      reportShutdownFailure: reason => failures.push(reason),
      setQuitting: value => states.push(value),
      stopBackend: async () => {
        attempts++;
        if (failure === 'error' && attempts === 1) throw new Error('failed to check backend');
        return attempts > 1;
      },
      unregisterShortcuts: () => { shortcutsRemoved++; },
      quit: () => { quits++; }, log: () => {},
    });
    const event = {preventDefault() {}};
    handler(event);
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(states, [true, false]);
    assert.equal(failures.length, 1);
    assert.equal(quits, 0);
    assert.equal(shortcutsRemoved, 0);
    handler(event);
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(attempts, 2);
    assert.equal(shortcutsRemoved, 1);
    assert.equal(quits, 1);
  }
}

async function main() {
  assertIdentityContracts();
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'variant1-electron-backend-'));
  try {
    await testMissingPackagedBackendNeverSpawnsPython(tempDir);
    if (process.argv.includes('--packaged-missing-only')) {
      console.log('Packaged missing backend: explicit repair failure, zero Python/helper spawns, no retry timers passed');
      return;
    }
    await testShutdownHttpContract();
    await testDevelopmentHost(tempDir);
    await testAdoptedBackendLivenessAndQuitOwnership(tempDir);
    await testLiveBackendGetsHealthMissGraceBeforeTermination(tempDir);
    await testStaleRecordNeedsIndependentOwnership(tempDir);
    await testPriorVersionHandoff(tempDir);
    await testHealthAttemptsSettleOnce(tempDir);
    await testAdoptedPidRecheckedOnEvictionAndQuit(tempDir);
    await testQuitCancelsAnInFlightStartupProbe(tempDir);
    await testAliveStartingBackendRecoversDuringStartupGrace(tempDir);
    await testProbeFailureFallsBackToOs(tempDir);
    await testOwnedCompletionsProtectWorkButOrdinaryOutputDoesNot(tempDir);
    await testPosixEnginePathWithSpaces();
    await testPosixEngineIgnoresArgvLookalikes();
    await testPosixEngineMultipleAndStalePids();
    await testDarwinEngineUsesLsofTextNotArgv();
    await testManagedMacEngineIdentity(tempDir);
    await testMacEngineSweepFiltersBeforeIdentity();
    await testPackagedEngineCleanupUsesOwnedRoots(tempDir);
    await testProfileSearchCleanup(tempDir);
    await testDeckReceivesOnlyRequiredBackendInfo(tempDir);
    await testReplacementWaitsForAChildIgnoringTerm(tempDir);
    await testReadinessFailureSchedulesOnlyOneRestart(tempDir);
    await testReadinessRestartWaitsForTreeTermination(tempDir);
    await testSpawnIdentityDoesNotAssumeLauncherPid(tempDir);
    await testGracefulShutdownAndForceFallback(tempDir);
    await testUpdateConfirmsBackendStopped(tempDir);
    await testQuitDuringReadinessUsesVerifiedPortRecord(tempDir);
    await testRestartBudgetNeedsSustainedHealth(tempDir);
    await testBeforeQuitWaitsExactlyOnce();
    await testBeforeQuitCanRetryAfterShutdownFailure();
    await require('./check-backend-lifecycle')({tempDir, managerFor, writeRecord, listen, closeServer, healthServer, VERSION});
  } finally {
    fs.rmSync(tempDir, {recursive: true, force: true});
  }
  console.log('electron backend identity and lifecycle tests passed');
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
