'use strict';
// Native lifecycle exercises use only event emitters and test IPC handlers.
const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const {EventEmitter} = require('node:events');
const fs = require('node:fs');
const {createRequire} = require('node:module');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const handlers = new Map();
class Window extends EventEmitter {
  constructor() {
    super();
    this.sent = [];
    this.dead = false;
    this.webContents = Object.assign(new EventEmitter(), {
      isLoading: () => false,
      send: (...args) => this.sent.push(args),
    });
  }
  show() {}
  focus() {}
  maximize() {}
  isFocused() { return false; }
  isMinimized() { return false; }
  setMenuBarVisibility() {}
  isDestroyed() { return this.dead; }
  destroy() { this.dead = true; this.emit('closed'); }
  async loadURL(url) {
    this.webContents.mainFrame = {url};
    if (url.endsWith('=broken')) throw new Error('Fixture load failed');
  }
}
const electron = {
  app: {commandLine: {hasSwitch: () => false}}, BrowserWindow: Window,
  ipcMain: {handle: (name, handler) => handlers.set(name, handler)},
};
function load(name) {
  const filename = path.join(root, name), local = createRequire(filename), module = {exports: {}};
  vm.runInNewContext(fs.readFileSync(filename, 'utf8'), {
    module, process, setTimeout, clearTimeout,
    require: id => id === 'electron' ? electron : local(id),
  }, {filename});
  return module.exports;
}
async function run() {
  const deps = {appRoot: root, hardenAppWindow() {}};
  const windows = load('electron-app-windows.js').createAppWindows(deps);
  const deck = windows.openDeckWindow('chat');
  const chats = load('electron-chat-windows.js').createChatWindows({
    ...deps, ...windows, isTrustedIpcSender: (event, win) => !!win && event.sender === win.webContents,
    getBackendStatus: () => ({status: 'failed', terminal: true}),
  });
  const from = win => ({sender: win.webContents, senderFrame: win.webContents.mainFrame});
  const open = handlers.get('chat-window:open');
  const settings = handlers.get('chat-window:openSettings');
  const status = handlers.get('chat-window:backendStatus');
  assert.equal((await open(from(deck), 'broken')).ok, false);
  assert.equal(chats.list().length, 0);
  assert.equal((await open(from(deck), 'one')).ok, true);
  const original = chats.list()[0];
  original.webContents.emit('render-process-gone');
  assert.equal(chats.list().length, 0, 'crashed renderers leave the inventory');
  assert.equal((await open(from(deck), 'one')).ok, true);
  const chat = chats.list()[0];
  assert.notEqual(chat, original);
  assert.equal(status(from(original)), null);
  assert.equal(status(from(chat)).terminal, true);
  const draft = handlers.get('chat-window:draft');
  await draft(from(chat), {draft: 'window input', composing: false});
  assert.equal((await draft(from(chat))).draft, 'window input');
  assert.equal(await draft(from(deck)), null);
  assert.equal(await draft({...from(chat), senderFrame: {}}), null);
  assert.equal(await draft(from(original)), null);
  assert.ok(!JSON.stringify(handlers.get('chat-window:list')(from(deck))).includes('window input'));
  assert.equal(settings({...from(chat), senderFrame: {}}, 'plugins').ok, false);
  assert.equal(settings(from(chat), 'invalid').ok, false);
  assert.equal(settings(from(deck), 'general').ok, true, 'the docked bridge can request settings');
  assert.deepEqual(deck.sent.at(-1), ['deck:navigate', 'settings:general']);
  assert.equal(settings(from(chat), 'local-models').ok, true);
  assert.deepEqual(deck.sent.at(-1), ['deck:navigate', 'settings:local-models']);
  deck.destroy();
  assert.equal(settings(from(chat), 'plugins').ok, true);
  const reopened = windows.getDeckWindow();
  assert.equal(new URL(reopened.webContents.mainFrame.url).searchParams.get('view'), 'settings:plugins');
  chat.destroy();
  reopened.destroy();
  execFileSync(process.execPath, [path.join(__dirname, 'test-frontend-maintainability.js'), '--deck-startup'], {stdio: 'inherit'});
}
run().catch(error => { console.error(error); process.exitCode = 1; });
