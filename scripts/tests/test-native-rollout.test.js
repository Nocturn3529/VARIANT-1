'use strict';

const assert = require('node:assert/strict');
const {spawnSync} = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const {managedBrowserArgs, run, screenshots, verifyRun} = require('./test-native-rollout');

const setup = {
  host: 'rust', service: 'native', adapters: 0, bundled: true, relaunched: true, exit: 'quit',
  getStarted: true, historyPages: false, trialProfile: false, controls: false,
  chatWindows: false, credentialAccess: false, turns: 0, workers: 0, captures: 4, chats: 1, webPages: 0,
};

function offline(bundled) {
  return {
    host: 'rust', service: 'offline', bundled, compareProfiles: true, profilesUnchanged: true,
    extendedBranches: 1, retainedTurns: 1, extraTurns: 1, chats: 0, turns: 0, workers: 0, webPages: 0,
    captures: 2, relaunched: false, exit: 'quit',
  };
}

function verifiedFiles(bundled) {
  return {
    ...offline(bundled), verifyArtifacts: true, originalFiles: 1, trialFiles: 2,
    originalBytes: 13, trialBytes: 13, retainedGrants: 1, extraGrants: 1, resumedAutomations: 1, captures: 4,
  };
}

test('file verification needs a separate opt-in and exact file and work counts', () => {
  assert.throws(() => run({'verify-artifacts': true}), /--compare-profiles/);
  for (const moved of [false, true]) {
    const result = verifiedFiles(moved);
    const check = (patch, abrupt = false) => verifyRun({...result, ...patch}, 'verify-artifacts', moved, abrupt);
    assert.deepEqual(check({}), ['comparison-files.png', 'comparison-form.png', 'comparison-jobs.png', 'comparison-report.png']);
    assert.throws(() => verifyRun(result, 'compare-profiles', moved, false));
    assert.throws(() => check({}, true));
    for (const change of [
      {verifyArtifacts: false}, {originalFiles: 2}, {trialFiles: 1}, {originalBytes: '13'}, {trialBytes: 0},
      {retainedGrants: 2}, {extraGrants: 0}, {resumedAutomations: 0}, {jobId: 'private'}, {captures: 2},
      {profilesUnchanged: false}, {workers: 1}, {service: 'native'}, {relaunched: true}, {exit: 'abrupt'},
    ]) assert.throws(() => check(change));
  }
});

test('offline comparisons require both stopped profiles and no chat activity', () => {
  for (const moved of [false, true]) {
    const result = offline(moved);
    const verify = (patch, abrupt = false) => verifyRun({...result, ...patch}, 'compare-profiles', moved, abrupt);
    assert.deepEqual(verify({}), ['comparison-form.png', 'comparison-report.png']);
    assert.throws(() => verify({}, true));
    for (const change of [
      {host: 'python'}, {service: 'native'}, {bundled: !moved}, {compareProfiles: false},
      {profilesUnchanged: false}, {profilesUnchanged: undefined}, {retainedTurns: 0}, {extraTurns: 0},
      {extendedBranches: 0}, {turns: 1}, {chats: 1}, {workers: 1}, {webPages: 1},
      {captures: 1}, {relaunched: true}, {exit: 'abrupt'}, {adapters: 1},
    ]) assert.throws(() => verify(change));
  }
});

function fixture(t) {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'native-rollout-'));
  t.after(() => fs.rmSync(tmp, {force: true, recursive: true}));
  return tmp;
}

test('source smoke refuses missing hosts and retired or mismatched modes before creating a profile', t => {
  const tmp = fixture(t);
  const host = path.join(tmp, 'missing-host');
  for (const [binary, mode, scenario, expected] of [
    ['', '', '--get-started', /absolute native host path/],
    ['relative', 'native', '--compare-profiles', /absolute native host path/],
    [host, 'python', '--get-started', /only native/],
    [host, 'adapter', '--get-started', /only native/],
    [host, 'native-trial', '--get-started', /only native/],
    [host, 'native', '--trial-profile', /explicit native-trial/],
  ]) {
    const result = spawnSync(process.execPath, [require.resolve('./test-rust-desktop'), scenario], {
      cwd: tmp, encoding: 'utf8', timeout: 10000, windowsHide: true,
      env: {
        HOME: tmp, USERPROFILE: tmp, TMPDIR: tmp, TEMP: tmp, TMP: tmp, SystemRoot: process.env.SystemRoot,
        VARIANT1_NATIVE_BINARY: path.join(tmp, 'missing-desktop'),
        VARIANT1_RUST_HOST: binary, VARIANT1_RUST_HOST_MODE: mode,
      },
    });
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, expected);
    assert.deepEqual(fs.readdirSync(tmp), []);
  }
});

test('incomplete or mismatched launches cannot count as successful trials', () => {
  const trial = {...setup, trialProfile: true};
  verifyRun(trial, 'trial-profile', true, false);
  for (const change of [
    {host: 'python'}, {service: 'adapter'}, {service: 'python'}, {service: undefined},
    {adapters: 1}, {adapters: undefined}, {relaunched: false},
    {exit: 'abrupt'}, {trialProfile: false}, {getStarted: false}, {bundled: false},
    {workers: 1}, {turns: 1}, {captures: 3}, {historyPages: true},
  ]) {
    assert.throws(() => verifyRun({...trial, ...change}, 'trial-profile', true, false));
  }
});

test('turn controls and notebook workers require distinct evidence', () => {
  const tools = {...setup, getStarted: false, turns: 3, workers: 2, exit: 'abrupt', chats: 2, captures: 3};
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
  assert.throws(() => screenshots(tmp, 1, ['hub-review.png']), /Named captures/);
  fs.writeFileSync(path.join(tmp, 'unknown'), bytes);
  assert.throws(() => screenshots(tmp, 1));
  assert.throws(() => screenshots(tmp, 2));
});

test('managed browser staging defaults to the checkout and forwards an explicit clean root', () => {
  const source = path.resolve(os.tmpdir(), 'Clean browser Ω');
  const enabled = {'managed-browser': true};
  assert.deepEqual(managedBrowserArgs({}), []);
  assert.deepEqual(managedBrowserArgs(enabled), ['--managed-browser-from', path.resolve(__dirname, '..', '..')]);
  assert.deepEqual(managedBrowserArgs({...enabled, 'managed-browser-from': source}),
    ['--managed-browser-from', source]);
  assert.throws(() => run({'managed-browser-from': source}), /with --managed-browser/);
  for (const relative of ['', 'browser']) {
    assert.throws(() => run({...enabled, 'managed-browser-from': relative}), /absolute path/);
  }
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

test('baseline scenarios require the actual counts and named captures for both builds', () => {
  for (const [name, flag, chats, turns, workers, expected] of [
    ['get-started', 'getStarted', 1, 0, 0, 'diagnostics empty-picker get-started setup-welcome'],
    ['trial-profile', 'trialProfile', 1, 0, 0, 'diagnostics empty-picker get-started setup-welcome'],
    ['tools', null, 2, 3, 2, 'conversation models welcome'],
    ['history-pages', 'historyPages', 1, 0, 0, 'earlier history-window match oldest'],
    ['chat-windows', 'chatWindows', 2, 2, 0, 'chat-window conversation models welcome window-owner'],
    ['turns', 'controls', 2, 8, 0, 'conversation goal models queue welcome'],
    ['credential-access', 'credentialAccess', 2, 2, 0, 'access-review access-saved conversation models welcome'],
  ]) {
    for (const bundled of [false, true]) {
      const images = expected.split(' ').map(file => file + '.png');
      const result = {...setup, getStarted: name === 'trial-profile', chats, turns, workers, bundled, captures: images.length};
      if (flag) result[flag] = true;
      assert.deepEqual(verifyRun(result, name, bundled, false), images);
      for (const key of ['chats', 'turns', 'workers', 'webPages', 'captures']) {
        assert.throws(() => verifyRun({...result, [key]: result[key] + 1}, name, bundled, false));
      }
    }
  }
});

test('project file checks require editing and conflict review on all desktop platforms', () => {
  const {requested} = require('./test-native-rollout');
  assert.deepEqual(requested(true, true, true), [...requested(true, true), 'files']);
  assert.deepEqual(requested(false, false, true), [...requested(false), 'files']);
  for (const bundled of [true, false]) {
    for (const abrupt of [true, false]) {
      const shared = {...setup, bundled, exit: abrupt ? 'abrupt' : 'quit', getStarted: false,
        chats: 2, turns: 2, files: true};
      const inspection = {...shared, filesReadOnly: true};
      const editing = {...shared, filesReadOnly: false, captures: 5};
      const check = (row, target) => verifyRun(row, 'files', bundled, abrupt, target);
      const expected = ['conversation.png', 'files.png', 'models.png', 'welcome.png'];
      for (const platform of ['macos', 'linux', 'windows']) {
        assert.deepEqual(check(editing, platform), ['conflict.png', ...expected]);
        assert.throws(() => check(inspection, platform));
        assert.throws(() => check({...editing, filesReadOnly: true}, platform));
      }
      assert.throws(() => check(editing, 'unknown'));
      for (const change of [
        {files: false}, {filesReadOnly: undefined}, {filesReadOnly: true}, {filesReadOnly: 1},
        {captures: 4}, {workers: 1}, {turns: 1}, {chats: 1}, {webPages: 1}, {managedBrowser: true},
      ]) assert.throws(() => check({...editing, ...change}, 'windows'));
    }
  }
  assert.throws(() => verifyRun({...setup, files: true}, 'get-started', true, false, 'macos'));
  assert.throws(() => verifyRun({...setup, filesReadOnly: true}, 'get-started', true, false, 'windows'));
});

test('managed browser evidence is distinct for each desktop implementation', () => {
  const {requested} = require('./test-native-rollout');
  assert.equal(requested(true, true).length, 17);
  assert.equal(requested(false, true).length, 8);
  assert.equal(requested(true).includes('managed-browser'), false);
  const portable = {...setup, managedBrowser: true, managedOnly: true, browserSelection: false,
    getStarted: false, captures: 2};
  const webkit = {...portable, managedOnly: false, browserSelection: true,
    chats: 2, turns: 3, workers: 2, captures: 6};
  const check = (result, platform) => verifyRun(result, 'managed-browser', true, false, platform);
  for (const platform of ['windows', 'linux']) {
    assert.deepEqual(check(portable, platform), ['managed-review.png', 'managed-settings.png']);
    assert.throws(() => check(webkit, platform));
    for (const alteration of [
      {managedOnly: false}, {managedBrowser: false}, {browserSelection: true}, {workers: 1},
      {turns: 1}, {webPages: 1}, {agentBrowser: true}, {managedTrace: true}, {managedImage: true},
    ]) assert.throws(() => check({...portable, ...alteration}, platform));
  }
  assert.deepEqual(check(webkit, 'macos'), ['browser-choice', 'browser-settings', 'conversation',
    'managed-review', 'models', 'welcome'].map(name => name + '.png'));
  assert.throws(() => check(portable, 'macos'));
  assert.throws(() => check(portable, 'unsupported'));
  assert.throws(() => verifyRun({...setup, managedBrowser: true}, 'get-started', true, false, 'macos'));
});

function checkHandoff(dir, staged, put, digest, inspect) {
  const production = {...staged, desktop_sha256: digest('production'), tree_sha256: digest('production tree')};
  const runs = ['source', 'relocated'].map(layout => ({
    layout, turns: 3, messages: 6, provider_calls: 4, cell_executions: 1, rejected_duplicates: 5,
    verified_receipts: {run_settlements: 2, budget_events: 2, budget_charges: 2, tool_admissions: 1, tool_outcomes: 1},
    original_unchanged: true,
  }));
  const report = {schema: 'variant1.native-handoff.v1', staged: production, runs,
    desktop_check: 'conflicting_profiles_refused'};
  const handoff = path.join(dir, 'handoff.json');
  put('handoff', report);
  const sha256 = digest(fs.readFileSync(handoff));
  assert.deepEqual(inspect(dir, {handoff, 'handoff-sha256': sha256}).summary.handoff,
    {sha256, production_desktop_sha256: production.desktop_sha256});
  const previous = {'previous-host-sha256': digest('previous')};
  assert.throws(() => inspect(dir, previous), /Supply --handoff/);
  assert.throws(() => inspect(dir, {handoff, ...previous}), /Missing previous/);
  const prior = {host_sha256: digest('previous'), runs};
  put('handoff', {...report, previous_native: prior});
  assert.equal(inspect(dir, {handoff, ...previous}).summary.handoff.previous_host_sha256, digest('previous'));
  assert.throws(() => inspect(dir, {handoff, 'previous-host-sha256': digest('other')}), /previous native host digest/);
  const tree = digest('prior package');
  const required = {...previous, 'previous-tree-sha256': tree};
  assert.throws(() => inspect(dir, {'previous-tree-sha256': tree}), /Supply --handoff/);
  assert.throws(() => inspect(dir, {handoff, ...required}), /Missing previous package/);
  const earlierApp = {
    tree_sha256: tree, host_sha256: prior.host_sha256, worker_sha256: staged.worker_sha256,
    runs: runs.map(row => ({...row, provider_calls: 5, rollback_cell_executions: 1})),
  };
  const packaged = {...report, previous_native: prior, previous_packaged: earlierApp};
  put('handoff', packaged);
  assert.equal(inspect(dir, {handoff, ...required}).summary.handoff.previous_tree_sha256, tree);
  assert.throws(() => inspect(dir, {handoff, 'previous-tree-sha256': digest('wrong')}), /tree digest/);
  put('handoff', {...packaged, previous_native: undefined});
  assert.throws(() => inspect(dir, {handoff}), /previous native host/);
  for (const row of [null, {...earlierApp, tree_sha256: production.tree_sha256},
    {...earlierApp, host_sha256: digest('wrong')}, {...earlierApp, worker_sha256: 'wrong'},
    {...earlierApp, runs}, {...earlierApp, runs: earlierApp.runs.slice(1)},
    {...earlierApp, runs: earlierApp.runs.with(0, {...earlierApp.runs[0], rollback_cell_executions: 2})},
    {...earlierApp, runs: earlierApp.runs.with(1, {...earlierApp.runs[1], original_unchanged: false})}]) {
    put('handoff', {...packaged, previous_packaged: row});
    assert.throws(() => inspect(dir, {handoff}));
  }
  for (const bad of [null, {...prior, host_sha256: 'invalid'}, {...prior, host_sha256: staged.host_sha256},
    {...prior, host_sha256: production.desktop_sha256}, {...prior, runs: runs.slice(0, 1)},
    {...prior, runs: runs.with(0, {...runs[0], rejected_duplicates: 4})},
    {...prior, runs: runs.with(1, {...runs[1], cell_executions: 2})}]) {
    put('handoff', {...report, previous_native: bad});
    assert.throws(() => inspect(dir, {handoff}));
  }
  put('handoff', report);
  const startup = {'production-startup': true, 'production-sha256': production.desktop_sha256};
  assert.throws(() => inspect(dir, startup), /Supply --handoff/);
  assert.throws(() => inspect(dir, {handoff, ...startup}), /production launches/);
  assert.throws(() => inspect(dir, {handoff, 'production-sha256': digest('wrong')}), /desktop digest/);
  const starts = ['regular', 'trial'].flatMap(profile => [1, 2].map(launch => ({
    profile, launch, exit: launch === 1 ? 'abrupt' : 'quit',
    connected: true, scheduler_running: profile === 'regular', host_released: true,
  })));
  put('handoff', {...report, desktop_starts: starts});
  assert.equal(inspect(dir, {handoff, ...startup}).summary.handoff.production_starts, 4);
  const repeat = {handoff, ...startup, 'second-launch': true};
  assert.throws(() => inspect(dir, {'second-launch': true}), /Supply --handoff/);
  assert.throws(() => inspect(dir, repeat), /production launches/);
  const second = {forwarded: true, other_mode_refused: true, same_owner: true};
  const activated = starts.map(row => ({...row, second_launch: second}));
  put('handoff', {...report, desktop_starts: activated});
  const first = {...repeat, 'first-launch': true};
  assert.throws(() => inspect(dir, {'first-launch': true}), /Supply --handoff/);
  assert.throws(() => inspect(dir, first), /production launches/);
  const defaults = activated.concat(activated.slice(0, 2).map((row, i) => ({
    ...row, profile: 'default', previous_profiles_unchanged: true, chat: i ? 'retained' : 'created',
  })));
  put('handoff', {...report, desktop_starts: defaults});
  assert.equal(inspect(dir, first).summary.handoff.second_launches, 6);
  assert.equal(inspect(dir, {handoff}).summary.handoff.production_starts, 6);
  for (const patch of [{chat: 'created'}, {previous_profiles_unchanged: false}, {scheduler_running: false}]) {
    put('handoff', {...report, desktop_starts: defaults.with(5, {...defaults[5], ...patch})});
    assert.throws(() => inspect(dir, first), /production launches/);
    assert.throws(() => inspect(dir, {handoff}), /production launches/);
  }
  put('handoff', {...report, desktop_starts: activated});
  assert.equal(inspect(dir, repeat).summary.handoff.second_launches, 4);
  assert.equal(inspect(dir, {handoff}).summary.handoff.second_launches, 4);
  for (const bad of [undefined, null, false, {}, {...second, extra: true},
    ...Object.keys(second).map(k => ({...second, [k]: false}))]) {
    put('handoff', {...report, desktop_starts: activated.with(0, {...starts[0], second_launch: bad})});
    assert.throws(() => inspect(dir, repeat), /production launches/);
    assert.throws(() => inspect(dir, {handoff}), /production launches/);
  }
  for (const invalid of [
    [], starts.slice(0, 3), starts.toReversed(), starts.concat(starts),
    ...[{launch: 1}, {connected: false}, {scheduler_running: true}, {host_released: false},
        {extra: true}, {profile: 'regular'}, {exit: 'abrupt'}, {exit: 'unsupported'}].map(patch =>
      starts.with(3, {...starts[3], ...patch})),
  ]) {
    put('handoff', {...report, desktop_starts: invalid});
    assert.throws(() => inspect(dir, {handoff}), /production launches/);
  }
  put('handoff', report);
  assert.throws(() => inspect(dir, {'handoff-sha256': sha256}), /Supply --handoff/);
  assert.throws(() => inspect(dir, {handoff, 'handoff-sha256': digest('stale')}), /digest/);
  for (const field of ['host_sha256', 'worker_sha256', 'runtime_sha256', 'worker_contract_sha256', 'platform']) {
    put('handoff', {...report, staged: {...production, [field]: digest('other')}});
    assert.throws(() => inspect(dir, {handoff}), /builds differ/);
  }
  put('handoff', {...report, staged});
  assert.throws(() => inspect(dir, {handoff}), /distinct production/);
  put('handoff', {...report, desktop_check: undefined});
  assert.throws(() => inspect(dir, {handoff}), /desktop startup/);
  for (const invalid of [
    [runs[0]], [runs[1], runs[0]], [runs[0], {...runs[1], cell_executions: 2}],
    [{...runs[0], original_unchanged: false}, runs[1]], [runs[0], {...runs[1], verified_receipts: {}}],
    [runs[0], {...runs[1], verified_receipts: {...runs[1].verified_receipts, tool_outcomes: 0}}],
  ]) {
    put('handoff', {...report, runs: invalid});
    assert.throws(() => inspect(dir, {handoff}), /preserve/);
  }
  return {handoff, record: {...report, desktop_starts: starts}};
}

function checkBrowserPair(dir, put, inspect, handoff, record, browser) {
  const required = {handoff, 'production-browser': true, 'production-startup': true};
  put('handoff', record);
  assert.equal(inspect(dir, {handoff}).summary.handoff.production_starts, 4);
  assert.throws(() => inspect(dir, required), /Missing production browser/);
  for (const value of [null, 'a'.repeat(64), browser]) {
    const staged = {...record.staged, managed_browser_sha256: value};
    put('handoff', {...record, staged});
    if (value !== browser) {
      assert.throws(() => inspect(dir, {handoff}), /builds differ/);
      continue;
    }
    const paired = inspect(dir, required).summary.handoff;
    assert.equal(paired.production_starts, 4);
    assert.equal(paired.managed_browser_sha256, browser);
  }
}

test('a saved report is checked against its stage, ordered runs, individual records and images', t => {
  const {createHash} = require('node:crypto');
  const {inspect} = require('./verify-native-rollout');
  const {requested} = require('./test-native-rollout');
  const dir = fixture(t);
  const digest = bytes => createHash('sha256').update(bytes).digest('hex');
  const put = (name, row) => fs.writeFileSync(path.join(dir, name + '.json'), JSON.stringify(row, null, 2) + '\n');
  const hashes = Object.fromEntries(['host', 'source', 'bundled', 'worker'].map(key => [key, digest(key)]));
  const staged = {schema: 'variant1.installation-stage.v1', status: 'staged', desktop_verified: true,
    platform: 'linux', arch: 'x86_64', version: 'fixture', host_sha256: hashes.host, desktop_sha256: hashes.bundled,
    worker_sha256: hashes.worker, runtime_sha256: digest('runtime'), worker_contract_sha256: digest('contract'),
    tree_sha256: digest('tree')};
  const report = {schema: 'variant1.native-rollout.v1', hashes, staged, runs: [],
    fixture: digest(fs.readFileSync(path.join(__dirname, 'test-rust-desktop.js')))};
  const png = Buffer.alloc(4096);
  Buffer.from('89504e470d0a1a0a', 'hex').copy(png);
  const cases = {
    'get-started': {}, 'trial-profile': {trialProfile: true}, tools: {workers: 2, turns: 3, captures: 3},
    'history-pages': {historyPages: true}, 'chat-windows': {chatWindows: true}, turns: {controls: true, turns: 8},
    'credential-access': {credentialAccess: true},
    'managed-browser': {managedBrowser: true, managedOnly: true, chats: 1, turns: 0, captures: 2},
  };
  const extendedRuns = [];
  for (const bundled of [false, true]) {
    for (const key of requested(false, true)) {
      for (const abrupt of [false, true]) {
        const exit = abrupt ? 'abrupt' : 'quit';
        const name = [bundled ? 'moved' : 'source', key, exit].join('-');
        const getStarted = ['get-started', 'trial-profile'].includes(key);
        const active = !getStarted && key !== 'history-pages';
        const result = {...setup, bundled, getStarted, exit, ...(active ? {chats: 2, turns: 2, captures: 5} : {}), ...cases[key]};
        const row = {name, result, images: {}};
        fs.mkdirSync(path.join(dir, name));
        for (const file of verifyRun(result, key, bundled, abrupt, staged.platform)) {
          row.images[file] = digest(png);
          fs.writeFileSync(path.join(dir, name, file), png);
        }
        put(name, row);
        extendedRuns.push(row);
        if (key !== 'managed-browser') report.runs.push(row);
      }
    }
  }
  put('checks', report);
  put('staged', staged);
  const {summary} = inspect(dir, {target: 'linux-x86_64'});
  assert.equal(summary.runs, 28);
  assert.equal(summary.captures, 120);
  const comparison = {'compare-profiles': true};
  assert.throws(() => inspect(dir, comparison), /Missing profile comparison/);
  put('checks', {...report, compare_profiles: 'true'});
  assert.throws(() => inspect(dir));
  put('checks', {...report, compare_profiles: true});
  assert.throws(() => inspect(dir), /Incomplete run list/);
  const combined = {...report, compare_profiles: true, runs: []};
  for (const moved of [false, true]) {
    combined.runs.push(...report.runs.filter(row => row.result.bundled === moved));
    const name = (moved ? 'moved' : 'source') + '-compare-profiles-quit';
    const row = {name, result: offline(moved), images: {}};
    fs.mkdirSync(path.join(dir, name));
    for (const file of ['comparison-form.png', 'comparison-report.png']) {
      row.images[file] = digest(png);
      fs.writeFileSync(path.join(dir, name, file), png);
    }
    put(name, row);
    combined.runs.push(row);
  }
  put('checks', combined);
  const verified = inspect(dir, comparison).summary;
  assert.equal(verified.runs, 30);
  assert.equal(verified.captures, 124);
  const artifacts = {...comparison, 'verify-artifacts': true};
  assert.throws(() => inspect(dir, artifacts), /Missing file verification/);
  assert.throws(() => inspect(dir, {'verify-artifacts': true}), /--compare-profiles/);
  for (const patch of [
    {verify_artifacts: 1}, {verify_artifacts: false}, {verify_artifacts: true, compare_profiles: undefined},
    {verify_artifacts: true},
  ]) {
    put('checks', {...combined, ...patch});
    assert.throws(() => inspect(dir));
  }
  const files = {...combined, verify_artifacts: true, runs: []};
  for (const bundled of [false, true]) {
    files.runs.push(...combined.runs.filter(row => row.result.bundled === bundled));
    const name = (bundled ? 'moved' : 'source') + '-verify-artifacts-quit';
    const row = {name, result: verifiedFiles(bundled), images: {}};
    fs.mkdirSync(path.join(dir, name));
    for (const file of verifyRun(row.result, 'verify-artifacts', bundled, false)) {
      row.images[file] = digest(png);
      fs.writeFileSync(path.join(dir, name, file), png);
    }
    put(name, row);
    files.runs.push(row);
  }
  put('checks', files);
  const fileCheck = inspect(dir, artifacts).summary;
  assert.equal(fileCheck.runs, 32);
  assert.equal(fileCheck.captures, 132);
  fs.appendFileSync(path.join(dir, files.runs.at(-1).name, 'comparison-jobs.png'), 'changed');
  assert.throws(() => inspect(dir), /Capture digest mismatch/);
  put('checks', combined);
  const moved = combined.runs.at(-1);
  put(moved.name, {...moved, result: {...moved.result, profilesUnchanged: false}});
  assert.throws(() => inspect(dir), /Run record mismatch/);
  put(moved.name, moved);
  const reportImage = path.join(dir, moved.name, 'comparison-report.png');
  fs.appendFileSync(reportImage, 'changed');
  assert.throws(() => inspect(dir), /Capture digest mismatch/);
  fs.writeFileSync(reportImage, png);
  put('checks', report);
  const windows = {...staged, platform: 'windows'};
  put('staged', windows);
  put('checks', {...report, staged: windows});
  checkHandoff(dir, windows, put, digest, inspect);
  put('staged', staged);
  put('checks', report);
  const {handoff, record} = checkHandoff(dir, staged, put, digest, inspect);
  assert.throws(() => inspect(dir, {'production-browser': true}), /Supply --handoff/);
  assert.throws(() => inspect(dir, {target: 'windows-x86_64'}), /target mismatch/);
  assert.throws(() => inspect(dir, {sha256: digest('stale')}), /digest/);
  assert.throws(() => inspect(dir, {settings: true}), /Missing settings/);
  assert.throws(() => inspect(dir, {'managed-browser': true}), /Missing managed browser/);
  assert.throws(() => inspect(dir, {'project-files': true}), /Missing project file/);
  put('checks', {...report, project_files: true});
  assert.throws(() => inspect(dir), /Incomplete run list/);
  put('checks', {...report, project_files: 'yes'});
  assert.throws(() => inspect(dir));
  put('checks', {...report, managed_browser: true});
  assert.throws(() => inspect(dir));
  const extended = {...staged, managed_browser_sha256: digest('pinned-browser')};
  put('staged', extended);
  put('checks', {...report, staged: extended});
  assert.throws(() => inspect(dir));
  put('checks', {...report, staged: extended, managed_browser: true});
  assert.throws(() => inspect(dir), /Incomplete run list/);
  put('checks', {...report, staged: extended, managed_browser: true, runs: extendedRuns});
  checkBrowserPair(dir, put, inspect, handoff, record, extended.managed_browser_sha256);
  put('staged', staged);
  put('checks', report);
  assert.throws(() => inspect(dir, {handoff}), /builds differ/);
  put('checks', {...report, runs: [report.runs[1], ...report.runs.slice(1)]});
  assert.throws(() => inspect(dir), /misordered/);
  put('checks', report);
  put('staged', {...staged, version: 'changed'});
  assert.throws(() => inspect(dir), /Staging record/);
  put('staged', staged);
  const first = report.runs[0];
  put(first.name, {...first, name: '../other'});
  assert.throws(() => inspect(dir), /Run record/);
  put(first.name, first);
  png[63] = 1;
  fs.writeFileSync(path.join(dir, first.name, 'diagnostics.png'), png);
  assert.throws(() => inspect(dir), /Capture digest/);
});
