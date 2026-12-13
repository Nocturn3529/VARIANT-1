'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {once} = require('node:events');
const {setTimeout: delay} = require('node:timers/promises');

// First launch on a clean, isolated desktop profile. Never contact a provider,
// request real permissions or start a download in this fixture.
module.exports = function modelSetupFixture() {
  const id = 'first-chat';
  const commands = [];
  const evidence = require('./native-test-artifacts')('model-setup');
  function respond(socket, command) {
    commands.push(command.type);
    const send = message => socket.send(JSON.stringify(message));
    switch (command.type) {
      case 'config:get':
        send({type: 'config', mode: 'local', model_ready: false, providers: [
          {name: 'ollama', display_name: 'Ollama', configured: true, auth_style: 'optional', auth_methods: ['external']},
          {name: 'openai', display_name: 'OpenAI', configured: false, auth_methods: ['api_key']},
        ]});
        break;
      case 'inference:platform:get':
        send({type: 'inference:platform', local_runtime: {installed: true, supported: true}, install_jobs: []});
        break;
      case 'local-models:get':
        send({type: 'local-models:result', operation: 'get', request_id: command.request_id, ok: true,
          result: {revision: 1, jobs: [], hardware: {ram_total_mb: 16384}, supported_actions: ['search', 'files', 'download'],
            installed: [{id: 'fixture', name: 'Example-4B-Q4.gguf', path: 'fixture/Example-4B-Q4.gguf', size_bytes: 2850000000}]}});
        break;
      case 'model:list':
        send({type: 'models', items: [], current: '', switching: false});
        break;
      case 'chat:sessions':
        send({type: 'chat:sessions', active_id: id, items: [{id, title: 'New chat', message_count: 0}]});
        break;
      case 'chat:session:get':
        send({type: 'chat:session', session: {id, title: 'New chat', messages: [], runtime: {busy: false}}});
        break;
      case 'chat:context':
        send({type: 'chat:context', session_id: id, status: 'empty', route: 'local', provider: 'local', model: '', model_configured: false});
        break;
    }
  }

  async function check(win, run, until) {
    const open = '!!document.querySelector(".model-setup[open]")';
    const ready = 'document.querySelector("#model-button")?.getAttribute("aria-label")==="Continue model setup"';
    const click = selector => run('document.querySelector(' + JSON.stringify(selector) + ').click()');
    const capture = async name => {
      await delay(280);
      fs.writeFileSync(path.join(evidence, name + '.png'), (await win.webContents.capturePage()).toPNG());
    };
    await until(() => run(open), 'first-launch model setup');
    await until(() => run(`(() => {
      const canvas = document.querySelector('.welcome-garden [data-mascot="sprout"]');
      return canvas && canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height).data.some(value => value > 0);
    })()`), 'welcome illustration');
    assert.equal(await run('document.activeElement.id'), 'setup-title');
    if (win.isMaximized()) win.unmaximize();
    win.setSize(1200, 760);
    await capture('welcome');
    await click('.setup-step footer .setup-plain');
    await until(() => run('document.activeElement.id==="composer-input"'), 'dismissal restores draft focus');
    await win.webContents.insertText('Keep this unsent');
    await until(() => run('document.querySelector("#composer-input").value==="Keep this unsent"'), 'typing after dismissal');
    await click('#model-button');
    await until(() => run(open), 'manual setup');
    await click('.setup-path:last-child');
    await until(() => run('!!document.querySelector(".setup-accounts")'), 'provider choices');
    await capture('providers');
    await click('.setup-step footer .setup-plain');
    await until(() => run('!!document.querySelector(".setup-path")'), 'back to setup');
    await click('.setup-path:first-child');
    await until(() => run('!!document.querySelector(".setup-catalog input[type=radio]")'), 'local files');
    await click('.setup-catalog input[type=radio]');
    await capture('local');
    await click('.setup-primary');
    await until(() => run('!!document.querySelector(".setup-step[data-page=confirm]")'), 'explicit selection required');
    await capture('confirm');
    await click('.setup-close');
    await until(() => run('!' + open), 'closing setup');
    assert.equal(await run('document.querySelector("#composer-input").value'), 'Keep this unsent');
    const loaded = once(win.webContents, 'did-finish-load');
    win.reload();
    await loaded;
    await until(() => run(ready), 'returning unconfigured profile');
    assert.equal(await run(open), false, 'deferring setup survives a restart');
    win.setSize(760, 520);
    await until(() => run('window.innerWidth<=760'), 'small window');
    await capture('new-chat');
    assert.equal(await run(`document.querySelector(".messages-scroll").scrollHeight === document.querySelector(".messages-scroll").clientHeight`), true);
    assert.ok(!commands.some(type => ['chat', 'mode:set', 'inference:install', 'local-models:download'].includes(type)));
    await until(() => run('!!document.querySelector(".chat-garden .garden-mascot")'), 'the new chat garden');
    const frame = () => run('document.querySelector(".chat-garden .garden-mascot").toDataURL()');
    const visitor = await run('document.querySelector(".chat-garden .garden-mascot").dataset.mascot');
    if (await run('document.hasFocus() && document.documentElement.dataset.motion === "full"')) {
      const before = await frame();
      await until(async () => await frame() !== before, 'the mascot moves while visible');
    }
    for (const scene of ['fireflies', 'cells', 'mascot', 'logo']) {
      await run(`localStorage.setItem("variant1.appearance.v1", JSON.stringify({scene: "${scene}", motion: "reduced"}));
        dispatchEvent(new StorageEvent("storage", {key:"variant1.appearance.v1"}))`);
      if (scene === 'logo') {
        await until(() => run('!document.querySelector(".chat-garden") && !!document.querySelector(".chat-brand")'), 'logo only');
        break;
      }
      await until(() => run(`document.querySelector(".chat-garden .garden-scene")?.dataset.scene === "${scene}"`), scene);
      await delay(90);
      assert.equal(await run('document.querySelector(".chat-garden .garden-mascot").dataset.mascot'), visitor);
      const frozen = await frame();
      await delay(200);
      assert.equal(await frame() === frozen, true, 'reduced motion stops the mascot');
      const painted = await run(`(() => {const c = document.querySelector(".chat-garden .garden-scene");
        return c.getContext("2d").getImageData(0, 0, c.width, c.height).data.some(value => value > 0);})()`);
      assert.equal(painted, scene !== 'mascot');
    }
  }
  return {respond, check};
};
