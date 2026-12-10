'use strict';

// Exercise the pinned updater's packaged feed resolution with offline HTTP,
// then the user-driven download/install lifecycle with a controllable updater.

const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const {EventEmitter} = require('events');
const {createUpdateService, installModeFor, CHECK_INTERVAL_MS} = require('../electron-updates');

const app = (packaged = true, order = []) => ({isPackaged: packaged, getVersion: () => '0.1.1-preview.3', quit: () => order.push(['quit'])});
const tick = () => new Promise(resolve => setImmediate(resolve));

function fakeUpdater() {
  const updater = new EventEmitter();
  updater.calls = [];
  updater.next = {isUpdateAvailable: true, updateInfo: {version: '0.1.1-preview.4', releaseName: 'Preview 4'}};
  updater.setFeedURL = feed => updater.calls.push(['feed', feed]);
  updater.checkForUpdates = async () => {
    updater.calls.push(['check']);
    if (updater.next instanceof Error) throw updater.next;
    return updater.next;
  };
  updater.downloadUpdate = token => new Promise((resolve, reject) => {
    updater.calls.push(['download']);
    updater.finishDownload = resolve;
    token.onCancel = () => reject(new Error('cancelled'));
  });
  // BaseUpdater.install(): sync failures dispatch 'error' and return false or
  // throw; a failed launch arrives later as an 'error' event.
  updater.quitAndInstallCalled = false;
  updater.installBehaviour = 'ok';
  updater.install = (silent, runAfter) => {
    updater.calls.push(['install', silent, runAfter]);
    updater.quitAndInstallCalled = true;
    if (updater.installBehaviour === 'throw') throw new Error('spawn failed\nstack');
    if (updater.installBehaviour === 'false') { updater.emit('error', new Error('No update filepath provided')); return false; }
    if (updater.installBehaviour === 'async') setImmediate(() => updater.emit('error', new Error('spawn EACCES')));
    return true;
  };
  updater.quitAndInstall = () => { throw new Error('quitAndInstall quits even when the installer fails to start'); };
  return updater;
}

function token() {
  const t = {cancelled: false, onCancel: null, cancel() { t.cancelled = true; if (t.onCancel) t.onCancel(); }};
  return t;
}

function testService(resourcesPath, overrides = {}) {
  const updater = overrides.updater || fakeUpdater();
  const states = [], order = [], graces = [];
  let clock = 1000;
  const timers = [];
  const svc = createUpdateService({
    app: overrides.app || app(true, order),
    shell: {openExternal: async url => { order.push(['open', url]); }},
    env: overrides.env || {},
    platform: overrides.platform || 'win32',
    resourcesPath,
    log: () => {},
    broadcast: state => states.push(state),
    prepareInstall: overrides.prepareInstall || (async () => { order.push(['prepare']); }),
    resumeAfterFailedInstall: async () => { order.push(['resume']); },
    after: (ms, fn) => { graces.push({ms, fn}); return () => { graces.splice(graces.findIndex(g => g.fn === fn), 1); }; },
    now: () => (clock += 1000),
    every: (fn, ms) => { timers.push({fn, ms}); return {unref() {}}; },
    stopEvery: () => {},
    loadUpdater: () => updater,
    newCancellation: token,
  });
  return {svc, updater, states, order, timers, graces};
}

const githubConfig = [
  'provider: github', 'owner: Nocturn3529', 'repo: VARIANT-1',
  'releaseType: prerelease', 'updaterCacheDirName: variant-1-updater',
].join('\n');

async function checkPackagedFeed(resourcesPath) {
  const {NsisUpdater} = require('electron-updater');
  const {ElectronAppAdapter} = require('electron-updater/out/ElectronAppAdapter');
  const {HttpError} = require(require.resolve('builder-util-runtime', {
    paths: [path.dirname(require.resolve('electron-updater'))],
  }));
  const packagePath = path.join(resourcesPath, 'app.asar', 'package.json');
  const packaged = {...app(), whenReady: async () => {}, getName: () => 'VARIANT-1', getAppPath: () => path.dirname(packagePath),
    getVersion: () => JSON.parse(fs.readFileSync(packagePath, 'utf8')).version,
    getPath: () => path.join(resourcesPath, 'fixture-user-data')};
  const base = 'https://github.com/Nocturn3529/VARIANT-1/releases';
  const release = base + '/download/v0.1.1-preview.4/';
  const installer = 'VARIANT-1-0.1.1-preview.4-x64-Setup.exe';
  const sha512 = 'fyZeSap14gTibnSM8oj+jw/FykmYspBSP8dH9O3B1kmJr2M0NZ9iOmXXCBOILfU6/YXuzy04q1ZR1w0slOOkjQ==';
  // The published Windows metadata for preview.4 is latest.yml. Other
  // prerelease tags in the Atom feed must not redirect a preview install.
  const manifest = ['version: 0.1.1-preview.4', 'files:', '  - url: ' + installer,
    '    sha512: ' + sha512, '    size: 246002172'].join('\n');
  const atom = '<feed xmlns="http://www.w3.org/2005/Atom">' +
    ['0.1.2-rc.1', '0.1.1-preview.4'].map(version =>
      '<entry><title>VARIANT-1 ' + version + '</title><link href="' + base + '/tag/v' + version + '"/></entry>'
    ).join('') + '</feed>';
  const configPath = path.join(resourcesPath, 'app-update.yml');
  async function check(env, expectedUrls, expectedStatus = 'available') {
    const updater = new NsisUpdater(null, new ElectronAppAdapter(packaged));
    updater.logger = null;
    updater._testOnlyOptions = {platform: 'win32'};
    const requests = [];
    updater.httpExecutor = {request: async options => {
      const url = new URL(options.path, options.protocol + '//' + options.hostname);
      const location = url.origin + url.pathname; // generic feeds may add a cache-busting query
      requests.push(location);
      assert.ok(expectedUrls.includes(location), 'unexpected updater request: ' + location);
      if (location === base + '.atom') return atom;
      if (location === release + 'preview.yml') throw new HttpError(404);
      return manifest;
    }};
    let available;
    updater.on('update-available', info => { available = info; });
    const t = testService(resourcesPath, {app: packaged, env, updater});
    const state = await t.svc.check();
    assert.strictEqual(state.status, expectedStatus, state.error || state.reason);
    assert.deepStrictEqual(requests, expectedUrls);
    if (expectedStatus === 'available') {
      assert.strictEqual(state.version, '0.1.1-preview.4');
      assert.deepStrictEqual(available.files, [{url: installer, sha512, size: 246002172}]);
      assert.strictEqual(updater.autoDownload, false);
      assert.strictEqual(updater.allowDowngrade, false);
    }
  }
  await check({}, [base + '.atom', release + 'preview.yml', release + 'latest.yml']);
  await check({VARIANT1_UPDATE_URL: 'https://override.test/updates'}, ['https://override.test/updates/latest.yml']);
  fs.writeFileSync(configPath, 'provider: generic\nurl: https://from-yaml.test/feed/\n');
  await check({}, ['https://from-yaml.test/feed/latest.yml']);
  fs.writeFileSync(configPath, 'provider: [\n');
  await check({}, [], 'error');
  fs.unlinkSync(configPath);
  await check({VARIANT1_UPDATE_URL: 'https://override.test/standalone'}, ['https://override.test/standalone/latest.yml']);
  const missing = testService(resourcesPath);
  missing.svc.start();
  assert.strictEqual((await missing.svc.check()).reason, 'unconfigured');
  assert.deepStrictEqual(missing.updater.calls, []);
  assert.strictEqual(missing.timers.length, 0);
  fs.writeFileSync(configPath, githubConfig);
}

async function run(resourcesPath) {
  const service = overrides => testService(resourcesPath, overrides);
  await checkPackagedFeed(resourcesPath);
  for (const url of ['http://updates.test/feed', 'https://', 'https://example.com/feed']) {
    const invalid = service({env: {VARIANT1_UPDATE_URL: url}});
    invalid.svc.start();
    assert.strictEqual((await invalid.svc.check()).reason, 'unconfigured');
    assert.deepStrictEqual(invalid.updater.calls, []);
    assert.strictEqual(invalid.timers.length, 0);
  }

  // Development runs never touch the network.
  let t = service({app: app(false), env: {VARIANT1_UPDATE_URL: 'https://override.test/updates'}});
  t.svc.start();
  assert.strictEqual((await t.svc.check()).status, 'unavailable');
  assert.strictEqual(t.svc.getState().reason, 'dev_mode');
  assert.deepStrictEqual(t.updater.calls, []);
  assert.strictEqual(t.timers.length, 0);

  // Start checks once and schedules a check every 24 hours; nothing downloads.
  t = service();
  t.svc.start();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepStrictEqual(t.updater.calls, [['check']], 'packaged provider reads app-update.yml itself');
  assert.strictEqual(t.updater.autoDownload, false);
  assert.strictEqual(t.updater.autoInstallOnAppQuit, false);
  assert.deepStrictEqual(t.timers.map(timer => timer.ms), [CHECK_INTERVAL_MS]);
  let state = t.svc.getState();
  assert.strictEqual(state.status, 'available');
  assert.strictEqual(state.version, '0.1.1-preview.4');
  assert.strictEqual(state.releaseUrl, 'https://github.com/Nocturn3529/VARIANT-1/releases/tag/v0.1.1-preview.4');
  assert.ok(t.states.some(s => s.status === 'checking'), 'the first check is shown as checking');

  let finishCheck;
  const offer = t.updater.next;
  t.updater.next = new Promise(resolve => { finishCheck = resolve; });
  const checking = t.svc.check();
  assert.equal(t.svc.getState().status, 'checking');
  assert.deepEqual(await t.svc.download(), {ok:false, reason:'not_available'});
  finishCheck(offer);
  await checking;
  t.updater.next = offer;

  assert.deepStrictEqual(await t.svc.install(), {ok: false, reason: 'not_downloaded'});

  // A download can be cancelled back to "available".
  let pending = t.svc.download();
  assert.strictEqual(t.svc.getState().status, 'downloading');
  t.updater.emit('download-progress', {percent: 40, transferred: 40, total: 100});
  assert.strictEqual(t.svc.getState().percent, 40);
  assert.deepStrictEqual(t.svc.cancel(), {ok: true});
  assert.deepStrictEqual(await pending, {ok: false, reason: 'cancelled'});
  assert.strictEqual(t.svc.getState().status, 'available');

  // The user downloads, then installs: the backend stops before the installer runs.
  pending = t.svc.download();
  t.updater.finishDownload();
  assert.deepStrictEqual(await pending, {ok: true});
  assert.strictEqual(t.svc.getState().status, 'downloaded');
  const checks = t.updater.calls.filter(call => call[0] === 'check').length;
  await t.timers[0].fn();
  assert.strictEqual(t.updater.calls.filter(call => call[0] === 'check').length, checks,
    'a downloaded update is not re-checked away');
  t.updater.calls.length = 0;
  let installing = t.svc.install();
  await tick();
  assert.deepStrictEqual(t.updater.calls, [['install', true, true]], 'the update installs silently over the existing install and relaunches');
  assert.deepStrictEqual(t.order, [['prepare']], 'the app waits for a launch error before quitting');
  t.graces[0].fn();
  assert.deepStrictEqual(await installing, {ok: true});
  assert.deepStrictEqual(t.order, [['prepare'], ['quit']]);

  // R5: a failed preparation, or a backend still alive, aborts before the installer runs.
  const downloaded = async (options = {}) => {
    const d = service(options);
    await d.svc.check();
    const result = d.svc.download();
    d.updater.finishDownload();
    await result;
    d.updater.calls.length = 0;
    return d;
  };
  // The pinned Linux installer synchronously replaces the image. Its install-only
  // invocation must exit without starting Electron while the old app owns the lock.
  if (process.platform === 'linux') {
    const {AppImageUpdater} = require('electron-updater');
    for (const oldName of ['VARIANT-1-0.1.0.AppImage', 'MyWorkspace.AppImage']) {
      const oldImage = path.join(resourcesPath, oldName);
      const cacheDir = fs.mkdtempSync(path.join(resourcesPath, 'download-'));
      const cachedImage = path.join(cacheDir, 'VARIANT-1-0.1.1.AppImage');
      const nextImage = oldName === 'MyWorkspace.AppImage' ? oldImage : path.join(resourcesPath, path.basename(cachedImage));
      fs.writeFileSync(oldImage, 'old');
      fs.writeFileSync(cachedImage, '#!/bin/sh\ntest "$APPIMAGE_EXIT_AFTER_INSTALL" = true\n', {mode: 0o755});
      const order = [];
      const fixture = await downloaded({
        platform: 'linux', env: {APPIMAGE: oldImage},
        app: {...app(true, order), relaunch: options => order.push(['relaunch', options.execPath])},
      });
      fixture.updater.installerPath = cachedImage;
      fixture.updater.install = (isSilent, isForceRunAfter) =>
        AppImageUpdater.prototype.doInstall.call(fixture.updater, {isSilent, isForceRunAfter});
      fixture.updater.spawnLog = () => { throw new Error('Image launched before releasing the instance lock'); };
      const previous = process.env.APPIMAGE;
      try {
        process.env.APPIMAGE = oldImage;
        assert.deepStrictEqual(await fixture.svc.install(), {ok: true});
      } finally {
        if (previous === undefined) delete process.env.APPIMAGE;
        else process.env.APPIMAGE = previous;
      }
      assert.deepStrictEqual(order, [['relaunch', nextImage], ['quit']]);
      assert.ok(fs.existsSync(nextImage));
    }
  }
  t = await downloaded({prepareInstall: async () => false});
  assert.deepStrictEqual(await t.svc.install(), {ok: false, reason: 'cancelled'});
  assert.deepStrictEqual(t.updater.calls, []);
  assert.deepStrictEqual(t.order, [], 'keeping an editor open leaves the running app and backend alone');
  t = await downloaded({prepareInstall: async () => { throw new Error('the backend is still running (process 4242)'); }});
  let result = await t.svc.install();
  assert.deepStrictEqual(result, {ok: false, reason: 'prepare_failed',
    error: "VARIANT-1 couldn't get ready to install: the backend is still running (process 4242)"});
  assert.deepStrictEqual(t.updater.calls, [], 'no installer runs while the backend may be alive');
  assert.deepStrictEqual(t.order, [['resume']], 'the backend comes back and the app stays open');
  assert.strictEqual(t.svc.getState().status, 'downloaded', 'the downloaded update is kept for a retry');
  assert.match(t.svc.getState().error, /backend is still running/);

  // R6: installer failures, synchronous or reported later, keep the update and allow a retry.
  for (const [behaviour, message] of [['throw', 'spawn failed'], ['false', 'No update filepath provided'], ['async', 'spawn EACCES']]) {
    t = await downloaded();
    t.updater.installBehaviour = behaviour;
    installing = t.svc.install();
    if (behaviour === 'async') { await tick(); await tick(); }
    result = await installing;
    assert.deepStrictEqual(result, {ok: false, reason: 'install_failed', error: `The installer didn't start: ${message}`}, behaviour);
    assert.strictEqual(t.svc.getState().status, 'downloaded', `${behaviour}: not stuck at installing`);
    assert.ok(!t.order.some(step => step[0] === 'quit'), `${behaviour}: the app does not quit`);
    assert.deepStrictEqual(t.order.at(-1), ['resume'], `${behaviour}: the backend is restarted`);
    assert.strictEqual(t.updater.quitAndInstallCalled, false, `${behaviour}: electron-updater accepts another install`);
    assert.strictEqual(t.updater.listenerCount('error'), 0, `${behaviour}: no error listener is left behind`);
  }
  // The retry after the asynchronous failure installs and quits.
  t.updater.installBehaviour = 'ok';
  installing = t.svc.install();
  await tick();
  t.graces.at(-1).fn();
  assert.deepStrictEqual(await installing, {ok: true});
  assert.deepStrictEqual(t.order.at(-1), ['quit']);
  assert.strictEqual(t.svc.getState().error, '', 'a new attempt clears the old failure');

  // Up to date and failed checks.
  t = service();
  t.updater.next = {isUpdateAvailable: false, updateInfo: {version: '0.1.1-preview.3'}};
  state = await t.svc.check();
  assert.strictEqual(state.status, 'up-to-date');
  t.updater.next = new Error('net::ERR_INTERNET_DISCONNECTED\nstack here');
  state = await t.svc.check();
  assert.strictEqual(state.status, 'error');
  assert.strictEqual(state.error, 'net::ERR_INTERNET_DISCONNECTED');

  // macOS previews are unsigned: the update is offered as its release page.
  t = service({platform: 'darwin'});
  await t.svc.check();
  assert.strictEqual(t.svc.getState().installMode, 'release-page');
  assert.deepStrictEqual(await t.svc.download(), {ok: false, reason: 'not_available'});
  await t.svc.openRelease();
  assert.deepStrictEqual(t.order, [['open', 'https://github.com/Nocturn3529/VARIANT-1/releases/tag/v0.1.1-preview.4']]);

  // Install modes per platform.
  const files = (writable, packageType, sudo) => ({
    constants: require('fs').constants,
    accessSync(file, mode) {
      if (mode === require('fs').constants.X_OK && sudo && file.endsWith(sudo)) return;
      if (mode === require('fs').constants.W_OK && writable) return;
      throw new Error('denied');
    },
    readFileSync() { if (packageType) return packageType; throw new Error('missing'); },
  });
  const mode = (platform, env, fileSystem) => installModeFor({platform, env, resourcesPath: '/opt/VARIANT-1/resources', fileSystem});
  assert.strictEqual(mode('win32', {}, files(false)), 'in-app');
  assert.strictEqual(mode('darwin', {}, files(true)), 'release-page');
  assert.strictEqual(mode('linux', {APPIMAGE: '/home/u/VARIANT-1.AppImage'}, files(true)), 'in-app');
  assert.strictEqual(mode('linux', {APPIMAGE: '/opt/VARIANT-1.AppImage'}, files(false)), 'release-page');
  assert.strictEqual(mode('linux', {PATH: '/usr/bin'}, files(false, 'deb', 'pkexec')), 'in-app');
  assert.strictEqual(mode('linux', {PATH: '/usr/bin'}, files(false, 'deb', '')), 'release-page');
  assert.strictEqual(mode('linux', {PATH: '/usr/bin'}, files(false, '', 'pkexec')), 'release-page');

  console.log('electron updates: packaged YAML provider, Windows preview-to-latest metadata fallback, HTTPS override, unavailable feeds, scheduled checks and user-driven install lifecycle passed');
}

async function main() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'variant1-update-test-'));
  const resourcesPath = path.join(root, 'resources');
  // Plain Node has no Electron resourcesPath. Exercise the real ElectronAppAdapter.
  const previous = process.resourcesPath;
  try {
    process.resourcesPath = resourcesPath;
    const asar = path.join(resourcesPath, 'app.asar');
    fs.mkdirSync(asar, {recursive: true});
    fs.writeFileSync(path.join(asar, 'package.json'), JSON.stringify({name: 'variant-1', version: '0.1.1-preview.3'}));
    fs.writeFileSync(path.join(resourcesPath, 'app-update.yml'), githubConfig);
    await run(resourcesPath);
  } finally {
    if (previous === undefined) delete process.resourcesPath;
    else process.resourcesPath = previous;
    fs.rmSync(root, {recursive: true, force: true});
  }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
