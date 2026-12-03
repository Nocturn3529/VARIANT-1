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
const {browserMarker} = require('./native-screenshot-pixels');

function checkPdfProof() {
  const viewport = {width:40, height:12};
  const pink = [224,16,224,255], green = [32,208,32,255];
  for (const scale of [1, 2]) {
    const width = viewport.width * scale, height = viewport.height * scale;
    const bitmap = Buffer.alloc(4 * width * height, 255);
    const visible = () => firstPageVisible(bitmap, width, height, viewport);
    const stripe = (left, right, rgba) => {
      const color = Buffer.from(rgba);
      for (let y = 0; y < height; y++) {
        bitmap.fill(color, 4 * (y * width + left * scale), 4 * (y * width + right * scale));
      }
    };
    assert.equal(visible(), false);
    stripe(2, 16, pink);
    assert.equal(visible(), false);
    stripe(16, 30, green);
    assert.equal(visible(), true);
    stripe(2, 16, green);
    stripe(16, 30, pink);
    assert.equal(visible(), false);
    bitmap.fill(255);
    stripe(2, 9, pink);
    stripe(9, 16, green);
    assert.equal(visible(), false);
  }
  requireSuccessfulExit({status:0});
  for (const result of [{status:1}, {status:null,signal:'SIGTERM'}, {error:new Error('timed out')}]) {
    assert.throws(() => requireSuccessfulExit(result));
  }
}

function checkBrowserMarker() {
  const viewport = {width:800, height:480};
  const white = [255,255,255], green = [0,255,0];
  for (const scale of [1, 1.25, 2]) {
    const width = viewport.width * scale, height = viewport.height * scale;
    const pixels = Buffer.alloc(4 * width * height, Buffer.from([17,17,17,255]));
    const matches = rgb => browserMarker(pixels, width, height, viewport, rgb).matches;
    function paintMarker(rgb) {
      const color = Buffer.from([...rgb, 255]);
      for (let y = Math.ceil(350 * scale); y < 390 * scale; y++) {
        pixels.fill(color, 4 * (y * width + 680 * scale), 4 * (y * width + 720 * scale));
      }
    }
    paintMarker(white);
    assert.ok(matches(white));
    assert.equal(matches(green), false);
    paintMarker(green);
    assert.ok(matches(green));
    pixels.fill(Buffer.from([...green, 255]));
    assert.equal(matches(green), false);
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
    checkBrowserMarker();
    await checkBrowser(temp);
    console.log('Native smoke contracts passed for profile ownership, exact targets, reload settlement, PDF output, exit status and unique evidence.');
  } finally {
    assert.equal(path.dirname(temp), path.resolve(os.tmpdir()));
    assert.ok(path.basename(temp).startsWith('variant1-smoke-contracts-'));
    fs.rmSync(temp,{recursive:true,force:true});
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
