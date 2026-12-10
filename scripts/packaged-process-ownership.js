'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const {setTimeout: delay} = require('node:timers/promises');
const {backendIdentityMatches, validPortRecord} = require('../electron-backend');

async function readProc(file) {
  try { return await fs.readFile(file, 'utf8'); }
  catch (error) {
    if (error.code === 'ENOENT' || error.code === 'ESRCH') return '';
    throw error;
  }
}

async function liveProcess(pid) {
  if (process.platform === 'linux') {
    const stat = await readProc(`/proc/${pid}/stat`);
    if (!stat) return null;
    // comm (field 2) may contain spaces and parentheses. Field 22 is the
    // process start tick, which distinguishes a reused PID during shutdown.
    const fields = stat.slice(stat.lastIndexOf(')') + 2).trim().split(/\s+/);
    return fields[0] === 'Z' || fields[0] === 'X' ? null : fields[19];
  }
  try { process.kill(pid, 0); return true; }
  catch (error) {
    if (error.code === 'ESRCH') return null;
    throw error;
  }
}

async function checkLinuxOwners(desktopPid, backendPid, profile, portFile) {
  const singleton = await fs.readlink(path.join(profile, 'SingletonLock'));
  assert.ok(singleton.endsWith('-' + desktopPid), 'Electron must hold the disposable profile singleton lock');
  // Inspect only processes launched by threads of this desktop instance.
  const taskDir = `/proc/${desktopPid}/task`;
  const children = new Set();
  for (const tid of await fs.readdir(taskDir)) {
    const list = await readProc(path.join(taskDir, tid, 'children'));
    for (const pid of list.trim().split(/\s+/).filter(Boolean)) children.add(Number(pid));
  }
  const matches = [];
  // Electron resolves its userData directory, while TMPDIR may be a symlink.
  const canonicalPortFile = await fs.realpath(portFile);
  for (const pid of children) {
    const args = (await readProc(`/proc/${pid}/cmdline`)).split('\0');
    const flag = args.indexOf('--port-file');
    if (flag >= 0 && await fs.realpath(args[flag + 1]) === canonicalPortFile) matches.push(pid);
  }
  assert.deepEqual(matches, [backendPid], 'Electron must own exactly one backend for its port file');
}

async function captureOwnership({child, profile, browser}) {
  assert.ok(child.pid && child.exitCode === null && child.signalCode === null, 'The test launcher must still be running');
  const {processInfo} = await browser.call('SystemInfo.getProcessInfo');
  const desktops = processInfo.filter(info => info.type.toLowerCase() === 'browser');
  assert.equal(desktops.length, 1, 'Expected one Electron main process for this profile');
  const desktopPid = desktops[0].id;
  const portFile = path.join(profile, 'backend.json');
  const record = JSON.parse(await fs.readFile(portFile, 'utf8'));
  assert.ok(validPortRecord(record) && Number.isSafeInteger(record.pid) && record.pid > 1, 'Invalid backend ownership record');
  if (process.platform === 'linux') {
    // An AppImage launcher can have a different PID from its Electron main.
    await checkLinuxOwners(desktopPid, record.pid, profile, portFile);
  } else {
    assert.equal(desktopPid, child.pid, 'Connected desktop must be the launched executable');
  }
  const base = 'http://127.0.0.1:' + record.port;
  const health = await fetch(base + '/health', {signal: AbortSignal.timeout(5000), redirect: 'error'});
  assert.ok(health.ok && backendIdentityMatches(record, await health.json()), 'Serving backend must match the profile identity and version');
  const status = await fetch(base + '/v1/status', {
    headers: {Authorization: 'Bearer ' + record.token}, signal: AbortSignal.timeout(5000), redirect: 'error',
  });
  assert.ok(status.ok && typeof (await status.json()).ready === 'boolean', 'The profile credential must authenticate to the serving backend');
  const desktopStart = await liveProcess(desktopPid);
  const backendStart = await liveProcess(record.pid);
  assert.ok(desktopStart && backendStart, 'Desktop and backend must both be alive');
  return {desktopPid, desktopStart, backendPid: record.pid, backendStart, instanceId: record.instance_id, version: record.version};
}

async function verifyStopped(owners, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  do {
    const desktop = await liveProcess(owners.desktopPid);
    const backend = await liveProcess(owners.backendPid);
    if (desktop !== owners.desktopStart && backend !== owners.backendStart) return;
    await delay(100);
  } while (Date.now() < deadline);
  throw new Error(`Desktop ${owners.desktopPid} or backend ${owners.backendPid} survived a normal quit`);
}

module.exports = {captureOwnership, verifyStopped};
