'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const {run, screenshots, verifyRun} = require('./test-native-rollout');

const setup = {
  host: 'rust', service: 'native', adapters: 0, bundled: true, relaunched: true, exit: 'quit',
  getStarted: true, historyPages: false, trialProfile: false, controls: false,
  chatWindows: false, credentialAccess: false, turns: 0, workers: 0, captures: 4,
};

function fixture(t) {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'native-rollout-'));
  t.after(() => fs.rmSync(tmp, {force: true, recursive: true}));
  return tmp;
}

test('incomplete or mismatched launches cannot count as successful trials', () => {
  const trial = {...setup, trialProfile: true};
  verifyRun(trial, 'trial-profile', true, false);
  for (const change of [
    {host: 'python'}, {service: 'adapter'}, {adapters: 1}, {relaunched: false},
    {exit: 'abrupt'}, {trialProfile: false}, {getStarted: false}, {bundled: false},
    {workers: 1}, {turns: 1}, {captures: 3}, {historyPages: true},
  ]) {
    assert.throws(() => verifyRun({...trial, ...change}, 'trial-profile', true, false));
  }
});

test('turn controls and notebook workers require distinct evidence', () => {
  const tools = {...setup, getStarted: false, turns: 3, workers: 2, exit: 'abrupt'};
  verifyRun(tools, 'tools', true, true);
  assert.throws(() => verifyRun({...tools, workers: 1}, 'tools', true, true));
  assert.throws(() => verifyRun(tools, 'turns', true, true));
  assert.throws(() => verifyRun(tools, 'chat-windows', true, true));
  assert.throws(() => verifyRun(tools, 'credential-access', true, true));
});

test('settings runs check the requested panel, local activity and every review screen', () => {
  for (const [name, flag, captures, first] of [
    ['local-models', 'localModels', 6, 'startup-review.png'],
    ['external-context', 'externalContext', 4, 'context-entry.png'],
    ['plugin-review', 'pluginReview', 4, 'plugin-install.png'],
    ['model-library', 'modelLibrary', 4, 'hub-review.png'],
    ['model-removal', 'modelRemoval', 2, 'removal-review.png'],
    ['search-settings', 'searchSettings', 4, 'search-disable.png'],
    ['messaging', 'messaging', 7, 'sender-rules.png'],
    ['voice-settings', 'voiceSettings', 7, 'service-keys.png'],
  ]) {
    const chat = ['local-models', 'messaging', 'voice-settings'].includes(name);
    const result = {...setup, getStarted: false, [flag]: true, captures, webPages: 0,
      chats: chat ? 2 : 1, turns: chat ? 2 : 0};
    const expected = verifyRun(result, name, true, false);
    assert.ok(expected.includes(first));
    assert.equal(expected.length, captures);
    for (const change of [{workers: 1}, {turns: 1}, {chats: 3}, {webPages: 1},
      {[flag]: false}, {captures: captures - 1}, {trialProfile: true}]) {
      assert.throws(() => verifyRun({...result, ...change}, name, true, false));
    }
    assert.throws(() => verifyRun(result, 'tools', true, false));
    if (name === 'local-models' || name === 'plugin-review') {
      assert.throws(() => verifyRun({...result, pluginReview: true, localModels: true}, name, true, false));
    }
    if (name === 'voice-settings') {
      const source = {...result, bundled: false};
      assert.throws(() => verifyRun(source, name, false, false));
      assert.deepEqual(verifyRun({...source, captures: 9}, name, false, false),
        [...expected, 'speech-key-review.png', 'service-key-review.png'].sort());
    }
  }
});

test('a reviewed checkpoint keeps the same notebook and records the close review', () => {
  for (const bundled of [false, true]) {
    const reply = {...setup, bundled, getStarted: false, checkpointRestore: true, chats: 1,
      turns: 2, workers: 1, webPages: 0, captures: 4};
    assert.deepEqual(verifyRun(reply, 'checkpoint-restore', bundled, false), [
      'checkpoint-result.png', 'checkpoint-review.png', 'checkpoint.png', 'python-close-review.png',
    ]);
    for (const change of [{workers: 0}, {workers: 2}, {chats: 2}, {turns: 1}, {captures: 3},
      {externalContext: true}, {checkpointRestore: false}]) {
      assert.throws(() => verifyRun({...reply, ...change}, 'checkpoint-restore', bundled, false));
    }
  }
});

test('missing, extra or mislabelled captures stop the run', t => {
  const tmp = fixture(t);
  const png = path.join(tmp, 'sample.png');
  assert.throws(() => screenshots(tmp, 1));
  fs.writeFileSync(png, Buffer.alloc(4096));
  assert.throws(() => screenshots(tmp, 1));
  const bytes = Buffer.alloc(4096);
  Buffer.from('89504e470d0a1a0a', 'hex').copy(bytes);
  fs.writeFileSync(png, bytes);
  assert.match(screenshots(tmp, 1)['sample.png'], /^[a-f0-9]{64}$/);
  assert.throws(() => screenshots(tmp, 1, ['hub-review.png']), /Settings captures/);
  fs.writeFileSync(path.join(tmp, 'unknown'), bytes);
  assert.throws(() => screenshots(tmp, 1));
  assert.throws(() => screenshots(tmp, 2));
});

test('rejects swapped binaries and existing output before invoking any binary', t => {
  const tmp = fixture(t);
  const options = {out: tmp};
  for (const name of ['source', 'bundled', 'host', 'worker']) {
    options[name] = path.join(tmp, name + '.exe');
    fs.writeFileSync(options[name], name + ' VARIANT1_NATIVE_SETUP ' +
      (name === 'bundled' ? 'variant1-host variant1-worker' : ''), {mode: 0o700});
  }
  assert.throws(() => run({...options, host: 'relative'}), /absolute/);
  assert.throws(() => run({...options, source: options.bundled}), /bundled feature/);
  assert.throws(() => run({...options, worker: options.host}), /distinct builds/);
  assert.throws(() => run(options), {code: 'EEXIST'});
  assert.equal(fs.readdirSync(tmp).length, 4);
});
