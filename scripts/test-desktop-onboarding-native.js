'use strict';

const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const {randomUUID} = require('node:crypto');
const {once} = require('node:events');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {setTimeout: delay} = require('node:timers/promises');

const root = path.resolve(__dirname, '..');

function launch() {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'variant1-onboarding-'));
  const cases = process.platform === 'darwin'
    ? [['new', 'smoke'], ['new', 'headless'], ['new', 'missing'], ['new', 'returning'],
      ['granted', 'granted'], ['granted', 'returning'], ['retry', 'rejected'], ['retry', 'retry']]
    : [['new', 'other-host']];
  cases.push(['models', 'model-setup']);
  try {
    for (const [name, scenario] of cases) {
      const profile = path.join(temp, name);
      fs.mkdirSync(profile, {recursive: true});
      const env = {...process.env, VARIANT1_E2E_SMOKE: scenario === 'smoke' ? '1' : '0'};
      const args = scenario === 'headless' ? ['--headless'] : [];
      execFileSync(require('electron'), [...args, __filename, profile, scenario], {cwd: root, env, timeout: 45000, stdio: 'inherit'});
    }
  } finally {
    fs.rmSync(temp, {recursive: true, force: true, maxRetries: 4, retryDelay: 100});
  }
}

async function until(check, label) {
  for (let i = 0; i < 240; i++) {
    if (await check()) return;
    await delay(40);
  }
  throw new Error('Timed out waiting for ' + label);
}

async function runNative() {
  const {app, ipcMain, protocol} = require('electron');
  const {WebSocketServer} = require('ws');
  const boot = require('../electron-app-boot');
  const [profile, scenario] = process.argv.slice(-2);
  assert.equal(path.dirname(path.dirname(profile)), path.resolve(os.tmpdir()));
  assert.match(path.basename(path.dirname(profile)), /^variant1-onboarding-/);
  app.setPath('userData', profile);
  boot.applyGpuFlags(app);
  boot.registerVariant1Scheme(protocol);
  await app.whenReady();
  boot.registerVariant1Protocol(protocol, root);

  const token = randomUUID();
  const server = new WebSocketServer({host: '127.0.0.1', port: 0, path: '/ws',
    verifyClient: ({req}) => new URL(req.url, 'http://localhost').searchParams.get('token') === token});
  await once(server, 'listening');
  const desktop = [];
  const hydrated = new Set();
  let lookup = 0, online = false, primarySocket, permissionRequestId;
  const models = scenario === 'model-setup' ? require('./native-model-setup')() : null;
  const granted = scenario === 'granted' || !!models;
  server.on('connection', (socket, req) => {
    if (!new URL(req.url, 'http://localhost').searchParams.has('view_role')) primarySocket = socket;
    socket.on('message', data => {
      const command = JSON.parse(data);
      const {type, request_id} = command;
      models?.respond(socket, command);
      if (type === 'model:list') hydrated.add(socket);
      if (!type.startsWith('desktop:')) return;
      desktop.push(type);
      if (type === 'desktop:permissions:request') {
        permissionRequestId = request_id;
        if (scenario === 'rejected') {
          socket.send(JSON.stringify({type: 'desktop:status', request_id, ok: false, error: {code: 'desktop_status_failed', message: 'Driver unavailable'}}));
          return;
        }
      }
      socket.send(JSON.stringify({type: 'desktop:status', request_id, ok: true, platform: 'darwin',
        can_request_permissions: true, driver: {available: true, state: 'stopped'},
        permissions: {accessibility: granted, screen_recording: granted},
        ...(type === 'desktop:permissions:request' ? {permission_request: {started: true}} : {})}));
    });
  });
  const getInfo = () => { lookup++; return online ? {port: server.address().port, token} : null; };
  const security = boot.createWindowSecurity({getDeckWindow: () => windows.getDeckWindow(), getMonitorWindow: () => null, log() {}});
  const windows = require('../electron-app-windows').createAppWindows({appRoot: root, hardenAppWindow: security.hardenAppWindow});
  require('../electron-backend').registerBackendIpc({ipcMain, getInfo, isTrustedIpcSender: event => security.isTrustedIpcSender(event, windows.getDeckWindow())});
  require('../electron-chat-windows').createChatWindows({appRoot: root, ...windows, ...security, getBackendInfo: getInfo, show: false});
  ipcMain.handle('workbench:window:control', () => ({ok: true}));
  ipcMain.handle('workbench:browser:downloads', () => ({ok: true, downloads: []}));
  ipcMain.handle('update:getState', () => null);
  ipcMain.handle('settings:getStartupStatus', () => ({enabled: false}));
  ipcMain.handle('settings:get', () => ({}));
  const win = windows.openDeckWindow();
  const run = code => win.webContents.executeJavaScript(code);
  const marker = () => run("localStorage.getItem('variant1.desktop-permission-onboarding')");
  const ready = count => until(() => hydrated.size >= count, 'Deck hydration ' + count);
  try {
    await until(() => lookup > 0, 'offline backend lookup');
    assert.equal(!!(await marker()), scenario === 'returning', 'marker before the backend is reachable');
    assert.deepEqual(desktop, []);
    const canonical = win.webContents.getURL();
    assert.equal(await run('window.variant1Deck.modelSetupOwner'), !['smoke', 'headless'].includes(scenario));
    if (scenario === 'missing') await win.loadURL(canonical + '&fixture=1');
    online = true;
    win.webContents.send('backend:status', {status: 'ready'});
    await ready(1);
    let beforeSettings;
    if (models) {
      await models.check(win, run, until);
      assert.deepEqual(desktop, process.platform === 'darwin' ? ['desktop:status'] : []);
    } else if (scenario === 'missing') {
      assert.equal(await run('window.variant1Deck.modelSetupOwner'), false);
      assert.equal(await run('!!window.variant1Deck.desktopPermissionOnboarding'), false);
      assert.equal((await run("window.variant1Deck.openChatWindow('separate', 'Separate chat')")).ok, true);
      await ready(2);
      assert.deepEqual(desktop, [], 'fixture and detached chat on a fresh profile');
      assert.equal(await marker(), null);
      await win.loadURL(canonical);
      await ready(3);
      await until(() => desktop.includes('desktop:permissions:request'), 'permission request');
      primarySocket.close(1012);
      await ready(4);
      win.reload();
      await ready(5);
      assert.deepEqual(desktop, ['desktop:status', 'desktop:permissions:request']);
      assert.equal(await marker(), permissionRequestId);
    } else if (scenario === 'rejected' || scenario === 'retry') {
      await until(() => !!permissionRequestId, 'automatic permission request');
      await until(async () => (await marker()) === (scenario === 'rejected' ? null : permissionRequestId), 'request outcome in the profile');
      assert.deepEqual(desktop, ['desktop:status', 'desktop:permissions:request']);
    } else if (granted) {
      await until(marker, 'granted status recorded');
      assert.deepEqual(desktop, ['desktop:status']);
    } else {
      assert.deepEqual(desktop, []);
      assert.equal(!!(await marker()), scenario === 'returning');
      if (scenario === 'returning') {
        beforeSettings = desktop.length;
        win.webContents.send('deck:navigate', 'settings');
        const control = "[...document.querySelectorAll('nav button')].find(button => button.textContent === 'Desktop control')";
        await until(() => run('!!' + control), 'Desktop control settings navigation');
        await run(control + '.click()');
        const retry = "[...document.querySelectorAll('.desktop-card button')].find(button => button.textContent === 'Allow CuaDriver' && !button.disabled)";
        await until(() => run('!!' + retry), 'explicit Settings retry');
        assert.ok(desktop.length > 0 && desktop.every(type => type === 'desktop:status'));
        await run(retry + '.click()');
        await until(() => desktop.includes('desktop:permissions:request'), 'manual request');
        assert.equal(desktop.filter(type => type === 'desktop:permissions:request').length, 1);
      }
    }
    console.log('Native desktop onboarding', scenario, JSON.stringify({
      automatic: desktop.slice(0, beforeSettings), settings: beforeSettings === undefined ? [] : desktop.slice(beforeSettings),
    }));
  } finally {
    for (const socket of server.clients) socket.terminate();
    server.close();
  }
}

if (process.versions.electron) {
  const {app} = require('electron');
  runNative().then(() => app.quit(), error => { console.error(error); app.exit(1); });
} else {
  launch();
}
