'use strict';


const path = require('path');
const fs = require('fs');
const http = require('http');
const crypto = require('crypto');
const { ChildProcess, spawn, execFile } = require('child_process');
const {promisify} = require('node:util');
const {
  POSIX_ENGINE_NAMES,
  resolvePosixEngineExecutable,
  isOwnedPosixEnginePath,
  sweepPosixEngines,
} = require('./electron-backend-posix-engines');

const MAX_BACKEND_RESTARTS = 5;
const COMPLETION_SOURCES = new Map([
  ['kernel:execution_result', 'kernel'],
  ['request_complete', 'model'],
  ['tool:result', 'tool'],
  ['task:done', 'run'],
  ['broker:result', 'capability'],
  ['run:settled', 'run'],
]);
const DEFAULT_BACKEND_TIMINGS = Object.freeze({
  cachedHealthTtlMs: 2000,
  probeTimeoutMs: 1500,
  unhealthyGraceMs: 30000,
  portFileTimeoutMs: 45000,
  healthTimeoutMs: 45000,
  portFilePollMs: 150,
  healthRetryMs: 200,
  restartBaseMs: 1000,
  restartMaxMs: 8000,
  restartResetMs: 30000,
  shutdownRequestTimeoutMs: 1500,
  shutdownGraceMs: 8000,
  shutdownPollMs: 100,
  forceKillTimeoutMs: 5000,
});

function validPortRecord(data, expectedVersion = '') {
  if (!data || !Number.isInteger(data.port) || data.port < 1 || data.port > 65535 || !data.token) return false;
  if (typeof data.version !== 'string' || !data.version) return false;
  if (typeof data.instance_id !== 'string' || !data.instance_id) return false;
  return !expectedVersion || data.version === expectedVersion;
}

function backendIdentityMatches(record, health, expectedVersion = '') {
  return validPortRecord(record, expectedVersion)
    && !!health
    && health.status === 'ok'
    && (record.host_runtime || 'python') === (health.host_runtime || 'python')
    && (record.host_runtime !== 'rust' || health.ready !== false)
    && health.version === record.version
    && health.instance_id === record.instance_id;
}

function backendSpawnEnv(
  baseEnv,
  dataDir,
  uiPid,
  instanceId = '',
  playwrightBrowsersPath = '',
  sourceRustHost = false,
) {
  const env = {
    ...(baseEnv || {}),
    VARIANT1_DATA_DIR: dataDir,
    VARIANT1_UI_PID: String(uiPid),
    VARIANT1_NODE_EXECUTABLE: process.execPath,
    PYTHONUTF8: '1',
    PYTHONIOENCODING: 'utf-8',
  };
  delete env.VARIANT1_RUST_HOST;
  if (!sourceRustHost || env.VARIANT1_RUST_HOST_MODE !== 'native') {
    delete env.VARIANT1_RUST_GOOGLE_OAUTH_CLIENT;
  }
  if (instanceId) env.VARIANT1_BACKEND_INSTANCE_ID = String(instanceId);
  if (playwrightBrowsersPath) {
    env.PLAYWRIGHT_BROWSERS_PATH = String(playwrightBrowsersPath);
  }
  return env;
}

function resolveBackendLaunch(appRoot, packagedResources, backendArgs, rustHost, rustMode) {
  if (packagedResources) {
    const exe = path.join(packagedResources, 'backend',
      process.platform === 'win32' ? 'Variant1Backend.exe' : 'Variant1Backend');
    if (fs.existsSync(exe)) {
      return { command: exe, args: backendArgs, label: 'bundled exe' };
    }
    throw new Error('Packaged backend executable is missing: ' + exe + '. Repair or reinstall VARIANT-1.');
  }
  const nativeHelper = rustMode === 'native' && ['--cleanup-searxng', '--workbench-file'].includes(backendArgs[0]);
  if (rustHost !== undefined && (nativeHelper ||
      ['--port-file', '--check-backend-owner', '--check-backend-group', '--engine-identity'].includes(backendArgs[0]))) {
    if (!path.isAbsolute(rustHost) || !fs.statSync(rustHost, {throwIfNoEntry: false})?.isFile()) {
      throw new Error('VARIANT1_RUST_HOST must be an absolute path to a host executable');
    }
    fs.accessSync(rustHost, fs.constants.X_OK);
    const args = backendArgs[0] === '--port-file' ? [...backendArgs, '--app-root', appRoot] : backendArgs;
    return {command: rustHost, args, label: 'development Rust host'};
  }
  const backendDir = path.join(appRoot, 'backend');
  const serverPy = path.join(backendDir, 'server.py');
  const venvPy = process.platform === 'win32'
    ? path.join(backendDir, '.venv', 'Scripts', 'python.exe')
    : path.join(backendDir, '.venv', 'bin', 'python');
  if (fs.existsSync(venvPy)) {
    return { command: venvPy, args: [serverPy, ...backendArgs], label: 'venv python' };
  }
  const sysPy = process.platform === 'win32' ? 'python' : 'python3';
  return { command: sysPy, args: [serverPy, ...backendArgs], label: 'system python' };
}

function requestBackendShutdown(info, timeoutMs = 1500) {
  return new Promise((resolve) => {
    const port = Number(info && info.port);
    const token = info && info.token != null ? String(info.token) : '';
    if (!Number.isInteger(port) || port < 1 || port > 65535 || !token) {
      resolve(false);
      return;
    }
    let settled = false;
    let deadline;
    const finish = (ok) => {
      if (settled) return;
      settled = true;
      clearTimeout(deadline);
      resolve(!!ok);
    };
    const req = http.request({
      method: 'POST',
      host: '127.0.0.1',
      port,
      path: '/shutdown',
      headers: {
        Authorization: `Bearer ${token}`,
        'Content-Length': '0',
      },
    }, (res) => {
      res.resume();
      finish(res.statusCode >= 200 && res.statusCode < 300);
    });
    req.on('error', () => finish(false));
    deadline = setTimeout(() => {
      req.destroy();
      finish(false);
    }, timeoutMs);
    req.end();
  });
}

/**
 * @param {object} deps
 * @param {import('electron').App} deps.app
 * @param {string} deps.appRoot
 * @param {() => string} deps.getDataDir
 * @param {(msg: string) => void} deps.log
 * @param {(prefix: string, chunk: Buffer|string) => void} deps.logStream
 * @param {() => void} [deps.flushLogStreams]
 * @param {() => import('electron').BrowserWindow[]} deps.getStatusWindows
 */
function createBackendManager(deps) {
  const {
    app, appRoot, getDataDir, log, logStream, getStatusWindows,
    flushLogStreams = () => {},
  } = deps;
  const expectedVersion = typeof app.getVersion === 'function' ? String(app.getVersion() || '') : '';
  const resourcesPath = deps.resourcesPath || process.resourcesPath;
  const rustHost = app.isPackaged ? undefined : process.env.VARIANT1_RUST_HOST;
  const rustMode = process.env.VARIANT1_RUST_HOST_MODE;
  const matchesRuntime = record => (record.host_runtime || 'python') === (rustHost === undefined ? 'python' : 'rust');
  const spawnProcess = typeof deps.spawnProcess === 'function' ? deps.spawnProcess : spawn;
  const runFile = deps.runFile || promisify(execFile);
  const setTimer = typeof deps.setTimer === 'function' ? deps.setTimer : setTimeout;
  const clearTimer = typeof deps.clearTimer === 'function' ? deps.clearTimer : clearTimeout;
  const now = typeof deps.now === 'function' ? deps.now : Date.now;
  const createInstanceId = typeof deps.createInstanceId === 'function'
    ? deps.createInstanceId
    : () => crypto.randomBytes(16).toString('hex');
  const configuredTimings = deps.timings && typeof deps.timings === 'object'
    ? deps.timings : {};
  const timings = {...DEFAULT_BACKEND_TIMINGS, ...configuredTimings};

  let backendProc = null;
  let launchId = '';
  const ownedGroups = new Map();
  const exitedChildren = new WeakSet();
  let backendInfo = null;
  let latestStatus = {status: 'starting'};
  let backendRestarts = 0;
  let backendStopping = false;
  let portFile = null;
  let backendLastVerifiedAt = 0;
  let backendHealthMissStartedAt = 0;
  let lastOwnedCompletion = null;
  const backendWorkLinePrefixes = new Map();
  let backendHealthProbe = null;
  let backendStartPromise = null;
  let startupController = null;
  let restartTimer = null;
  let restartBudgetTimer = null;
  let restartStabilityTimer = null;
  let backendStopPromise = null;
  let retirement = null;

  function setPortFile(p) { portFile = p; }

  async function getInfo() {
    if (retirement || backendStopping) return null;
    if (backendInfo && backendInfo.port && backendInfo.token) {
      const cached = backendInfo;
      if (now() - backendLastVerifiedAt < timings.cachedHealthTtlMs) {
        return plainInfo(cached);
      }
      if (!backendHealthProbe) {
        backendHealthProbe = verifyCachedBackend(cached);
      }
      const probe = backendHealthProbe;
      try {
        return await probe;
      } finally {
        if (backendHealthProbe === probe) backendHealthProbe = null;
      }
    }
    if (backendStartPromise || backendProc || latestStatus.terminal) return null;
    const data = readPortFile();
    if (!data || !matchesRuntime(data)) return null;
    if (await previousOwner(data) !== 'reuse') return null;
    const ok = await pingHealth(data.port, timings.probeTimeoutMs, data);
    if (!ok) return null;
    if (backendStopping || retirement || backendProc || backendStartPromise || !infoMatchesRecord(data, readPortFile())) return null;
    adoptBackend(data, 're-attached to');
    return plainInfo(backendInfo);
  }

  async function verifyCachedBackend(cached) {
    const record = readPortFile();
    let reason = 'record_changed';
    const ok = infoMatchesRecord(cached, record)
      && await pingHealth(record.port, timings.probeTimeoutMs, record, value => {reason = value;});
    if (backendInfo !== cached || backendStopping) return plainInfo(backendInfo);
    if (ok) {
      backendLastVerifiedAt = now();
      backendHealthMissStartedAt = 0;
      return plainInfo(cached);
    }

    const missedAt = now();
    if (processIsAlive(cached.pid)) {
      if (!backendHealthMissStartedAt) backendHealthMissStartedAt = missedAt;
      const missAge = missedAt - backendHealthMissStartedAt;
      const completingWork = backendProc && lastOwnedCompletion
        && lastOwnedCompletion.instanceId === cached.instance_id
        && missedAt - lastOwnedCompletion.at < timings.unhealthyGraceMs
        && (reason === 'timeout' || reason === 'connection_error');
      if (missAge < timings.unhealthyGraceMs || completingWork) {
        backendLastVerifiedAt = missedAt;
        log(`[backend] health probe missed (${reason}); process alive, kill deferred (${missAge}ms${completingWork ? '; owned work still completing' : ''})`);
        return plainInfo(cached);
      }
    }

    log(`[backend] cached backend at 127.0.0.1:${cached.port} is no longer healthy`);
    const retiring = retireBackend(backendProc, cached);
    setBackendStatus('down');
    await retiring;
    scheduleRestart();
    return null;
  }

  function pingHealth(port, timeoutMs, record, failed = () => {}, signal) {
    return new Promise((resolve) => {
      const startedAt = now();
      let settled = false;
      let deadlineTimer;
      const finish = (ok, reason = '', timing = null) => {
        if (settled) return;
        settled = true;
        if (deadlineTimer !== undefined) clearTimer(deadlineTimer);
        const elapsed = Math.max(0, now() - startedAt);
        if (!ok || elapsed >= 250) log(`[backend] health probe elapsed_ms=${elapsed} result=${ok ? 'ok' : reason} loop_lag_ms=${Number.isFinite(timing?.last_lag_ms) ? timing.last_lag_ms : 'unknown'}`);
        if (!ok) failed(reason);
        resolve(ok);
      };
      const get = deps.httpGet || http.get;
      const req = get(
        {host: '127.0.0.1', port, path: '/health', timeout: timeoutMs, signal},
        (res) => {
          let body = '';
          res.on('data', (c) => (body += c));
          res.on('error', () => finish(false, 'connection_error'));
          res.on('aborted', () => finish(false, 'connection_error'));
          res.on('end', () => {
            try {
              const j = JSON.parse(body);
              const matches = backendIdentityMatches(record, j);
              finish(res.statusCode === 200 && matches,
                res.statusCode !== 200 ? `http_${res.statusCode}` : 'identity_mismatch', matches ? j.event_loop : null);
            } catch (_) {
              finish(false, 'invalid_response');
            }
          });
        },
      );
      req.on('error', () => {finish(false, 'connection_error');});
      const expire = () => {
        if (settled) return;
        finish(false, 'timeout');
        req.destroy();
      };
      req.on('timeout', expire);
      if (!settled) deadlineTimer = setTimer(expire, timeoutMs);
    });
  }

  function observeOwnedWork(chunk, stream, instanceId) {
    const lines = ((backendWorkLinePrefixes.get(stream) || '') + String(chunk)).split(/\r?\n/);
    backendWorkLinePrefixes.set(stream, lines.pop().slice(0, 256));
    for (const line of lines) {
      const fields = /^\[op\] level=info source=([\w.-]+) event=([\w.:-]+)(?:\s|$)/.exec(line);
      if (fields && COMPLETION_SOURCES.get(fields[2]) === fields[1]) {
        lastOwnedCompletion = {instanceId, at: now()};
      }
    }
  }

  function plainInfo(info) {
    if (!info || typeof info !== 'object' || typeof info.then === 'function') return null;
    const port = Number(info.port);
    const token = info.token != null ? String(info.token) : '';
    if (!Number.isFinite(port) || !token) return null;
    const out = {port, token};
    if (info.pid != null && Number.isFinite(Number(info.pid))) out.pid = Number(info.pid);
    return out;
  }

  function infoMatchesRecord(info, record) {
    return !!info
      && validPortRecord(record)
      && Number(info.port) === Number(record.port)
      && String(info.token || '') === String(record.token || '')
      && String(info.version || '') === String(record.version || '')
      && (info.host_runtime || 'python') === (record.host_runtime || 'python')
      && String(info.instance_id || '') === String(record.instance_id || '');
  }

  function removePortFileFor(info) {
    try {
      const record = readPortFile('');
      if (infoMatchesRecord(info, record) && fs.existsSync(portFile)) {
        fs.unlinkSync(portFile);
      }
    } catch (_) {}
  }

  function setBackendStatus(status, extra, terminal = false) {
    log('[backend] status: ' + status + (extra ? ' ' + extra : ''));
    latestStatus = {status};
    if (terminal) latestStatus.terminal = true;
    if (extra != null && (typeof extra === 'string' || typeof extra === 'number' || typeof extra === 'boolean')) {
      latestStatus.detail = extra;
    }
    const payload = {...latestStatus, info: plainInfo(backendInfo)};
    for (const win of getStatusWindows() || []) {
      if (win && !win.isDestroyed()) {
        try { win.webContents.send('backend:status', payload); } catch (_) {}
      }
    }
  }

  function resolveBackendCommand(args = ['--port-file', portFile], owner) {
    const selected = !owner || owner.host_runtime === 'rust' ? rustHost : undefined;
    return resolveBackendLaunch(appRoot, app.isPackaged ? resourcesPath : null, args, selected, rustMode);
  }

  async function checkBackendProcess(record) {
    const pid = Number(record?.pid);
    if (!Number.isSafeInteger(pid) || pid <= 1 ||
        !Number.isFinite(record.process_started_at) || record.process_started_at <= 0) return null;
    try {
      const {command, args} = resolveBackendCommand(['--check-backend-owner', String(pid),
        String(record.process_started_at), record.instance_id, portFile], record);
      const result = await runFile(command, args, {windowsHide: true, timeout: timings.forceKillTimeoutMs});
      const owner = JSON.parse(result.stdout);
      if (owner?.ui_pid === null && owner.ui_alive === null) return owner;
      if (!Number.isSafeInteger(owner?.ui_pid) || owner.ui_pid <= 1 ||
          (owner.ui_alive !== null && typeof owner.ui_alive !== 'boolean')) return null;
      return owner;
    } catch { return null; }
  }

  async function previousOwner(record) {
    if (!record || (launchId && record.instance_id === launchId)) return 'reuse';
    const alive = processIsAlive(record.pid);
    const owner = alive ? await checkBackendProcess(record) : null;
    if (alive && !owner && validPortRecord(record, expectedVersion)) return 'unverified';
    const ui = owner ? owner.ui_pid : record.ui_pid;
    if (ui == null) {
      if (owner?.ui_pid === null) return 'independent';
      return 'reuse';
    }
    if (!Number.isSafeInteger(ui) || ui <= 1) return 'protected';
    if (!alive) return 'retire';
    if (owner?.ui_alive === false || (owner?.ui_alive == null && !processIsAlive(ui))) return 'retire';
    return ui === process.pid && owner?.ui_alive === true ? 'reuse' : 'protected';
  }

  async function terminateOwnedBackend(proc, record, signal = 'SIGTERM') {
    const signaled = [];
    if (proc?.pid > 1 && !exitedChildren.has(proc) && proc.exitCode == null && proc.signalCode == null) {
      await terminateProcessTree(proc.pid, signal);
      signaled.push(Number(proc.pid));
    }
    const pid = Number(record?.pid);
    if (!Number.isSafeInteger(pid) || pid <= 1 || pid === proc?.pid) return signaled;
    const owner = await checkBackendProcess(record);
    if (owner && (owner.ui_pid === process.pid || owner.ui_alive === false)) {
      await terminateProcessTree(pid, signal);
      signaled.push(pid);
    } else {
      log(`[backend] skipping unverified port-file PID ${pid}`);
    }
    return signaled;
  }

  async function requestGracefulExit(prior) {
    const {proc, record} = prior;
    if (!record || !await pingHealth(record.port, timings.probeTimeoutMs, record)) return false;
    prior.observedEndpoint = true;
    const requestShutdown = deps.requestGracefulShutdown || requestBackendShutdown;
    try {
      return await requestShutdown(record, timings.shutdownRequestTimeoutMs)
        && await waitForBackendExit(proc, record, timings.shutdownGraceMs);
    } catch (error) {
      log('[backend] graceful shutdown request failed: ' + String(error?.message || error));
      return false;
    }
  }

  function retirementPids(prior) {
    const pids = new Set(prior.pids);
    // A verified endpoint permits waiting for its advertised PID. Signals require OS ownership.
    if (prior.observedEndpoint && prior.record.pid > 1) pids.add(prior.record.pid);
    return [...pids];
  }

  function groupExists(pgid) {
    try { process.kill(-pgid, 0); return true; }
    catch (error) { return error.code === 'EPERM'; }
  }

  async function drainExitedGroups() {
    for (const [pgid, instanceId] of ownedGroups) {
      for (const signal of ['SIGTERM', 'SIGKILL']) {
        if (!groupExists(pgid) || processIsAlive(pgid)) break;
        try {
          const {command, args} = resolveBackendCommand(['--check-backend-group',
            String(pgid), instanceId, String(process.pid)]);
          await runFile(command, args, {windowsHide: true, timeout: timings.forceKillTimeoutMs});
        } catch (error) {
          log('[backend] skipping unverified process group ' + pgid);
          break;
        }
        if (processIsAlive(pgid)) break;
        try { process.kill(-pgid, signal); }
        catch (error) { if (error.code !== 'ESRCH') return false; }
        const deadline = performance.now() + timings.forceKillTimeoutMs;
        while (groupExists(pgid) && performance.now() < deadline) await pause(timings.shutdownPollMs);
        if (signal === 'SIGKILL' && groupExists(pgid)) return false;
      }
      ownedGroups.delete(pgid);
    }
    return true;
  }

  async function forceBackendExit(prior) {
    const {proc, record} = prior;
    const alive = pid => !(pid === proc?.pid && (exitedChildren.has(proc)
      || proc.exitCode != null || proc.signalCode != null)) && processIsAlive(pid);
    for (const signal of ['SIGTERM', 'SIGKILL']) {
      for (const pid of await terminateOwnedBackend(proc, record, signal)) prior.pids.add(pid);
      const pids = retirementPids(prior);
      const deadline = performance.now() + timings.forceKillTimeoutMs;
      while (pids.some(alive) && performance.now() < deadline) await pause(timings.shutdownPollMs);
      if (pids.some(alive)) continue;
      if (prior.observedEndpoint && !prior.pids.size &&
          await pingHealth(record.port, timings.probeTimeoutMs, record)) continue;
      return true;
    }
    return false;
  }

  function retireBackend(proc, record, graceful = false) {
    const prior = retirement ||= {proc, record, pids: new Set(), pending: null, observedEndpoint: false};
    if (prior.pending) return prior.pending;
    backendInfo = null;
    backendLastVerifiedAt = 0;
    backendHealthMissStartedAt = 0;
    prior.pending = (async () => {
      const stoppedGracefully = graceful && await requestGracefulExit(prior);
      if (stoppedGracefully) log('[backend] graceful shutdown complete');
      else if (!await forceBackendExit(prior)) {
        setBackendStatus('failed', 'The previous backend is still running; its ownership record was retained.');
        return false;
      }
      if (ownedGroups.size && !await drainExitedGroups()) {
        setBackendStatus('failed', 'A backend helper is still running. Retry shutdown.');
        return false;
      }
      removePortFileFor(prior.record);
      if (backendProc === prior.proc) { backendProc = null; launchId = ''; }
      retirement = null;
      return stoppedGracefully ? 'graceful' : 'retired';
    })().finally(() => { prior.pending = null; });
    return prior.pending;
  }

  function terminateProcessTree(pid, signal) {
    if (!pid) return Promise.resolve(false);
    if (typeof deps.killProcessTree === 'function') {
      try {
        return Promise.resolve(deps.killProcessTree(Number(pid), signal))
          .then(() => true, () => false);
      } catch (_) {
        return Promise.resolve(false);
      }
    }
    if (process.platform === 'win32') {
      return new Promise((resolve) => {
        try {
          execFile('taskkill', ['/PID', String(pid), '/T', '/F'], {
            windowsHide: true,
            timeout: timings.forceKillTimeoutMs,
          }, (error) => resolve(!error));
        } catch (_) {
          resolve(false);
        }
      });
    }
    try {
      try {
        process.kill(-pid, signal);
      } catch (_) {
        process.kill(pid, signal);
      }
      return Promise.resolve(true);
    } catch (_) {
      return Promise.resolve(false);
    }
  }

  async function killVariant1EngineProcesses() {
    if (typeof deps.killVariant1EngineProcesses === 'function') {
      try { await deps.killVariant1EngineProcesses(); } catch (_) {}
      return;
    }
    const roots = [appRoot];
    if (app.isPackaged && resourcesPath) {
      roots.push(resourcesPath);
    }
    try {
      const dataRoot = getDataDir();
      if (dataRoot) {
        roots.push(path.join(dataRoot, 'models', 'speech', 'whisper'), path.join(dataRoot, 'runtime', 'llamacpp'));
      }
    } catch (_) {}
    const uniqueRoots = [...new Set(
      roots.filter(Boolean).map((value) => path.resolve(String(value)))
    )];

    if (process.platform === 'win32') {
      const psRoots = uniqueRoots
        .map((value) => `'${value.replace(/'/g, "''")}'`)
        .join(',');
      const ps = [
        `$roots = @(${psRoots});`,
        `Get-CimInstance Win32_Process -Filter "Name = 'llama-server.exe' OR Name = 'whisper-server.exe'" -ErrorAction Stop | ForEach-Object {`,
        '    $candidate = $_.ExecutablePath;',
        '    $owned = $false;',
        '    if ($candidate) {',
        '      foreach ($root in $roots) {',
        "        $prefix = $root.TrimEnd('\\') + '\\';",
        '        if ($candidate.Equals($root, [System.StringComparison]::OrdinalIgnoreCase) -or $candidate.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) { $owned = $true; break }',
        '      }',
        '    }',
        '    if ($owned) {',
        '      $engine = Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue',
        '      if ($engine -and $engine.Path -eq $candidate -and $engine.StartTime -and $_.CreationDate -and [Math]::Abs(($engine.StartTime.ToUniversalTime() - $_.CreationDate.ToUniversalTime()).Ticks) -lt 10) {',
        '        Stop-Process -InputObject $engine -Force -ErrorAction Stop',
        '      }',
        '    }',
        '}',
      ].join('\n');
      try {
        await runFile('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', ps], {
          windowsHide: true,
          timeout: timings.forceKillTimeoutMs,
        });
      } catch (error) {
        log('[backend] Windows engine cleanup failed: ' + String(error.stderr || error.code || 'lookup error').trim());
      }
    } else {
      try {
        const readMacIdentity = async pid => {
          const {command, args} = resolveBackendCommand(['--engine-identity', String(pid)]);
          const {stdout} = await runFile(command, args, {encoding:'utf8', timeout: timings.forceKillTimeoutMs});
          return JSON.parse(stdout);
        };
        const physicalRoots = uniqueRoots.map(root => { try { return fs.realpathSync(root); } catch { return root; } });
        await sweepPosixEngines(physicalRoots, {platform: process.platform, runFile, readMacIdentity, timeout: timings.forceKillTimeoutMs, log});
      } catch (error) {
        log('[backend] POSIX engine lookup failed: ' + String(error.code || error.message));
      }
    }
  }

  async function cleanupOrphanedSearch(proc, predecessor) {
    try {
      const dataDir = path.resolve(getDataDir());
      const directory = path.join(dataDir, 'data', 'searxng');
      if (!['docker.cid', 'podman.cid'].some(name => fs.existsSync(path.join(directory, name)))) return;
      if ((predecessor && !(predecessor.pid > 1)) ||
          !await waitForBackendExit(proc, predecessor, timings.forceKillTimeoutMs)) return;
      if (portFile && fs.existsSync(portFile)) {
        const current = JSON.parse(fs.readFileSync(portFile, 'utf8'));
        if (!validPortRecord(current) || !(current.pid > 1) || processIsAlive(current.pid)) return;
      }
      const {command, args} = resolveBackendCommand(['--cleanup-searxng', dataDir]);
      const options = {windowsHide: true, timeout: 45000};
      if (command === rustHost && rustMode === 'native') {
        options.env = {...process.env, VARIANT1_RUST_PACKAGED: '0'};
      }
      await runFile(command, args, options);
    } catch (error) {
      log('[backend] SearXNG cleanup could not be confirmed (code ' + (error.code || 'unknown') + ')');
    }
  }

  function readPortFile(version = expectedVersion) {
    try {
      const raw = fs.readFileSync(portFile, 'utf-8');
      const data = JSON.parse(raw);
      if (validPortRecord(data, version)) return data;
    } catch (_) {  }
    return null;
  }

  async function pollPortFile(timeoutMs, expectedInstanceId, signal) {
    const deadline = now() + timeoutMs;
    while (!signal.aborted) {
      const data = readPortFile();
      if (data?.instance_id === expectedInstanceId) return data;
      const remaining = deadline - now();
      if (remaining <= 0) break;
      await pause(Math.min(timings.portFilePollMs, remaining), signal);
    }
    throw new Error(signal.aborted ? 'startup cancelled' : 'port-file timeout');
  }

  async function healthCheck(port, timeoutMs, record, signal) {
    const deadline = now() + timeoutMs;
    do {
      const probeTime = Math.min(timings.probeTimeoutMs, Math.max(1, deadline - now()));
      if (signal.aborted) break;
      if (await pingHealth(port, probeTime, record, undefined, signal)) return;
      const remaining = deadline - now();
      if (remaining <= 0) break;
      await pause(Math.min(timings.healthRetryMs, remaining), signal);
    } while (now() < deadline);
    throw new Error(signal.aborted ? 'startup cancelled' : 'health timeout');
  }

  function adoptBackend(data, label) {
    backendInfo = {
      port: data.port,
      token: data.token,
      pid: data.pid,
      ui_pid: data.ui_pid,
      process_started_at: data.process_started_at,
      version: data.version,
      host_runtime: data.host_runtime,
      instance_id: data.instance_id,
    };
    backendLastVerifiedAt = now();
    backendHealthMissStartedAt = 0;
    clearScheduledRestarts();
    scheduleStableRestartReset();
    log(`[backend] ${label} 127.0.0.1:${data.port} (pid ${data.pid || '?'})`);
    setBackendStatus('ready');
  }

  function clearStableRestartReset() {
    if (restartStabilityTimer !== null) {
      clearTimer(restartStabilityTimer);
      restartStabilityTimer = null;
    }
  }

  function scheduleStableRestartReset() {
    clearStableRestartReset();
    if (backendRestarts <= 0) return;
    restartStabilityTimer = setTimer(async () => {
      restartStabilityTimer = null;
      const candidate = backendInfo;
      if (backendStopping || !candidate) return;
      let healthy = false;
      try {
        healthy = await pingHealth(
          candidate.port,
          timings.probeTimeoutMs,
          candidate,
        );
      } catch (_) {
        healthy = false;
      }
      if (backendStopping || backendInfo !== candidate) return;
      if (!healthy) {
        log('[backend] stability probe missed; restart budget reset deferred');
        scheduleStableRestartReset();
        return;
      }
      backendRestarts = 0;
      log('[backend] remained healthy; restart budget reset');
    }, timings.restartResetMs);
  }

  function clearScheduledRestarts() {
    if (restartTimer !== null) {
      clearTimer(restartTimer);
      restartTimer = null;
    }
    if (restartBudgetTimer !== null) {
      clearTimer(restartBudgetTimer);
      restartBudgetTimer = null;
    }
    clearStableRestartReset();
  }

  async function startBackend() {
    if (backendStopPromise) return;
    if (backendStartPromise) return backendStartPromise;
    backendStopping = false;
    startupController = new AbortController();
    backendStartPromise = startBackendOnce(startupController);
    try {
      return await backendStartPromise;
    } finally {
      startupController.abort();
      startupController = null;
      backendStartPromise = null;
    }
  }

  async function retryBackend() {
    if (latestStatus.status !== 'failed' || backendStopping || backendStopPromise || backendStartPromise || backendInfo) {
      return {ok: false};
    }
    clearScheduledRestarts();
    backendRestarts = 0;
    setBackendStatus('starting');
    await startBackend();
    return {ok: true};
  }

  async function startBackendOnce(controller) {
    const {signal} = controller;
    if (rustHost !== undefined) {
      try { resolveBackendCommand(); }
      catch {
        setBackendStatus('failed', 'Set VARIANT1_RUST_HOST to an absolute, executable development host path.', true);
        return;
      }
    }
    if (ownedGroups.size && !await drainExitedGroups()) return scheduleRestart();
    if (backendStopping || signal.aborted) return;
    if (retirement) {
      const previous = retirement.record;
      const versionHandoff = previous && !validPortRecord(previous, expectedVersion);
      if (!await retireBackend(retirement.proc, previous, versionHandoff)) return scheduleRestart();
      if (backendStopping || signal.aborted) return;
    }
    const existing = readPortFile('');
    if (backendProc && (!existing || (backendInfo && !infoMatchesRecord(backendInfo, existing)))) {
      if (!await retireBackend(backendProc, backendInfo)) return scheduleRestart();
      if (backendStopping || signal.aborted) return;
      return startBackendOnce(controller);
    }
    const ownership = await previousOwner(existing);
    if (backendStopping || signal.aborted) return;
    if (existing && !infoMatchesRecord(existing, readPortFile(''))) return startBackendOnce(controller);
    if (ownership === 'protected' || ownership === 'independent') {
      setBackendStatus('failed', ownership === 'protected'
        ? 'Another app instance owns this profile. Quit that instance and retry.'
        : 'A separately started backend owns this profile. Stop it and retry.', true);
      return;
    }
    if (existing && ownership === 'unverified' && !matchesRuntime(existing)) {
      setBackendStatus('failed', 'Could not verify the previous host. Stop it before changing runtimes.', true);
      return;
    }
    if (existing && (ownership === 'retire' || !validPortRecord(existing, expectedVersion) || !matchesRuntime(existing))) {
      log(ownership === 'retire' ? '[backend] retiring a previous desktop instance'
        : `[backend] retiring prior backend version ${existing.version} before starting ${expectedVersion}`);
      const stopped = await retireBackend(backendProc, existing, true);
      if (!stopped) return scheduleRestart();
      if (backendStopping || signal.aborted) return;
    } else if (existing) {
      const acceptExisting = label => {
        if (backendStopping || signal.aborted) return;
        if (!infoMatchesRecord(existing, readPortFile(''))) return startBackendOnce(controller);
        if (ownership === 'unverified') {
          setBackendStatus('failed', 'Could not verify the running backend’s owner. Stop it and retry.', true);
          return;
        }
        adoptBackend(existing, label);
      };
      try {
        await healthCheck(existing.port, Math.min(4000, timings.healthTimeoutMs), existing, signal);
        return acceptExisting('reusing live backend at');
      } catch (_) {
        if (signal.aborted) return;
        if (processIsAlive(existing.pid)) {
          log(
            '[backend] existing backend is alive but still starting/unhealthy; '
            + `waiting ${timings.unhealthyGraceMs}ms before replacement`,
          );
          try {
            await healthCheck(
              existing.port,
              Math.max(1, timings.unhealthyGraceMs),
              existing,
              signal,
            );
            return acceptExisting('reusing recovered backend at');
          } catch (_) {
          }
        }
        log('[backend] existing port-file backend not healthy; spawning fresh');
        if (backendStopping) return;
        if (!await retireBackend(backendProc, existing)) return scheduleRestart();
        if (backendStopping || signal.aborted) return;
      }
    }

    const replacement = readPortFile('');
    if (replacement) {
      if (!infoMatchesRecord(existing, replacement)) return startBackendOnce(controller);
      setBackendStatus('failed', 'Could not clear the previous backend record. Check profile permissions and retry.', true);
      return;
    }
    backendInfo = null;
    backendLastVerifiedAt = 0;
    await killVariant1EngineProcesses();
    if (backendStopping) return;
    await cleanupOrphanedSearch(null, existing);
    if (backendStopping) return;
    if (readPortFile('')) return startBackendOnce(controller);

    let launch;
    try { launch = resolveBackendCommand(); }
    catch (error) {
      log('[backend] ' + error.message);
      setBackendStatus('failed', 'The packaged backend is missing. Repair or reinstall VARIANT-1.', true);
      return;
    }
    const { command, args, label } = launch;
    const launchInstanceId = createInstanceId();
    log(`[backend] launching via ${label}: ${command} ${args.join(' ')}`);
    setBackendStatus('starting');

    let child;
    try {
      const spawnCwd = app.isPackaged ? resourcesPath : appRoot;
      const playwrightBrowsersPath = app.isPackaged
        ? path.join(getDataDir(), 'runtimes', 'playwright')
        : path.join(appRoot, 'backend', '.playwright-browsers');
      child = spawnProcess(command, args, {
        cwd: spawnCwd,
        windowsHide: true,
        detached: process.platform !== 'win32',
        env: backendSpawnEnv(
          process.env,
          getDataDir(),
          process.pid,
          launchInstanceId,
          playwrightBrowsersPath,
          !app.isPackaged && command === process.env.VARIANT1_RUST_HOST,
        ),
      });
      backendProc = child;
      launchId = launchInstanceId;
      lastOwnedCompletion = null;
      backendWorkLinePrefixes.clear();
    } catch (err) {
      log('[backend] spawn threw: ' + err.message);
      return scheduleRestart();
    }

    if (child.stdout && typeof child.stdout.on === 'function') {
      child.stdout.on('data', (d) => {if(backendProc === child)observeOwnedWork(d,'stdout',launchInstanceId);logStream('[backend] ', d);});
    }
    if (child.stderr && typeof child.stderr.on === 'function') {
      child.stderr.on('data', (d) => {if(backendProc === child)observeOwnedWork(d,'stderr',launchInstanceId);logStream('[backend:err] ', d);});
    }

    let rejectProcessFailure;
    const processFailure = new Promise((_, reject) => { rejectProcessFailure = reject; });
    let processFailureReported = false;
    const reportProcessFailure = (err) => {
      if (processFailureReported) return;
      processFailureReported = true;
      controller.abort();
      rejectProcessFailure(err);
    };

    child.on('error', (err) => {
      flushLogStreams();
      log('[backend] process error: ' + err.message +
        (err.code === 'ENOENT' ? ' (Python not found — install deps: pip install -r backend/requirements.txt)' : ''));
      reportProcessFailure(err);
    });

    child.on('exit', (code, signal) => {
      exitedChildren.add(child);
      if (process.platform !== 'win32' && child instanceof ChildProcess && child.pid > 1 && groupExists(child.pid)) {
        ownedGroups.set(child.pid, launchInstanceId);
      }
      flushLogStreams();
      log(`[backend] exited code=${code} signal=${signal}`);
      const isCurrent = backendProc === child;
      const wasReady = !!backendInfo;
      if (isCurrent) {
        backendProc = null;
        backendInfo = null;
        backendLastVerifiedAt = 0;
      }
      if (isCurrent && wasReady && !backendStopping) {
        setBackendStatus('down');
        scheduleRestart();
      }
      reportProcessFailure(new Error(`backend exited before ready (${code ?? signal ?? 'unknown'})`));
    });

    try {
      const readiness = (async () => {
        const data = await pollPortFile(
          timings.portFileTimeoutMs, launchInstanceId, signal);
        if (!matchesRuntime(data)) throw new Error('The selected host runtime did not start');
        await healthCheck(data.port, timings.healthTimeoutMs, data, signal);
        return data;
      })();
      const data = await Promise.race([readiness, processFailure]);
      if (backendStopping || backendProc !== child) return;
      adoptBackend(data, 'ready on');
    } catch (err) {
      log('[backend] failed to become ready: ' + err.message);
      if (backendStopping) return;
      const record = readPortFile();
      const launched = record?.instance_id === launchInstanceId ? record : null;
      if (!await retireBackend(child, launched)) return scheduleRestart();
      if (backendStopping) return;
      if (!readPortFile('')) await killVariant1EngineProcesses();
      await cleanupOrphanedSearch(child, launched);
      backendInfo = null;
      backendLastVerifiedAt = 0;
      if (!backendStopping) scheduleRestart();
    }
  }

  function scheduleRestart() {
    clearStableRestartReset();
    if (backendStopping || restartTimer !== null || restartBudgetTimer !== null) return;
    if (backendRestarts >= MAX_BACKEND_RESTARTS) {
      log('[backend] giving up after ' + backendRestarts + ' restarts.');
      setBackendStatus('failed', 'The backend could not start after repeated attempts.');
      restartBudgetTimer = setTimer(() => {
        restartBudgetTimer = null;
        if (backendStopping || (!retirement && (backendInfo || backendProc))) return;
        backendRestarts = 0;
        log('[backend] restart budget reset; trying again');
        startBackend();
      }, timings.restartResetMs);
      return;
    }
    backendRestarts += 1;
    const delay = Math.min(
      timings.restartBaseMs * 2 ** (backendRestarts - 1),
      timings.restartMaxMs,
    );
    log(`[backend] restart #${backendRestarts} in ${delay}ms`);
    restartTimer = setTimer(() => {
      restartTimer = null;
      startBackend();
    }, delay);
  }

  function processIsAlive(pid) {
    if (!Number.isInteger(Number(pid)) || Number(pid) <= 0) return false;
    if (typeof deps.isProcessAlive === 'function') {
      try { return !!deps.isProcessAlive(Number(pid)); }
      catch (error) { log('[backend] process liveness probe failed; checking OS liveness: ' + String(error?.message || error)); }
    }
    try {
      process.kill(Number(pid), 0);
      return true;
    } catch (error) {
      return !!(error && error.code === 'EPERM');
    }
  }

  function pause(ms, signal) {
    if (!signal) return new Promise(resolve => setTimer(resolve, ms));
    if (signal.aborted) return Promise.resolve();
    return new Promise(resolve => {
      const finish = () => {
        clearTimer(timer);
        signal.removeEventListener('abort', finish);
        resolve();
      };
      const timer = setTimer(finish, ms);
      signal.addEventListener('abort', finish, {once: true});
    });
  }

  async function waitForBackendExit(proc, info, timeoutMs) {
    if (typeof deps.waitForBackendExit === 'function') {
      return !!(await deps.waitForBackendExit(proc, info, timeoutMs));
    }
    const pids = new Set();
    if (proc && proc.pid) pids.add(Number(proc.pid));
    if (info && info.pid) pids.add(Number(info.pid));
    const deadline = performance.now() + timeoutMs;
    do {
      if (pids.size > 0) {
        if ([...pids].every((pid) => !processIsAlive(pid))) return true;
      } else if (info && info.port) {
        const healthy = await pingHealth(
          info.port,
          Math.min(timings.probeTimeoutMs, 300),
          info,
        );
        if (!healthy) return true;
      } else if (!proc || proc.exitCode != null || proc.signalCode != null) {
        return true;
      }
      if (performance.now() >= deadline) return false;
      await pause(Math.min(timings.shutdownPollMs, Math.max(1, deadline - performance.now())));
    } while (performance.now() <= deadline);
    return false;
  }

  let lastStopped = {pids: [], info: null};

  async function stopBackendOnce() {
    backendStopping = true;
    clearScheduledRestarts();
    await backendStartPromise?.catch(() => {});
    await retirement?.pending;
    const proc = retirement?.proc || backendProc;
    const record = readPortFile('');
    const candidate = retirement?.record || backendInfo || (proc && record?.instance_id !== launchId ? null : record);
    backendHealthProbe = null;
    if (!proc && !retirement && !backendInfo && candidate) {
      const ownership = await previousOwner(candidate);
      if (ownership !== 'retire' && ownership !== 'reuse') return drainExitedGroups();
    }
    const stopped = await retireBackend(proc, candidate, true);
    if (stopped) {
      if (stopped !== 'graceful') {
        if ((proc || candidate) && !readPortFile('')) await killVariant1EngineProcesses();
        if (portFile) await cleanupOrphanedSearch(proc, candidate);
      }
      lastStopped = {pids: [], info: null};
    } else {
      lastStopped = {pids: retirementPids(retirement), info: candidate};
    }
    return !!stopped;
  }

  async function confirmBackendStopped(timeoutMs = timings.forceKillTimeoutMs) {
    const {pids, info} = lastStopped;
    const deadline = performance.now() + timeoutMs;
    for (;;) {
      const remaining = pids.filter((pid) => processIsAlive(pid));
      for (const pgid of ownedGroups.keys()) if (groupExists(pgid)) remaining.push(pgid);
      const serving = !remaining.length && info && info.port
        ? await pingHealth(info.port, Math.min(timings.probeTimeoutMs, 300), info).catch(() => false)
        : false;
      if (!remaining.length && !serving) return {stopped: true, remaining: []};
      if (performance.now() >= deadline) return {stopped: false, remaining};
      await pause(Math.min(timings.shutdownPollMs, Math.max(1, deadline - performance.now())));
    }
  }

  function stopBackend() {
    backendStopping = true;
    startupController?.abort();
    if (backendStopPromise) return backendStopPromise;
    backendStopPromise = stopBackendOnce().finally(() => {
      backendStopPromise = null;
    });
    return backendStopPromise;
  }

  return {
    setPortFile,
    getInfo,
    setBackendStatus,
    getStatus: () => ({...latestStatus}),
    retryBackend,
    startBackend,
    stopBackend,
    confirmBackendStopped,
    killVariant1EngineProcesses,
  };
}

/**
 * Register backend:getInfo for renderers. Lives next to the backend manager so
 * main.js does not hold IPC bodies for the Python hub.
 *
 * @param {object} opts
 * @param {import('electron').IpcMain} opts.ipcMain
 * @param {(event: any) => boolean} opts.isTrustedIpcSender  Bound to the owning Deck window.
 * @param {() => object|null} opts.getInfo
 */
function registerBackendIpc({ ipcMain, isTrustedIpcSender, getInfo, getStatus, retryBackend }) {
  ipcMain.handle('backend:getStatus', event => isTrustedIpcSender(event) ? getStatus?.() ?? null : null);
  ipcMain.handle('backend:retry', event => {
    if (!isTrustedIpcSender(event) || !retryBackend) return {ok: false};
    return retryBackend();
  });
  ipcMain.handle('backend:getInfo', async (event) => {
    if (!isTrustedIpcSender(event)) return null;
    try {
      return await getInfo();
    } catch (_) {
      return null;
    }
  });
}

module.exports = {
  resolveBackendLaunch,
  createBackendManager,
  registerBackendIpc,
  validPortRecord,
  backendIdentityMatches,
  backendSpawnEnv,
  requestBackendShutdown,
  resolvePosixEngineExecutable,
  isOwnedPosixEnginePath,
  POSIX_ENGINE_NAMES,
};
