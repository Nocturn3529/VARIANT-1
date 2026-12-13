'use strict';
// Exercise startup/tray behavior without creating native windows.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const vm = require('node:vm');
const {EventEmitter} = require('node:events');
const {createRequire} = require('node:module');
const root = path.resolve(__dirname, '..');
function load(name, electron, resourcesPath, platform = process.platform) {
  const file = path.join(root, name), local = createRequire(file), module = {exports: {}};
  vm.runInNewContext(fs.readFileSync(file, 'utf8'), {
    module, exports: module.exports, require: id => id === 'electron' ? electron : local(id),
    __dirname: root, process: {...process, argv: [], env: {}, resourcesPath, platform}, console, Buffer, URL, setTimeout, clearTimeout,
  }, {filename: file});
  return module.exports;
}
(async () => {
  for (const isPackaged of [false, true]) {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'variant1-boot-'));
    try {
      const dataDir = path.join(dir, 'writable');
      const platform = isPackaged ? 'win32' : 'darwin';
      const init = load('electron-app-boot.js', {}, dir, platform).createInitDataDir({
        appRoot: isPackaged ? dir : dataDir, app: {isPackaged, getPath: () => dataDir},
        setDataDir: value => assert.equal(value, dataDir), setLogDir() {}, setConfigPath() {},
        rebindSettingsStore() {}, beginSessionLog() {}, log: assert.fail,
      });
      init();
      const readme = path.join(dataDir, 'models', 'speech', 'README.txt');
      const speech = fs.readFileSync(readme, 'utf8');
      assert.match(speech, /Settings > Voice to refresh/);
      assert.equal(speech.includes('whisper-server.exe'), platform === 'win32');
      if (platform !== 'win32') assert.match(speech, /executable whisper-server/);
      fs.writeFileSync(readme, 'custom instructions');
      const config = path.join(dataDir, 'config');
      const retired = ['SOUL.md', 'soul.md', 'system_prompt.txt', 'models_catalog.json',
        'prompts/chat.txt', 'prompts/conversation.txt', 'prompts/task.txt'];
      fs.mkdirSync(path.join(config, 'prompts'), {recursive: true});
      for (const name of retired) {
        const file = path.join(config, name);
        // SOUL.md and soul.md may share one file on a case-insensitive volume.
        if (!fs.existsSync(file)) fs.writeFileSync(file, 'custom ' + name.toLowerCase());
      }
      for (let boot = 0; boot < 2; boot++) {
        init();
        assert.equal(fs.readFileSync(readme, 'utf8'), 'custom instructions');
        for (const name of retired) assert.equal(fs.readFileSync(path.join(config, name), 'utf8'), 'custom ' + name.toLowerCase());
      }
    } finally {
      fs.rmSync(dir, {recursive: true, force: true});
    }
  }
  for (const startHidden of [false, true, 'false', null]) {
    let reads = 0;
    const app = new EventEmitter(), calls = [];
    Object.assign(app, {requestSingleInstanceLock: () => true, whenReady: async () => {}, quit() {}, isPackaged: false});
    const boot = load('electron-app-boot.js', {globalShortcut: {register: () => true, unregisterAll() {}}});
    boot.registerAppLifecycle({app, protocol: {registerFileProtocol() {}}, appRoot: root,
      initDataDir() {}, setPortFile() {}, configurePermissionHandlers() {},
      readSettings: () => { reads++; return startHidden === null ? null : {general: {startHidden}}; }, openDeckWindow: () => {calls.push('deck');},
      installTray: () => calls.push('tray'), startBackend: () => calls.push('backend'), stopBackend() {},
      getAutoUpdater: () => null, getDeckWindow: () => null, setQuitting() {}, log() {},
      getUserDataBackendJsonPath: () => 'fixture.json'});
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(reads, 1);
    assert.deepEqual(calls, startHidden === true ? ['tray', 'backend'] : ['deck', 'tray', 'backend']);
    app.emit('activate');
    assert.equal(calls.at(-1), 'deck', 'activate opens the workbench, never an avatar');
  }
  let menu, release;
  const app = new EventEmitter(), quitting = [];
  const signals = Object.assign(new EventEmitter(), {platform:'darwin'});
  Object.assign(app, {requestSingleInstanceLock: () => true, whenReady: async () => {}, quit() {
    let prevented = false;
    app.emit('before-quit', {preventDefault() { prevented = true; }});
    if (!prevented) app.emit('will-quit');
  }});
  app.once('will-quit', () => quitting.push('exit'));
  load('electron-app-boot.js', {globalShortcut: {register: () => true, unregisterAll() {}}})
    .registerAppLifecycle({app, signalSource:signals, protocol:{registerFileProtocol() {}}, appRoot:root,
      initDataDir() {}, setPortFile() {}, configurePermissionHandlers() {}, getUserDataBackendJsonPath: () => 'fixture.json',
      readSettings: () => ({general:{startHidden:true}}), openDeckWindow: () => quitting.push('opened'),
      installTray() {}, startBackend() {}, getDeckWindow: () => null, log() {},
      setQuitting: active => quitting.push(active),
      stopBackend: () => new Promise(resolve => { quitting.push('stop'); release = resolve; }),
    });
  await new Promise(resolve => setImmediate(resolve));
  class Tray {setToolTip() {} setContextMenu(value) {menu = value;} on() {}}
  load('electron-tray.js', {Tray, Menu: {buildFromTemplate: rows => rows},
    nativeImage: {createFromPath: () => ({isEmpty: () => true}), createEmpty: () => ({})},
  }).createTray({appRoot: root, openDeckWindow() {}, openMonitor() {}, quitApp: () => app.quit()});
  app.emit('window-all-closed');
  assert.deepEqual(quitting, [], 'closing a window keeps the tray app running');
  menu.find(row => row.label === 'Quit VARIANT-1').click();
  signals.emit('SIGTERM');
  app.emit('activate');
  app.emit('second-instance');
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(quitting, [true, 'stop'], 'one shutdown and no new windows during teardown');
  release();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(quitting, [true, 'stop', 'exit']);
  assert.deepEqual(signals.eventNames(), []);
  assert.ok(menu.some(row => row.label === 'Open Main Deck'));
  assert.ok(!menu.some(row => /overlay|avatar|cat/i.test(row.label || '')));
  const handlers = {}, preview = {setPermissionRequestHandler() {}, setPermissionCheckHandler() {}};
  const deck = {}, chat = {}, foreign = {};
  const security = load('electron-app-boot.js', {BrowserWindow: {fromWebContents: contents => contents.owner},
    session: {defaultSession: {setPermissionRequestHandler: fn => {handlers.request = fn;},
      setPermissionCheckHandler: fn => {handlers.check = fn;}}, fromPartition: () => preview},
  }).createWindowSecurity({getDeckWindow: () => deck, getMonitorWindow: () => null,
    getChatWindows: () => [chat], log() {}});
  security.configurePermissionHandlers();
  const url = 'variant1://app/frontend/main-deck/index.html';
  for (const owner of [deck, chat, foreign]) {
    const contents = {owner, getURL: () => url};
    const details = {requestingUrl: url, mediaTypes: ['audio']};
    let accepted;
    handlers.request(contents, 'media', value => {accepted = value;}, details);
    assert.equal(accepted, owner !== foreign, 'microphone request must work without a retired avatar getter');
    assert.equal(handlers.check(contents, 'media', url, details), owner !== foreign);
    assert.equal(handlers.check(contents, 'media', url, {...details, mediaTypes: ['video']}), false);
  }
  const pkg = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8'));
  for (const name of ['react', 'react-dom', 'p5', '@xterm/xterm']) {
    assert.ok(pkg.devDependencies[name], `${name} must remain available to esbuild`);
    assert.equal(pkg.dependencies[name], undefined, `${name} must not be copied a second time into app.asar`);
  }
  for (const file of ['electron-overlay.js', 'preload.js', 'frontend/renderer.js', 'frontend/index.html', 'config/animations.json']) {
    assert.ok(!fs.existsSync(path.join(root, file)), `retired overlay file remains: ${file}`);
  }
  console.log('Overlay removal: workbench/tray startup, hidden launch, activation and package dependencies passed');
})().catch(error => {console.error(error); process.exitCode = 1;});
