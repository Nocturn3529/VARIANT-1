'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');

const slowBytes = 512 * 1024;
const file = Buffer.alloc(128 * 1024, 'W');
const files = ['decline.txt', 'cancel.txt', 'complete.txt'];

module.exports = function windowsBrowser(home, pages) {
  const output = path.join(home, 'download-check');
  const sent = new Map();
  let completedPages;

  function serve(request, response) {
    if (request.url === '/favicon.ico') return response.writeHead(204).end();
    assert.equal(request.socket.remoteAddress, '127.0.0.1');
    assert.equal(request.method, 'GET');
    const name = request.url.slice(1);
    const shared = request.headers.cookie === 'windowFixture=first';
    if (files.includes(name)) {
      assert.ok(shared && !sent.has(name), 'Download outside the original session or duplicate request');
      process.stderr.write('Windows browser request ' + name + '\n');
      const slow = name === 'cancel.txt';
      const status = {bytes: 0, closed: false};
      sent.set(name, status);
      response.writeHead(200, {
        'Content-Type': 'application/octet-stream', 'Content-Disposition': 'attachment; filename="' + name + '"',
        'Content-Length': slow ? slowBytes : file.length, 'Cache-Control': 'no-store',
      });
      if (!slow) {
        status.bytes = file.length;
        return response.end(file);
      }
      const chunk = Buffer.alloc(4096, 'C');
      const timer = setInterval(() => {
        if (response.destroyed) return clearInterval(timer);
        response.write(chunk);
        status.bytes += chunk.length;
        if (status.bytes === slowBytes) {
          clearInterval(timer);
          response.end();
        }
      }, 85);
      response.once('close', () => {
        clearInterval(timer);
        status.closed = true;
      });
      return;
    }
    if (!['one', 'two', 'next', 'other'].includes(name)) return response.writeHead(404).end();
    const expected = name === 'two' || name === 'next';
    assert.equal(shared, expected, 'Unexpected cookie in ' + name);
    process.stderr.write('Windows browser request ' + name + '\n');
    pages.push([name, shared]);
    if (name === 'one') response.setHeader('Set-Cookie', 'windowFixture=first; Path=/; SameSite=Lax');
    response.writeHead(200, {'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store'});
    response.end(`<!doctype html><meta charset="utf-8"><title>Loading</title>
      <style>body{font:17px system-ui;background:#f6f8fa;color:#232a31;padding:1rem}a{display:block;margin:1rem 0}</style>
      <h1>Local browser test</h1><p id="label"></p><a id="follow" href="/next">Next page</a>
      ${files.map(f => '<a download="' + f + '" id="' + f.split('.')[0] + '" href="/' + f + '">' + f + '</a>').join('')}
      <script>
        const page = '${name}';
        const previous = localStorage.getItem('test-value');
        if (page === 'one') localStorage.setItem('test-value', 'chat-one');
        const expected = ${expected} ? 'chat-one' : null;
        const reload = performance.getEntriesByType('navigation')[0]?.type === 'reload';
        const title = {one:'First', two:'Shared', next:reload ? 'Reloaded' : 'History', other:'Isolated'};
        document.title = previous === expected ? title[page] : 'Wrong storage';
        document.getElementById('label').textContent = document.title;
      </script>`);
  }

  async function verify(restore) {
    assert.equal(pages[0]?.[0], 'one');
    assert.equal(pages[1]?.[0], 'two');
    assert.ok(pages.filter(([name]) => name === 'next').length >= 2);
    assert.deepEqual(pages.filter(([name]) => name === 'other'), [['other', false]]);
    assert.deepEqual(pages.at(-1), ['other', false]);
    if (restore) assert.equal(pages.length, completedPages, 'Reopening a chat navigated a manual tab');
    else completedPages = pages.length;
    assert.deepEqual([...sent.keys()], files);
    const slow = sent.get('cancel.txt');
    assert.ok(slow.closed && slow.bytes > 0 && slow.bytes < slowBytes, 'Transfer was not cancelled in progress');
    assert.deepEqual(await fs.readdir(output), ['complete.txt'], 'Declined, cancelled or partial file published');
    assert.deepEqual(await fs.readFile(path.join(output, 'complete.txt')), file);
  }

  return {serve, verify, output, details: () => ({
    downloads: [...sent.keys()], cancelledAfter: sent.get('cancel.txt').bytes, verifiedBytes: file.length,
    requests: pages.map(([name]) => name), storage: 'shared within chat, isolated between chats',
  })};
};
