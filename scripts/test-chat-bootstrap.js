'use strict';

// Exercise the actual renderer subscriptions. A store-only test misses socket close listeners in main.tsx.
const assert = require('node:assert/strict');
const path = require('node:path');
const Module = require('node:module');
const {buildSync} = require('esbuild');
const {JSDOM} = require('jsdom');

const dom = new JSDOM('<!doctype html><html><body><div id="variant1-react-root"></div></body></html>', {
  url: 'https://variant1.test/', pretendToBeVisual: true,
});
for (const name of ['window', 'document', 'location', 'localStorage', 'HTMLElement', 'HTMLInputElement',
  'HTMLTextAreaElement', 'HTMLSelectElement', 'Event', 'MouseEvent', 'KeyboardEvent', 'CustomEvent',
  'Node', 'MutationObserver', 'DOMException', 'getComputedStyle']) global[name] = dom.window[name];
Object.defineProperty(global, 'navigator', {value: window.navigator, configurable: true});
global.requestAnimationFrame = callback => setTimeout(callback, 0);
global.cancelAnimationFrame = clearTimeout;
global.ResizeObserver = window.ResizeObserver = class {observe() {} disconnect() {}};
window.HTMLCanvasElement.prototype.getContext = () => null;
window.focus = () => {};
require.extensions['.css'] = () => {};

const client = require('react-dom/client');
const createRoot = client.createRoot;
let reactRoot;
client.createRoot = (...args) => {
  reactRoot = createRoot(...args);
  return reactRoot;
};

let socket, backendStatus;
window.variant1Deck = {
  getBackendInfo: async () => ({port: 8123, token: 'mock'}),
  onBackendStatus: listener => {backendStatus = listener;},
};
global.WebSocket = class MockSocket {
  readyState = 0;
  sent = [];
  handlers = {};
  constructor() { socket = this; }
  send(data) { this.sent.push(JSON.parse(data)); }
  addEventListener(name, callback) { this.handlers[name] = callback; }
  receive(data) { this.handlers.message({data: JSON.stringify(data)}); }
  open() { this.readyState = 1; this.handlers.open({}); }
  close() { this.readyState = 3; this.handlers.close({code: 1006, wasClean: false}); }
};

const filename = path.join(__dirname, '.generated-chat-bootstrap.cjs');
const entry = new Module(filename, module);
entry.filename = filename;
entry.paths = Module._nodeModulePaths(__dirname);
entry._compile(buildSync({
  stdin: {contents: `
    import "./main";
    export {getChatState} from "./chat/stateCore";
    export {getTurnSnapshot, isSettledTurnEvent} from "./state/turnStore";
    export {getDeckRuntime} from "./runtime/runtimeBridge";
  `, resolveDir: path.resolve(__dirname, '../frontend/main-deck/src'), loader: 'tsx'},
  bundle: true, platform: 'node', format: 'cjs', packages: 'external', jsx: 'automatic', write: false,
  define: {__VARIANT1_FIXTURES__: 'false'}, loader: {'.css': 'empty', '.woff2': 'empty'}, logLevel: 'silent',
}).outputFiles[0].text, filename);
const {getChatState, getTurnSnapshot, isSettledTurnEvent, getDeckRuntime} = entry.exports;

const route = n => ({session_id: 'A', source: 'chat', client_id: 'client', run_id: 'run-' + n, admission_id: 'admission-' + n});
async function openSocket(origin) {
  const previous = socket;
  if (previous) {
    previous.close();
    assert.equal(getTurnSnapshot().active, true, 'a disconnect is not a terminal receipt');
    backendStatus({status: 'ready'});
  }
  for (let i = 0; i < 100 && socket === previous; ++i) await new Promise(resolve => setTimeout(resolve, 5));
  assert.ok(socket && socket !== previous, 'a fresh connection should have been created');
  socket.open();
  socket.receive({type: 'hello', submission_origin: 'attach_' + origin.repeat(32)});
}

function hydrate(runtime, messages, run_snapshot) {
  const request = socket.sent.findLast(row => row.type === 'chat:session:switch');
  const navigation = request && {request_id: request.request_id, requested_id: 'A', effective_id: 'A', status: 'switched'};
  socket.receive({type: 'chat:session', session: {id: 'A', title: 'A', runtime, messages, run_snapshot}, navigation});
}

async function run() {
  await openSocket('a');
  hydrate({busy: false}, []);
  socket.receive({type: 'start', ...route(1)});
  socket.receive({type: 'token', ...route(1), token: 'Before'});
  assert.equal(getChatState().streamText, 'Before');
  const previous = socket;
  await openSocket('b');
  assert.equal(isSettledTurnEvent(route(1)), false);
  const busy = {busy: true, active_admission_id: 'admission-1', active_run_id: 'run-1', pause_state: 'running', pause_revision: 0};
  hydrate(busy, [], {...route(1), text: 'Before', revision: 1});
  previous.receive({type: 'done', ...route(1), text: 'Old socket'});
  socket.receive({type: 'token', ...route(1), token: ' after'});
  assert.equal(getChatState().streamText, 'Before after');
  socket.receive({type: 'done', ...route(1), text: 'Before after', status: 'ok'});
  assert.equal(isSettledTurnEvent(route(1)), true);
  assert.equal(getChatState().messages.at(-1)?.text, 'Before after');
  socket.receive({type: 'chat:runtime', id: 'A', runtime: busy});
  assert.equal(getTurnSnapshot().active, false, 'a delayed busy snapshot cannot revive a settled admission');

  socket.receive({type: 'start', ...route(2)});
  socket.receive({type: 'token', ...route(2), token: 'Next'});
  socket.receive({type: 'token', ...route(1), token: 'Late'});
  socket.receive({type: 'done', ...route(1), text: 'Duplicate'});
  assert.equal(getChatState().streamText, 'Next');
  await openSocket('c');
  const lookup = socket.sent.find(row => row.type === 'chat:execution:get' && row.run_id === 'run-2');
  assert.equal(lookup?.admission_id, 'admission-2');
  socket.receive({type: 'chat:execution', request_id: lookup.request_id, session_id: 'A',
    observed_run_id: 'run-2', observed_admission_id: 'admission-2', busy: false,
    settlement: {chat_id: 'A', run_id: 'run-2', admission_id: 'admission-2',
      receipt: {run_id: 'run-2', settled: true, status: 'ok'}}});
  assert.equal(getTurnSnapshot().active, false);
  assert.equal(getTurnSnapshot().lastEndStatus, 'ok');
  hydrate({busy: false}, [{role: 'assistant', text: 'Finished while offline', run_id: 'run-2'}]);
  socket.receive({type: 'token', ...route(2), token: 'Late'});
  assert.equal(getChatState().messages.at(-1)?.text, 'Finished while offline');
  assert.equal(getChatState().streamText, '');
  console.log('Renderer bootstrap passed live reconnect, offline settlement and stale socket/admission checks');
}

run().catch(error => {console.error(error); process.exitCode = 1;}).finally(() => {
  reactRoot?.unmount();
  getDeckRuntime()?.stop();
  dom.window.close();
});
