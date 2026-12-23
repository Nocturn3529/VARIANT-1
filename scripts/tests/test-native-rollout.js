'use strict';

const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const {createHash} = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {parseArgs} = require('node:util');

const root = path.resolve(__dirname, '..', '..');
const runner = path.join(__dirname, 'test-rust-desktop.js');
const conversation = ['welcome', 'models', 'conversation'];
const guide = {images: ['setup-welcome', 'get-started', 'empty-picker', 'diagnostics']};
const scenarios = {
  'get-started': guide,
  'trial-profile': guide,
  tools: {chat: true, turns: 3, workers: 2, images: conversation},
  'history-pages': {images: ['earlier', 'history-window', 'match', 'oldest']},
  'chat-windows': {chat: true, images: [...conversation, 'chat-window', 'window-owner']},
  turns: {chat: true, turns: 8, images: [...conversation, 'goal', 'queue']},
  'credential-access': {chat: true, images: [...conversation, 'access-review', 'access-saved']},
};
const settings = {
  'checkpoint-restore': {
    field: 'checkpointRestore', turns: 2, workers: 1,
    images: ['checkpoint', 'checkpoint-review', 'checkpoint-result', 'python-close-review'],
  },
  'external-context': {
    field: 'externalContext', images: ['context-capture', 'context-read', 'context-search', 'context-entry'],
  },
  'local-models': {
    field: 'localModels', chat: true,
    images: [...conversation, 'local-models', 'startup-review', 'load-model'],
  },
  'plugin-review': {
    field: 'pluginReview', images: ['plugins', 'plugin-enable', 'plugin-folder', 'plugin-install'],
  },
  'model-library': {field: 'modelLibrary', images: ['hub-search', 'hub-files', 'hub-review', 'hub-cancel']},
  'model-removal': {field: 'modelRemoval', images: ['managed-model', 'removal-review']},
  'search-settings': {field: 'searchSettings', images: ['search-choices', 'search-provider', 'search-disable', 'search-saved']},
  'messaging': {
    field: 'messaging', chat: true, images: [...conversation, 'messaging', 'pairing-review', 'policy-review', 'sender-rules'],
  },
  'voice-settings': {
    field: 'voiceSettings', chat: true, images: [...conversation, 'voice', 'voice-review', 'speech-keys', 'service-keys'],
    source: ['speech-key-review', 'service-key-review'],
  },
};
const inputs = ['source', 'bundled', 'host', 'worker'];
const desktopName = process.platform === 'win32' ? 'variant1-desktop.exe' : 'variant1-desktop';

function digest(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

function binaries(options) {
  const hashes = {};
  for (const key of inputs) {
    const file = options[key];
    assert.ok(fs.lstatSync(file).isFile(), 'Expected an executable file for --' + key);
    fs.accessSync(file, fs.constants.X_OK);
    const bytes = fs.readFileSync(file);
    if (key === 'source' || key === 'bundled') {
      assert.ok(bytes.includes('VARIANT1_NATIVE_SETUP'), 'Build --' + key + ' with the smoke feature');
      assert.equal(bytes.includes('variant1-worker') && bytes.includes('variant1-host'), key === 'bundled',
        'Check the bundled feature on --' + key);
    }
    hashes[key] = digest(bytes);
  }
  assert.equal(new Set(Object.values(hashes)).size, inputs.length, 'Provide four distinct builds');
  return hashes;
}

function environment() {
  const env = {};
  for (const key of [
    'PATH', 'PATHEXT', 'SYSTEMROOT', 'COMSPEC', 'WINDIR', 'TEMP', 'TMP', 'TMPDIR', 'LANG', 'LC_ALL',
    'DISPLAY', 'WAYLAND_DISPLAY', 'XAUTHORITY', 'XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS',
  ]) {
    if (process.env[key]) env[key] = process.env[key];
  }
  if (process.platform === 'linux' && env.DISPLAY && !env.XAUTHORITY) {
    const authority = path.join(os.homedir(), '.Xauthority');
    if (fs.existsSync(authority)) env.XAUTHORITY = authority;
  }
  return env;
}

function invoke(program, args, env) {
  const output = execFileSync(program, args, {
    cwd: root, env, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], windowsHide: true,
  });
  return JSON.parse(output);
}

function requested(settingsEnabled, managedBrowser, projectFiles) {
  const names = Object.keys(scenarios);
  if (settingsEnabled) names.push(...Object.keys(settings));
  if (managedBrowser) names.push('managed-browser');
  if (projectFiles) names.push('files');
  return names;
}

function comparison(scenario) {
  return scenario === 'compare-profiles' || scenario === 'verify-artifacts';
}

function runPlan(report, bundled) {
  const steps = requested(report.settings, report.managed_browser, report.project_files);
  if (report.compare_profiles) steps.push('compare-profiles');
  if (report.verify_artifacts) {
    assert.equal(report.compare_profiles, true, 'File checks require profile comparison');
    steps.push('verify-artifacts');
  }
  return steps.flatMap(scenario => {
    const exits = comparison(scenario) ? [false] : [false, true];
    return exits.map(abrupt => ({
      name: [bundled ? 'moved' : 'source', scenario, abrupt ? 'abrupt' : 'quit'].join('-'),
      bundled, scenario, abrupt,
    }));
  });
}

function browserChecks(platform) {
  if (platform === 'macos') {
    return {chat: true, turns: 3, workers: 2, images: [
      ...conversation, 'browser-choice', 'browser-settings', 'managed-review',
    ]};
  }
  assert.ok(platform === 'linux' || platform === 'windows', 'Unknown browser test platform');
  return {images: ['managed-settings', 'managed-review']};
}

function fileChecks(platform) {
  assert.ok(['macos', 'linux', 'windows'].includes(platform), 'Unknown project test platform');
  return {chat: true, images: [...conversation, 'files', 'conflict']};
}

function verifyRun(result, scenario, bundled, abrupt, platform) {
  if (comparison(scenario)) {
    const verified = scenario === 'verify-artifacts';
    const images = ['comparison-form.png', 'comparison-report.png'];
    if (verified) images.push('comparison-files.png', 'comparison-jobs.png');
    assert.equal(abrupt, false);
    assert.deepEqual(result, {
      host: 'rust', service: 'offline', bundled, compareProfiles: true, profilesUnchanged: true,
      extendedBranches: 1, retainedTurns: 1, extraTurns: 1, chats: 0, turns: 0, workers: 0, webPages: 0,
      ...(verified ? {
        verifyArtifacts: true, originalFiles: 1, trialFiles: 2, originalBytes: 13, trialBytes: 13,
        retainedGrants: 1, extraGrants: 1, resumedAutomations: 1,
      } : {}),
      captures: images.length, relaunched: false, exit: 'quit',
    });
    return images.sort();
  }
  const files = scenario === 'files';
  assert.equal(result.files === undefined ? false : result.files, files);
  if (files || result.filesReadOnly !== undefined) assert.equal(result.filesReadOnly, false);
  const browser = scenario === 'managed-browser';
  assert.ok(files || browser || Object.hasOwn(scenarios, scenario) || Object.hasOwn(settings, scenario));
  assert.equal(result.host, 'rust');
  assert.equal(result.service, 'native');
  assert.equal(result.adapters, 0);
  assert.equal(result.bundled, bundled);
  assert.equal(result.relaunched, true);
  assert.equal(result.exit, abrupt ? 'abrupt' : 'quit');
  assert.equal(result.trialProfile, scenario === 'trial-profile');
  assert.equal(result.historyPages, scenario === 'history-pages');
  assert.equal(result.getStarted, scenario === 'get-started' || result.trialProfile);
  assert.equal(result.controls, scenario === 'turns');
  assert.equal(result.chatWindows, scenario === 'chat-windows');
  assert.equal(result.credentialAccess, scenario === 'credential-access');
  assert.equal(result.managedBrowser ?? false, browser);
  assert.equal(result.managedOnly ?? false, browser && platform !== 'macos');
  assert.equal(result.browserSelection ?? false, browser && platform === 'macos');
  for (const key of ['agentBrowser', 'managedImage', 'managedTrace']) {
    assert.equal(result[key] ?? false, false);
  }
  for (const [name, {field}] of Object.entries(settings)) {
    assert.equal(result[field] ?? false, scenario === name);
  }
  const expectedRun = files ? fileChecks(platform)
    : browser ? browserChecks(platform) : settings[scenario] || scenarios[scenario];
  const {images, source = [], chat, turns = chat ? 2 : 0, workers = 0} = expectedRun;
  assert.equal(result.chats, chat ? 2 : 1);
  assert.equal(result.turns, turns);
  assert.equal(result.webPages, 0);
  assert.equal(result.workers, workers);
  const expected = [...images, ...(bundled ? [] : source)].map(name => name + '.png').sort();
  assert.equal(result.captures, expected.length);
  return expected;
}

function screenshots(directory, count, expected) {
  assert.ok(fs.lstatSync(directory).isDirectory(), 'Expected a capture directory');
  const names = fs.readdirSync(directory).sort();
  assert.equal(names.length, count, 'Capture count mismatch');
  if (expected) assert.deepEqual(names, expected, 'Named captures do not match the requested scenario');
  assert.ok(count > 0);
  return Object.fromEntries(names.map(name => {
    const file = path.join(directory, name);
    const info = fs.lstatSync(file);
    assert.ok(name.endsWith('.png') && info.isFile() && info.nlink === 1 && info.size <= 64 * 1024 * 1024);
    const bytes = fs.readFileSync(file);
    assert.ok(bytes.length > 4000 && bytes.subarray(0, 8).toString('hex') === '89504e470d0a1a0a');
    return [name, digest(bytes)];
  }));
}

function decode(out, runs, staged) {
  const python = path.join(root, 'worker', '.venv', process.platform === 'win32' ? 'Scripts/python.exe' : 'bin/python');
  const files = {};
  for (const run of runs) {
    for (const [name, sha] of Object.entries(run.images)) files[path.join(run.name, name)] = sha;
  }
  execFileSync(python, ['-I', '-B', '-c', `
import hashlib, io, json, pathlib, runpy, sys
from PIL import Image

files, stage = json.load(sys.stdin)
worker_dir = pathlib.Path(sys.argv[1])
identity = runpy.run_path(str(worker_dir / "worker_bundle.py"))["source_identity"](worker_dir)
if stage["version"] != identity["version"] or stage["worker_contract_sha256"] != identity["contract_sha256"]:
    raise ValueError("The application version or worker inputs differ from the staged build")
for name, expected in files.items():
    data = pathlib.Path(name).read_bytes()
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError(f'Capture changed: {name}')
    with Image.open(io.BytesIO(data), formats=['PNG']) as image:
        image.verify()
    with Image.open(io.BytesIO(data), formats=['PNG']) as image:
        image.load()
`, path.join(root, 'worker')], {cwd: out, env: environment(), input: JSON.stringify([files, staged]), windowsHide: true});
}

function save(file, data) {
  fs.writeFileSync(file, JSON.stringify(data, null, 2) + '\n', {flag: 'wx', mode: 0o600});
}

function exercise(options, report, desktop, bundled) {
  for (const {name, scenario, abrupt} of runPlan(report, bundled)) {
    process.stderr.write(name + '\n');
    const directory = path.join(options.out, name);
    const args = [runner, '--' + scenario, '--captures', directory];
    if (scenario === 'verify-artifacts') args.push('--compare-profiles');
    if (!comparison(scenario)) args.push('--relaunch');
    if (bundled) args.push('--bundled');
    if (abrupt) args.push('--abrupt');
    const env = {...environment(), VARIANT1_NATIVE_BINARY: desktop};
    if (scenario === 'local-models') {
      const compiler = ['RUSTC', 'CARGO_HOME', 'RUSTUP_HOME', 'RUSTUP_TOOLCHAIN'];
      if (process.platform === 'win32') compiler.push('LIB');
      for (const key of compiler) {
        if (process.env[key]) env[key] = process.env[key];
      }
    }
    if (!bundled) {
      env.VARIANT1_RUST_HOST = options.host;
      if (!comparison(scenario)) {
        env.VARIANT1_RUST_HOST_MODE = scenario === 'trial-profile' ? 'native-trial' : 'native';
      }
    }
    const result = invoke(process.execPath, args, env);
    const expected = verifyRun(result, scenario, bundled, abrupt, report.staged.platform);
    const images = screenshots(directory, result.captures, expected);
    const row = {name, result, images};
    save(directory + '.json', row);
    report.runs.push(row);
  }
}

function managedBrowserArgs(options) {
  const source = options['managed-browser-from'];
  if (source !== undefined) {
    assert.ok(options['managed-browser'], 'Use --managed-browser-from with --managed-browser');
    assert.ok(path.isAbsolute(source), 'Supply an absolute path for --managed-browser-from');
  }
  return options['managed-browser'] ? ['--managed-browser-from', source ?? root] : [];
}

function run(options) {
  if (options['verify-artifacts']) assert.ok(options['compare-profiles'], 'Use --verify-artifacts with --compare-profiles');
  const browserArgs = managedBrowserArgs(options);
  const {out, host, worker, bundled, source} = options;
  for (const key of [...inputs, 'out']) {
    assert.ok(options[key] && path.isAbsolute(options[key]), 'Supply an absolute path for --' + key);
  }
  const hashes = binaries(options);
  const fixture = digest(fs.readFileSync(runner));
  fs.mkdirSync(out, {mode: 0o700});
  const record = path.join(out, 'staged.json');
  const temp = fs.mkdtempSync(path.join(out, 'package-'));
  const suffix = process.platform === 'darwin' ? '.app' : '';
  const before = path.join(temp, 'Original' + suffix);
  const after = path.join(temp, 'Moved app Ω' + suffix);
  let report;
  try {
    const staged = invoke(host, [
      '--stage-installation', '--desktop', bundled, '--worker', worker, '--out', before,
      ...browserArgs,
    ], environment());
    assert.equal(staged.schema, 'variant1.installation-stage.v1');
    assert.equal(staged.status, 'staged');
    assert.equal(staged.host_sha256, hashes.host);
    assert.equal(staged.desktop_sha256, hashes.bundled);
    assert.equal(staged.worker_sha256, hashes.worker);
    if (options['managed-browser']) {
      assert.match(staged.managed_browser_sha256, /^[0-9a-f]{64}$/);
    } else {
      assert.equal(staged.managed_browser_sha256, undefined);
    }
    save(record, staged);
    fs.renameSync(before, after);
    function verify() {
      const fresh = invoke(host, ['--verify-installation', after, '--record', record], environment());
      assert.deepEqual(fresh, {...staged, schema: 'variant1.installation-verification.v1', status: 'ok'});
    }
    verify();
    report = {schema: 'variant1.native-rollout.v1', hashes, fixture, staged, runs: []};
    if (options.settings) report.settings = true;
    if (options['managed-browser']) report.managed_browser = true;
    if (options['project-files']) report.project_files = true;
    if (options['compare-profiles']) report.compare_profiles = true;
    if (options['verify-artifacts']) report.verify_artifacts = true;
    exercise(options, report, source, false);
    const moved = process.platform === 'darwin'
      ? path.join(after, 'Contents', 'MacOS', desktopName) : path.join(after, desktopName);
    exercise(options, report, moved, true);
    verify();
    assert.deepEqual(binaries(options), hashes);
    assert.equal(digest(fs.readFileSync(runner)), fixture);
    decode(out, report.runs, staged);
  } finally {
    fs.rmSync(temp, {recursive: true, force: true, maxRetries: 3});
  }
  save(path.join(out, 'checks.json'), report);
  const captures = report.runs.reduce((sum, run) => sum + run.result.captures, 0);
  console.log(JSON.stringify({runs: report.runs.length, captures}));
}

if (require.main === module) {
  const options = Object.fromEntries([...inputs, 'out'].map(key => [key, {type: 'string'}]));
  options.settings = {type: 'boolean'};
  options['managed-browser'] = {type: 'boolean'};
  options['managed-browser-from'] = {type: 'string'};
  options['project-files'] = {type: 'boolean'};
  options['compare-profiles'] = {type: 'boolean'};
  options['verify-artifacts'] = {type: 'boolean'};
  run(parseArgs({options}).values);
}

module.exports = {decode, managedBrowserArgs, requested, run, runPlan, screenshots, verifyRun};
