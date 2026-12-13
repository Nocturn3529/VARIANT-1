'use strict';

const assert = require('node:assert/strict');
const {randomUUID} = require('node:crypto');
const {setTimeout: delay} = require('node:timers/promises');
const fixture = require('./fixtures/desktop-host.json');
const {sendMessage} = require('./packaged-chat-scenario');

const active = "document.querySelector('.history-item__select[aria-current=true]')?.closest('[data-session-id]')?.dataset.sessionId";
const ready = "document.body?.dataset.backendState === 'connected' && document.body.dataset.browserHost === 'registered'"
  + " && !!document.querySelector('#composer-input:not(:disabled)') && " + active;
const elapsed = start => Math.round((performance.now() - start) * 10) / 10;

async function until(client, expression, label, check = () => {}) {
  const deadline = performance.now() + 60000;
  do {
    check();
    const result = await client.evaluate(expression);
    if (result) return result;
    await delay(20);
  } while (performance.now() < deadline);
  throw new Error('Desktop fixture timed out waiting for ' + label);
}

function pinnedWorker(record, id, other) {
  const url = new URL('ws://127.0.0.1:' + record.port + '/ws');
  url.search = new URLSearchParams({token: record.token, view_role: fixture.detached.view_role, view_chat_id: id});
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(url);
    const request_id = randomUUID();
    const timer = setTimeout(() => finish(new Error('Detached view timed out')), 15000);
    const refusals = [...fixture.detached.forbidden];
    function finish(error, result) {
      clearTimeout(timer);
      socket.onclose = socket.onmessage = socket.onerror = null;
      socket.close();
      if (error) reject(error);
      else resolve(result);
    }
    function next() {
      const rule = refusals[0];
      if (rule) socket.send(JSON.stringify({type: rule.command, ...(rule.command === 'chat:runtime:get' && {id: other})}));
      else socket.send(JSON.stringify({type: 'kernel:inventory:get', request_id}));
    }
    socket.onerror = socket.onclose = () => finish(new Error('Detached fixture connection failed'));
    socket.onmessage = event => {
      try {
        const message = JSON.parse(event.data);
        if (message.type === 'hello') {
          assert.equal(message.view_role, fixture.detached.view_role);
          assert.equal(message.view_chat_id, id);
          next();
        } else if (message.type === 'error') {
          assert.ok(refusals.length > 0, 'Unexpected error while reading the scoped inventory');
          assert.equal(message.error, refusals.shift().error);
          next();
        } else if (message.type === 'kernel:inventory:result' && message.request_id === request_id) {
          assert.equal(refusals.length, 0);
          assert.deepEqual(message.items.map(item => item.chat_id), [id]);
          const {generation, resources} = message.items[0];
          assert.ok(Number.isSafeInteger(generation) && generation > 0);
          finish(null, {generation, pid: resources.process.pid});
        }
      } catch (error) { finish(error); }
    };
  });
}

function createScenario() {
  const turns = [];
  const chats = [];
  const timings = {cold: [], warm: [], switchMs: []};
  let failure;

  function completionFor(body) {
    if (!body.tools?.some(tool => tool.function?.name === 'ipython')) return;
    const user = body.messages.findLastIndex(row => row.role === 'user');
    const prompt = JSON.stringify(body.messages[user]?.content || '');
    const turn = turns.find(item => prompt.includes(item.prompt));
    if (!turn) return;
    const result = body.messages.slice(user + 1).find(row => row.role === 'tool' && row.tool_call_id === turn.id);
    if (!result && !turn.issued) {
      turn.issued = performance.now();
      return {content: null, tool_calls: [{
        id: turn.id, type: 'function', function: {name:'ipython', arguments: JSON.stringify({category:'explore', code:turn.code})},
      }]};
    }
    // A replay must fail the test without asking the worker to run the same cell twice.
    if (!result || turn.received) failure = new Error('Duplicate provider request for ' + turn.phase);
    else {
      turn.received = performance.now();
      const match = JSON.stringify(result.content).match(/deck\|([a-z0-9-]+)\|(\d+)\|(\d+)(?:\|([a-z0-9-]+))?/);
      if (!match || match[1] !== turn.chat.marker || Number(match[2]) !== (turn.phase === 'cold' ? 1 : 2)
        || match[4] !== turn.page || (turn.chat.pid && turn.chat.pid !== Number(match[3]))) {
        failure = new Error('Incorrect worker receipt for ' + turn.phase);
      } else turn.chat.pid = Number(match[3]);
    }
    return {content: turn.answer};
  }

  function check() {
    if (failure) throw failure;
  }

  async function runCell(client, chat, phase, page) {
    const nonce = randomUUID();
    const turn = {
      phase, chat, id: 'call_' + nonce, prompt: 'Run desktop check ' + nonce, answer: 'Confirmed ' + nonce,
      code: (phase === 'cold' ? 'owner = ' + JSON.stringify(chat.marker) + '\n' : '')
        + (page ? 'fixture_url = ' + JSON.stringify(page.url) + '\n' : '') + fixture.cells[phase],
      page: page?.marker,
    };
    turns.push(turn);
    const start = performance.now();
    await sendMessage(client, turn.prompt);
    await until(client, "[...document.querySelectorAll('.message--assistant .message__content')].some(el => "
      + "el.getClientRects().length && el.textContent.includes(" + JSON.stringify(turn.answer) + '))', phase + ' reply', check);
    const replyMs = elapsed(start);
    await until(client, "!document.querySelector('[aria-label=\"Stop response\"],.message--assistant.runtime-streaming')", 'turn settlement', check);
    assert.ok(turn.received && chat.pid > 1);
    const sample = {replyMs, toolRoundTripMs: Math.round((turn.received - turn.issued) * 10) / 10};
    if (page) timings.browser = sample;
    else timings[phase].push(sample);
  }

  async function verifyTranscript(client, current) {
    const text = await client.evaluate("[...document.querySelectorAll('.message .message__content')].map(row=>row.textContent).join('\\n')");
    for (const {chat, prompt, answer} of turns) {
      for (const marker of [prompt, answer]) {
        assert.equal(text.split(marker).length - 1, chat === current ? 1 : 0, 'Missing, repeated or foreign turn');
      }
    }
    check();
  }

  async function exercise(client, record, count, page) {
    for (let i = 0; i < count; i++) {
      if (i) await client.evaluate("document.querySelector('#new-chat').click()");
      const id = await until(client, '(' + ready + ') && ' + active + ' !== ' + JSON.stringify(chats.at(-1)?.id || '') + ' && ' + active, 'new chat');
      const chat = {id, marker: randomUUID()};
      chats.push(chat);
      await runCell(client, chat, 'cold');
      await verifyTranscript(client, chat);
    }
    assert.equal(new Set(chats.map(chat => chat.id)).size, count);
    assert.equal(new Set(chats.map(chat => chat.pid)).size, count);
    const inventory = () => Promise.all(chats.map((chat, index) =>
      pinnedWorker(record, chat.id, count === 1 ? 'unrelated' : chats[(index + 1) % count].id)));
    const before = await inventory();
    assert.deepEqual(before.map(item => item.pid), chats.map(chat => chat.pid));

    const sent = [];
    const track = ({response}) => {
      if (response.opcode === 1) sent.push(JSON.parse(response.payloadData).type);
    };
    client.on('Network.webSocketFrameSent', track);
    const reload = performance.now();
    try {
      await client.reload();
      await until(client, ready, 'reconnected composer', check);
      timings.reloadMs = elapsed(reload);
      await until(client, "document.querySelectorAll('.message--assistant .message__content').length > 0", 'restored turns');
    } finally {
      client.off('Network.webSocketFrameSent', track);
    }
    assert.equal(await client.evaluate(active), chats.at(-1).id);
    for (const type of fixture.hydration) assert.ok(sent.includes(type), 'Missing reconnect command ' + type);
    assert.equal(sent.filter(type => type === 'browser:host:register').length, 1);
    assert.ok(!sent.includes('chat'), 'Reload must not resubmit chat messages');

    for (const chat of [...chats].reverse()) {
      if (chat !== chats.at(-1)) {
        const start = performance.now();
        await client.evaluate("[...document.querySelectorAll('.history-item[data-session-id]')].find(el=>el.dataset.sessionId === "
          + JSON.stringify(chat.id) + ").querySelector('.history-item__select').click()");
        await until(client, active + ' === ' + JSON.stringify(chat.id) + " && !!document.querySelector('.message--assistant .message__content')", 'chat switch');
        timings.switchMs.push(elapsed(start));
      }
      await verifyTranscript(client, chat);
      await runCell(client, chat, 'warm');
      await verifyTranscript(client, chat);
    }
    await runCell(client, chats[0], 'browser', page);
    await verifyTranscript(client, chats[0]);
    assert.deepEqual(await inventory(), before, 'A reloaded view must retain its live workers');
    return {workers: before.map(worker => worker.pid), timings};
  }

  return {completionFor, exercise, check};
}

module.exports = {createScenario, ready, elapsed, until};
