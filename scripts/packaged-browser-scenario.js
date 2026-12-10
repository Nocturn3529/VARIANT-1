'use strict';

const assert = require('node:assert/strict');
const {randomUUID} = require('node:crypto');
const {once} = require('node:events');
const fs = require('node:fs/promises');
const http = require('node:http');
const path = require('node:path');
const {setTimeout: delay} = require('node:timers/promises');
const {sendMessage} = require('./packaged-chat-scenario');

// Read install markers from the packaged app's own cache. Keep the original
// markers across the restart, even if a later preview needs a new revision.
async function installedBrowsers(dataDir) {
  const root = path.join(dataDir, 'runtimes', 'playwright');
  const markers = {};
  for (const entry of await fs.readdir(root, {withFileTypes: true})) {
    if (!entry.isDirectory() || !/^chromium(?:_headless_shell)?-\d+$/.test(entry.name)) continue;
    const marker = await fs.stat(path.join(root, entry.name, 'INSTALLATION_COMPLETE'));
    assert.ok(marker.isFile(), 'Expected a completed Playwright installation');
    markers[entry.name] = marker.mtimeMs;
  }
  assert.ok(Object.keys(markers).some(name => name.startsWith('chromium-')), 'Missing Chromium cache');
  assert.ok(Object.keys(markers).some(name => name.startsWith('chromium_headless_shell-')), 'Missing headless shell cache');
  return markers;
}

function createManagedBrowserScenario() {
  let active;
  let previousMarkers;

  function completionFor(body) {
    if (!active) return;
    const messages = body.messages || [];
    const index = messages.findLastIndex(message => message.role === 'user'
      && JSON.stringify(message.content).includes(active.prompt));
    if (index < 0) return;
    // Ignore unrelated completions (titles, summaries) that quote the prompt.
    if (!body.tools?.some(tool => tool.function?.name === 'ipython')) return;
    const result = messages.slice(index + 1).find(message => message.role === 'tool'
      && message.tool_call_id === active.id);
    if (result) {
      const text = JSON.stringify(result.content);
      active.observed = text.includes('managed:' + active.marker);
      if (!active.observed) active.error = 'Managed browser returned an unexpected tool result: ' + text.slice(-1200);
      return {role: 'assistant', content: active.receipt};
    }
    const code = 'page_check = browser.navigate(' + JSON.stringify(active.url)
      + ', kind="managed", headless=True)\nprint(page_check.browser_kind + ":" + page_check.text.strip())';
    return {role: 'assistant', content: null, tool_calls: [{
      id: active.id, type: 'function',
      function: {name: 'ipython', arguments: JSON.stringify({category: 'explore', code})},
    }]};
  }

  async function verify(client, dataDir) {
    if (previousMarkers) assert.deepEqual(await installedBrowsers(dataDir), previousMarkers,
      'The original managed browser cache must survive desktop shutdown');
    const id = randomUUID();
    const pagePath = '/page/' + id;
    const marker = 'managed-page-' + randomUUID();
    let served = false;
    const server = http.createServer((request, response) => {
      if (request.url !== pagePath) { response.writeHead(404).end(); return; }
      served = true;
      response.writeHead(200, {'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store'});
      response.end('<!doctype html><title>Browser check</title><p>' + marker + '</p>');
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    try {
      active = {id: 'call_' + id.replaceAll('-', ''), marker, prompt: 'Open the managed browser for check ' + id,
        url: 'http://127.0.0.1:' + server.address().port + pagePath, receipt: 'Browser check complete ' + id};
      await sendMessage(client, active.prompt);
      const completed = `!document.querySelector('[aria-label="Stop response"], .message--assistant.runtime-streaming')
        && [...document.querySelectorAll('.message--assistant .message__content')]
          .some(row => row.textContent.trim() === ${JSON.stringify(active.receipt)})`;
      // A fresh packaged profile downloads the pinned Chromium and headless shell.
      const deadline = Date.now() + 10 * 60 * 1000;
      while (Date.now() < deadline) {
        if (active.error) throw new Error(active.error);
        if (active.observed && await client.evaluate(completed)) break;
        await delay(200);
      }
      assert.ok(served && active.observed, 'The managed Chromium tool must read the private page marker');
      assert.ok(await client.evaluate(completed),
        'The browser turn must finish before desktop shutdown');
      const installed = await installedBrowsers(dataDir);
      for (const [name, previousTime] of Object.entries(previousMarkers || {})) {
        // A new driver may garbage-collect the prior revision during installation.
        if (Object.hasOwn(installed, name)) assert.equal(installed[name], previousTime, 'Reinstalled an existing browser revision: ' + name);
      }
      previousMarkers = installed;
      console.log('Managed Chromium read the local page. Installed cache: ' + Object.keys(previousMarkers).join(', '));
    } finally {
      active = null;
      const closed = new Promise(resolve => server.close(resolve));
      server.closeAllConnections();
      await closed;
    }
  }

  return {completionFor, verify};
}

module.exports = {createManagedBrowserScenario};
