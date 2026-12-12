'use strict';

const assert = require('node:assert/strict');
const {setTimeout: delay} = require('node:timers/promises');
const {provider, scenarios} = require('./packaged-chat-fixture');

const activeId = `document.querySelector('.history-item__select[aria-current="true"]')?.closest('[data-session-id]')?.dataset.sessionId`;
const modelButton = `document.querySelector('#model-button')`;

async function waitFor(client, expression, label, timeout = 60000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const value = await client.evaluate(expression);
    if (value) return value;
    await delay(100);
  }
  const state = await client.evaluate(`({
    chat: ${activeId}, model: ${modelButton}?.title,
    status: document.querySelector('#composer-status')?.textContent,
    errors: [...document.querySelectorAll('.chat-turn-error, .model-picker__error, .composer [role="alert"], .message.is-error')]
      .map(element => element.textContent.slice(0, 500)),
    options: [...document.querySelectorAll('[data-model-option]')].map(element => element.title).filter(id => id.startsWith('restart-'))
  })`);
  throw new Error('Timed out waiting for ' + label + '. ' + JSON.stringify(state));
}

async function click(client, selector, label) {
  const element = 'document.querySelector(' + JSON.stringify(selector) + ')';
  await waitFor(client, `${element} && !${element}.disabled`, label);
  await client.evaluate(`${element}.click()`);
}

async function sendMessage(client, message) {
  await waitFor(client, `Boolean(document.querySelector('#composer-input:not(:disabled)'))`, 'message composer');
  await client.evaluate(`document.querySelector('#composer-input').focus()`);
  await client.call('Input.insertText', {text: message});
  await click(client, 'button[aria-label="Send message"]', 'Send message');
}

const messages = role => `[...document.querySelectorAll('.message--${role} .message__content')].map(el => el.textContent.trim())`;

async function assertChat(client, chat, allChats) {
  const title = provider + ' · ' + chat.model;
  await waitFor(client, `${activeId} === ${JSON.stringify(chat.id)}
    && ${modelButton}?.title === ${JSON.stringify(title)}
    && ${modelButton}.getAttribute('aria-busy') !== 'true'
    && ${messages('user')}.includes(${JSON.stringify(chat.message)})
    && ${messages('assistant')}.includes(${JSON.stringify(chat.answer)})
    && !document.querySelector('.message--assistant.runtime-streaming')`,
    'the saved transcript and selected model for ' + chat.id);
  const actual = await client.evaluate(`({user: ${messages('user')}, assistant: ${messages('assistant')}})`);
  for (const other of allChats.filter(item => item.id !== chat.id)) {
    assert.ok(!actual.user.includes(other.message), 'Another chat’s prompt appeared in ' + chat.id);
    assert.ok(!actual.assistant.includes(other.answer), 'Another chat’s reply appeared in ' + chat.id);
  }
}

async function seedChats(client) {
  const chats = [];
  for (const scenario of scenarios) {
    const previous = await waitFor(client, activeId, 'initial chat');
    await click(client, '#new-chat', 'New chat');
    const id = await waitFor(client, `${activeId} !== ${JSON.stringify(previous)} && ${activeId}`, 'new chat identity');
    await click(client, '#model-button', 'model picker');
    // Preview.3 uses data-model-option as a marker. Both versions expose the fixture model ID in the button title.
    await click(client, '[data-model-option][title="' + scenario.model + '"]', scenario.model);
    await waitFor(client, `${modelButton}?.title === ${JSON.stringify(provider + ' · ' + scenario.model)}
      && ${modelButton}.getAttribute('aria-busy') !== 'true'`, 'confirmed model selection');

    const chat = {...scenario, id};
    await sendMessage(client, chat.message);
    await assertChat(client, chat, chats);
    chats.push(chat);
  }
  assert.notEqual(chats[0].id, chats[1].id, 'Each new chat must have its own durable identity');
  return chats;
}

async function verifyChats(client, chats) {
  for (const chat of [...chats].reverse()) {
    const rowButton = `[...document.querySelectorAll('.history-item[data-session-id]')].find(el =>
      el.dataset.sessionId === ${JSON.stringify(chat.id)})?.querySelector('.history-item__select')`;
    await waitFor(client, `Boolean(${rowButton})`, 'history entry for ' + chat.id);
    await client.evaluate(`(${rowButton}).click()`);
    await assertChat(client, chat, chats);
  }
}

module.exports = {seedChats, sendMessage, verifyChats};
