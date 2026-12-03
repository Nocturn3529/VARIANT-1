'use strict';

const assert = require('node:assert/strict');
const {webContents} = require('electron');
const {inspectSrgbPng} = require('./native-screenshot-pixels');

const edgeMarkers = [
  'top:0;right:0;bottom:0;width:8px;background:red',
  'left:0;right:0;bottom:0;height:8px;background:cyan',
  'right:0;bottom:0;width:8px;height:8px;background:magenta',
  'top:50%;left:50%;width:8px;height:8px;transform:translate(-50%,-50%);background:yellow',
].map(style => '<div data-capture-edge style="position:fixed;' + style + '"></div>').join('');

function sampleEdges(pixels, width, height) {
  function at(x, y) {
    const offset = (y * width + x) * 4;
    return Array.from(pixels.subarray(offset, offset + 4));
  }
  const midX = Math.floor(width / 2), midY = Math.floor(height / 2);
  return {
    right: at(width - 1, midY), bottom: at(midX, height - 1), corner: at(width - 1, height - 1),
    insideRight: at(width - 16, midY), insideBottom: at(midX, height - 16), center: at(midX, midY),
  };
}

async function checkFractionalCapture({command, evaluate, views, deck, base, readable}) {
  const foreground = 'native-a', background = 'fractional-edges';
  async function send(tabId, action, fields = {}) {
    const request = {action, tab_id:tabId, ...fields};
    const deadline = Date.now() + 2000;
    let result = await command(request);
    while (tabId === background && action === 'screenshot' && result.code === 'VIEWPORT_NOT_APPLIED' && Date.now() < deadline) {
      await new Promise(resolve => setTimeout(resolve, 25));
      result = await command(request);
    }
    assert.equal(result.ok, true, action + ' ' + tabId + ': ' + (result.error || ''));
    return result;
  }
  async function inspect(tabId, url, {marker, expectedCss, scale = 1.25}) {
    const hidden = tabId === background;
    const shot = await send(tabId, 'screenshot');
    assert.equal(shot.state.url, url);
    assert.equal(shot.viewport.mode, hidden ? 'fixed' : 'auto');
    assert.equal(Boolean(shot.viewport.background), hidden);
    assert.equal(shot.diagnostics.end.visibility, hidden ? 'hidden' : 'visible');
    if (marker) await readable(shot, marker);

    const guest = webContents.getAllWebContents().find(contents => contents.getURL() === url);
    assert.equal(views.getGuest(guest?.id)?.tabId, tabId);
    const css = [shot.viewport.width, shot.viewport.height], raster = [shot.image_width, shot.image_height];
    const png = Buffer.from(shot.image, 'base64');
    assert.deepEqual(raster, [png.readUInt32BE(16), png.readUInt32BE(20)]);
    const release = views.lendCaptureSurface(guest.id);
    assert.equal(typeof release, 'function');
    try {
      assert.deepEqual(await guest.executeJavaScript('[innerWidth, innerHeight, devicePixelRatio]'), [...css, scale]);
      const full = (await guest.capturePage(undefined, {stayHidden:true})).toPNG();
      assert.deepEqual(raster, [full.readUInt32BE(16), full.readUInt32BE(20)], 'the capture must cover the entire native guest');
    } finally {
      release();
    }
    assert.equal(shot.viewport.device_scale_factor, scale);
    if (expectedCss) assert.deepEqual(css, expectedCss);
    for (const [i, extent] of css.entries()) {
      const scaled = extent * scale;
      assert.ok(raster[i] === Math.floor(scaled) || raster[i] === Math.ceil(scaled), 'native raster must match the CSS extent');
    }
    const edges = await inspectSrgbPng(deck, png, sampleEdges);
    const wanted = {right:[255,0,0], bottom:[0,255,255], corner:[255,0,255], center:[255,255,0],
      insideRight:[17,17,17], insideBottom:[17,17,17]};
    for (const [edge, rgb] of Object.entries(wanted)) {
      const pixel = edges[edge];
      assert.ok(pixel[3] === 255 && rgb.every((channel, i) => Math.abs(channel - pixel[i]) < 16), edge + ': ' + pixel);
    }
    assert.equal(await evaluate('window.e01.active("native-a")'), 'preview:native-a');
    console.log('Complete', shot.diagnostics.end.visibility, 'capture', css.join('x'), 'CSS at', scale + 'x produced', raster.join('x'), 'pixels', edges);
    return css;
  }

  const url = base + '/fractional-edges';
  await send(background, 'new_page', {url});
  const paintEdges = "document.body.insertAdjacentHTML('beforeend', " + JSON.stringify(edgeMarkers) + "); true";
  await send(background, 'evaluate', {expression:paintEdges});
  await send(background, 'set_viewport', {width:1024, height:640});
  await inspect(background, url, {marker:[255,255,255], expectedCss:[1024,640]});
  await send(background, 'set_viewport', {width:802, height:666});
  await send(background, 'evaluate', {expression:'document.querySelector("[style*=fixed]").style.background="lime"'});
  await inspect(background, url, {marker:[0,255,0], expectedCss:[802,666]});
  await send(background, 'close_page');

  await send(foreground, 'evaluate', {expression:paintEdges});
  const host = 'document.querySelector(\'[data-retained-browser="native-a"]\')';
  const foregroundUrl = base + '/one';
  async function setPageZoom(factor) {
    const request = {action:'call', tabId:foreground, method:'setZoomFactor', args:[factor]};
    const result = await evaluate('window.variant1Deck.workbenchBrowser(' + JSON.stringify(request) + ')');
    assert.equal(result.ok, true, result.error);
    const painted = await send(foreground, 'evaluate', {
      expression:'new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(devicePixelRatio))))',
    });
    assert.ok(Math.abs(painted.value - 1.25 * factor) < 0.0001, 'the guest must paint at the requested page zoom');
  }
  let halfPixel = false;
  try {
    const previousZoom = webContents.getAllWebContents().find(contents => contents.getURL() === foregroundUrl).getZoomFactor();
    try {
      await setPageZoom(1.25);
      await inspect(foreground, foregroundUrl, {scale:1.25 * 1.25});
    } finally {
      await setPageZoom(previousZoom);
    }
    for (const height of [665, 666]) {
      await evaluate(host + '.style.height="' + height + 'px";' + host + '.flushLayout()');
      const css = await inspect(foreground, foregroundUrl, {marker:[255,255,255]});
      halfPixel ||= (css[1] * 1.25) % 1 === 0.5;
    }
    assert.ok(halfPixel, 'the visible automatic viewport must exercise a half-pixel extent');
  } finally {
    await evaluate(host + '.style.removeProperty("height");' + host + '.flushLayout()');
    await send(foreground, 'evaluate', {expression:'document.querySelectorAll("[data-capture-edge]").forEach(node => node.remove()); true'});
  }
}

module.exports = {checkFractionalCapture};
