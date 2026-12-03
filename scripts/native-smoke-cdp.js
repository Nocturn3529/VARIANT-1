'use strict';
const fs = require('node:fs');
const path = require('node:path');
const {EventEmitter, once} = require('node:events');
const {setTimeout: delay} = require('node:timers/promises');

function profileEndpoint(profile) {
  let record;
  try {
    record = fs.readFileSync(path.join(profile, 'DevToolsActivePort'), 'utf8').trim().split(/\r?\n/);
  } catch (error) {
    if (['ENOENT','EBUSY','EPERM'].includes(error.code)) return null;
    throw error;
  }
  const [port, browserPath] = record;
  if (record.length !== 2 || !/^[1-9]\d{0,4}$/.test(port) || Number(port) > 65535 ||
      !/^\/devtools\/browser\/[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(browserPath)) return null;
  return 'ws://127.0.0.1:' + port + browserPath;
}

class PageSession extends EventEmitter {
  constructor(browser, id) {
    super();
    this.browser = browser;
    this.id = id;
    this.closed = false;
  }
  call(method, params) {
    return this.browser.call(method, params, this.id);
  }
  async evaluate(expression) {
    const result = await this.call('Runtime.evaluate', {expression, awaitPromise:true, returnByValue:true});
    if (result.exceptionDetails) {
      throw new Error(result.exceptionDetails.exception?.description || result.exceptionDetails.text || 'Runtime evaluation failed');
    }
    return result.result?.value;
  }
  async reload(timeoutMs = 30000) {
    if (this.closed) throw new Error('CDP target closed');
    const controller = new AbortController();
    const onClose = () => controller.abort(new Error('CDP target closed'));
    this.once('disconnected', onClose);
    const timer = setTimeout(() => controller.abort(new Error('CDP page reload timed out')), timeoutMs);
    try {
      await Promise.all([
        once(this, 'Page.loadEventFired', {signal:controller.signal}),
        this.call('Page.reload'),
      ]);
    } catch (error) {
      throw controller.signal.aborted ? controller.signal.reason : error;
    } finally {
      clearTimeout(timer);
      this.off('disconnected', onClose);
      controller.abort();
    }
  }
}

class SmokeBrowser {
  constructor(socket) {
    this.socket = socket;
    this.sessions = new Map();
    this.pending = new Map();
    this.nextId = 1;
    socket.addEventListener('close', () => this.disconnect());
    socket.addEventListener('error', () => this.disconnect());
    socket.addEventListener('message', event => {
      const frame = JSON.parse(event.data);
      if (frame.id !== undefined) {
        const pending = this.pending.get(frame.id);
        if (!pending) return;
        this.pending.delete(frame.id);
        clearTimeout(pending.timer);
        if (frame.error) pending.reject(new Error(frame.error.message));
        else pending.resolve(frame.result);
      } else if (frame.method === 'Target.detachedFromTarget') {
        this.disconnect(frame.params.sessionId);
      } else {
        this.sessions.get(frame.sessionId)?.emit(frame.method, frame.params || {});
      }
    });
  }
  disconnect(sessionId) {
    if (sessionId === undefined) this.closed = true;
    for (const [id, session] of this.sessions) {
      if (sessionId !== undefined && id !== sessionId) continue;
      this.sessions.delete(id);
      session.closed = true;
      session.emit('disconnected');
      session.removeAllListeners();
    }
    for (const [id, pending] of this.pending) {
      if (sessionId !== undefined && pending.sessionId !== sessionId) continue;
      this.pending.delete(id);
      clearTimeout(pending.timer);
      pending.reject(new Error('CDP target closed'));
    }
  }
  call(method, params = {}, sessionId) {
    if (this.closed || this.socket.readyState !== WebSocket.OPEN || (sessionId && !this.sessions.has(sessionId))) {
      return Promise.reject(new Error('CDP target closed'));
    }
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error('CDP ' + method + ' timed out'));
      }, 30000);
      this.pending.set(id, {sessionId, timer, resolve, reject});
      try { this.socket.send(JSON.stringify({id, method, params, sessionId})); }
      catch (error) {
        this.pending.delete(id);
        clearTimeout(timer);
        reject(error);
      }
    });
  }
  async pages(url) {
    const {targetInfos} = await this.call('Target.getTargets');
    return targetInfos.filter(target => target.type === 'page' && target.url === url);
  }
  async page(url, timeoutMs = 15000) {
    const end = Date.now() + timeoutMs;
    do {
      const matches = await this.pages(url);
      if (matches.length > 1) throw new Error('Ambiguous CDP page for ' + url);
      if (matches.length) {
        const {targetId} = matches[0];
        const {sessionId} = await this.call('Target.attachToTarget', {targetId, flatten:true});
        const session = new PageSession(this, sessionId);
        this.sessions.set(sessionId, session);
        const {targetInfo} = await session.call('Target.getTargetInfo');
        if (targetInfo.targetId !== targetId || targetInfo.type !== 'page' || targetInfo.url !== url) {
          throw new Error('CDP page changed before attachment');
        }
        return session;
      }
      await delay(100);
    } while (Date.now() < end);
    throw new Error('Timed out waiting for CDP page ' + url);
  }
  close() {
    this.disconnect();
    this.socket.close();
  }
}

async function connectSmokeBrowser(profile, child, timeoutMs = 90000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (!child.pid || child.exitCode !== null || child.signalCode !== null) throw new Error('Electron exited before CDP was ready');
    const endpoint = profileEndpoint(profile);
    if (endpoint) {
      const socket = new WebSocket(endpoint);
      const browser = new SmokeBrowser(socket);
      try {
        await new Promise((resolve, reject) => {
          const timer = setTimeout(() => finish(new Error('CDP connection timed out')), Math.max(1, deadline - Date.now()));
          const onOpen = () => finish();
          const onFailure = () => finish(new Error('CDP connection closed before opening'));
          function finish(error) {
            clearTimeout(timer);
            socket.removeEventListener('open', onOpen);
            socket.removeEventListener('close', onFailure);
            socket.removeEventListener('error', onFailure);
            if (error) reject(error); else resolve();
          }
          socket.addEventListener('open', onOpen);
          socket.addEventListener('close', onFailure);
          socket.addEventListener('error', onFailure);
        });
        return browser;
      } catch (error) {
        browser.close();
        throw error;
      }
    }
    await delay(100);
  }
  throw new Error('Electron did not publish a debugging endpoint in the isolated profile');
}

module.exports = {connectSmokeBrowser};
