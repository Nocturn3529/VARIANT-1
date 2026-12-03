'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {once} = require('node:events');
const {randomUUID} = require('node:crypto');
const {WebSocketServer} = require('ws');
const {connectSmokeBrowser} = require('./native-smoke-cdp');
const nativeTestArtifacts = require('./native-test-artifacts');
const {firstPageVisible, requireSuccessfulExit} = require('./test-pdf-preview-electron');

function checkPdfProof() {
  const width = 40, height = 12, bitmap = Buffer.alloc(4 * width * height, 255);
  assert.equal(firstPageVisible(bitmap, width, height), false);
  function paint(left, right, rgb) {
    for (let y = 0; y < height; y++) for (let x = left; x < right; x++) {
      const i = 4 * (y * width + x);
      bitmap[i] = rgb[0]; bitmap[i + 1] = rgb[1]; bitmap[i + 2] = rgb[2];
    }
  }
  paint(2, 16, [224,16,224]);
  assert.equal(firstPageVisible(bitmap, width, height), false);
  paint(16, 30, [32,208,32]);
  assert.equal(firstPageVisible(bitmap, width, height), true);
  requireSuccessfulExit({status:0});
  for (const result of [{status:1}, {status:null,signal:'SIGTERM'}, {error:new Error('timed out')}]) {
    assert.throws(() => requireSuccessfulExit(result));
  }
}

async function checkBrowser(profile) {
  const deck = 'variant1://app/frontend/main-deck/index.html?view=chat';
  const target = {type:'page', targetId:'own', url:deck};
  const foreign = {type:'page', targetId:'foreign', url:'https://example.invalid/frontend/main-deck/index.html?view=chat'};
  const detached = {type:'page', targetId:'detached', url:'variant1://app/frontend/main-deck/index.html?detached_chat=fixture'};
  const server = new WebSocketServer({port:0, host:'127.0.0.1'});
  await once(server, 'listening');
  const endpoint = '/devtools/browser/' + randomUUID();
  const portFile = path.join(profile, 'DevToolsActivePort');
  const child = {pid:123, exitCode:null, signalCode:null};
  const attached = [];
  let browser, socket, reload = 'load', disclose = target;
  server.on('connection', (peer, req) => {
    assert.equal(req.url, endpoint);
    socket = peer;
    peer.on('message', data => {
      const {id, method, params, sessionId} = JSON.parse(data);
      let result = {};
      if (method === 'Target.getTargets') result = {targetInfos:[foreign, detached, target]};
      else if (method === 'Target.attachToTarget') {
        attached.push(params.targetId);
        result = {sessionId:'fixture-session'};
      } else if (method === 'Target.getTargetInfo') result = {targetInfo:disclose};
      else if (method === 'Page.reload' && reload === 'load') {
        peer.send(JSON.stringify({method:'Page.loadEventFired',sessionId}));
      }
      peer.send(JSON.stringify({id, result, sessionId}));
      if (method === 'Page.reload' && reload === 'disconnect') peer.close();
    });
  });
  try {
    fs.writeFileSync(portFile, server.address().port + '\n/ws/foreign\n');
    await assert.rejects(connectSmokeBrowser(profile, child, 20), /did not publish/);
    assert.equal(socket, undefined);
    fs.writeFileSync(portFile, server.address().port + '\n' + endpoint + '\n');
    await assert.rejects(connectSmokeBrowser(profile, {...child,signalCode:'SIGTERM'}), /Electron exited/);
    browser = await connectSmokeBrowser(profile, child, 1500);
    disclose = detached;
    await assert.rejects(browser.page(deck), /changed before attachment/);
    disclose = target;
    const page = await browser.page(deck);
    assert.deepEqual(attached, ['own','own']);
    await page.reload(1000);
    reload = 'missing';
    await assert.rejects(page.reload(30), /reload timed out/);
    assert.equal(page.listenerCount('Page.loadEventFired'), 0);
    reload = 'disconnect';
    await assert.rejects(page.reload(1000), /target closed/);
  } finally {
    browser?.close();
    socket?.terminate();
    await new Promise(resolve => server.close(resolve));
  }
}

(async () => {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(),'variant1-smoke-contracts-'));
  try {
    assert.notEqual(nativeTestArtifacts('same', temp), nativeTestArtifacts('same', temp));
    checkPdfProof();
    await checkBrowser(temp);
    console.log('Native smoke contracts passed for profile ownership, exact targets, reload settlement, PDF output, exit status and unique evidence.');
  } finally {
    assert.equal(path.dirname(temp), path.resolve(os.tmpdir()));
    assert.ok(path.basename(temp).startsWith('variant1-smoke-contracts-'));
    fs.rmSync(temp,{recursive:true,force:true});
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
