'use strict';

const assert = require('node:assert/strict');
const childProcess = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const {findPython, supportedPython} = require('../dev/setup-python');

const root = path.join(os.tmpdir(), 'variant-setup-test');
const managedPython = path.join(root, 'managed python', 'python3.13');
const nativeMachine = {x64: 'x86_64', arm64: 'aarch64'}[process.arch] || process.arch;
const compatible = {status: 0, stdout: `cpython 3.13 ${nativeMachine} 8\n`};
const unavailable = {status: null, error: new Error('ENOENT')};

test('npm setup commands select the minimal worker and full development environments', () => {
  const {scripts} = require('../../package.json');
  assert.equal(scripts['setup:worker'], 'node scripts/dev/setup-worker.js --native');
  assert.equal(scripts['setup:dev'], 'node scripts/dev/setup-worker.js');
});

test('source setup can find and verify an installed uv interpreter when PATH shims fail', t => {
  const queried = [];
  t.mock.method(childProcess, 'spawnSync', (command, args, options) => {
    queried.push(command);
    if (command === 'uv') {
      assert.deepEqual(args.slice(0, 2), ['python', 'find']);
      for (const option of ['--system', '--managed-python', '--no-python-downloads', '--offline', 'cpython@3.13']) {
        assert.ok(args.includes(option), option);
      }
      assert.equal(options.cwd, root);
      return {status: 0, stdout: `${managedPython}\r\n`};
    }
    if (command === managedPython) return compatible;
    return unavailable;
  });
  assert.deepEqual(findPython(root), [managedPython]);
  assert.ok(queried.indexOf('python3.13') < queried.indexOf('uv'));
  assert.deepEqual(queried.slice(-2), ['uv', managedPython]);
});

test('existing interpreter choices take priority over uv', t => {
  const previous = process.env.VARIANT1_PYTHON;
  t.after(() => {
    if (previous === undefined) delete process.env.VARIANT1_PYTHON;
    else process.env.VARIANT1_PYTHON = previous;
  });
  process.env.VARIANT1_PYTHON = path.join(root, 'override');
  const queried = [];
  t.mock.method(childProcess, 'spawnSync', command => {
    queried.push(command);
    return compatible;
  });
  assert.deepEqual(findPython(root), [process.env.VARIANT1_PYTHON]);
  delete process.env.VARIANT1_PYTHON;
  const direct = process.platform === 'win32' ? ['py', '-3.13'] : ['python3.13'];
  assert.deepEqual(findPython(root), direct);
  assert.deepEqual(queried, [path.join(root, 'override'), direct[0]]);
});

test('an unavailable uv or an unusable managed interpreter produces setup guidance', t => {
  let discovery;
  t.mock.method(childProcess, 'spawnSync', command => {
    if (command === 'uv') return discovery;
    if (command === managedPython) return {status: 0, stdout: `cpython 3.14 ${nativeMachine} 8\n`};
    return unavailable;
  });
  for (discovery of [unavailable, {status: 0, stdout: 'python3.13'}, {status: 0, stdout: managedPython}]) {
    assert.throws(() => findPython(root), /Set VARIANT1_PYTHON to a CPython 3.13 executable/);
  }
});

test('a bundled interpreter still takes priority when PATH candidates fail', t => {
  const checkout = fs.mkdtempSync(path.join(os.tmpdir(), 'variant-bundled-python-'));
  t.after(() => fs.rmSync(checkout, {recursive: true, force: true}));
  const install = path.join(checkout, 'runtimes', 'python', '3.13.7');
  fs.mkdirSync(install, {recursive: true});
  const executable = path.join(install, process.platform === 'win32' ? 'python.exe' : 'bin/python3.13');
  t.mock.method(childProcess, 'spawnSync', command => {
    assert.notEqual(command, 'uv');
    return command === executable ? compatible : unavailable;
  });
  assert.deepEqual(findPython(checkout), [executable]);
});

test('interpreter probes require compatible CPython, version, and architecture', t => {
  let output;
  t.mock.method(childProcess, 'spawnSync', () => ({status: 0, stdout: output}));
  const machines = {x64: ['x86_64', 'win-amd64'], arm64: ['aarch64', 'arm64', 'win-arm64']};
  for (const machine of machines[process.arch] || [nativeMachine]) {
    output = `cpython 3.13 ${machine} 8`;
    assert.equal(supportedPython('python'), true, output);
  }
  const invalid = [`pypy 3.13 ${nativeMachine} 8`, `cpython 3.14 ${nativeMachine} 8`, 'cpython 3.13 other 8'];
  if (machines[process.arch]) invalid.push(`cpython 3.13 ${nativeMachine} 4`);
  for (output of invalid) assert.equal(supportedPython('python'), false, output);
});

test('native setup creates only the pinned worker environment and checks its data imports', t => {
  const {setup} = require('../dev/setup-worker');
  const calls = [];
  const venv = path.join('worker', '.venv');
  const python = path.resolve(__dirname, '..', '..', venv, process.platform === 'win32' ? 'Scripts/python.exe' : 'bin/python');
  t.mock.method(fs, 'existsSync', () => false);
  t.mock.method(childProcess, 'spawnSync', () => compatible);
  t.mock.method(childProcess, 'execFileSync', (cmd, args) => calls.push([cmd, ...args]));
  setup(['--native'], {});
  assert.deepEqual(calls[0].slice(-3), ['-m', 'venv', venv]);
  assert.deepEqual(calls.slice(1), [
    [python, '-I', '-m', 'pip', 'install', '-r', path.join('worker', 'requirements-native-source.txt')],
    [python, '-I', '-m', 'pip', 'check'],
    [python, '-I', '-B', path.join('scripts', 'ci', 'verify-worker-data.py')],
  ]);
});

test('a missing separator or worker setup error cannot trigger the full installation', t => {
  const {setup} = require('../dev/setup-worker');
  const commands = [];
  t.mock.method(fs, 'existsSync', () => true);
  t.mock.method(childProcess, 'spawnSync', () => compatible);
  t.mock.method(childProcess, 'execFileSync', (_, args) => {
    commands.push(args);
    throw new Error('worker install unavailable');
  });
  assert.throws(() => setup([], {NPM_CONFIG_NATIVE: 'true'}), /npm run setup:worker.+npm run setup:dev/);
  assert.throws(() => setup(['--native=yes'], {}), /npm run setup:worker.+npm run setup:dev/);
  assert.throws(() => setup(['--native', '--native'], {}), /npm run setup:worker.+npm run setup:dev/);
  assert.equal(commands.length, 0);
  assert.throws(() => setup(['--native'], {}), /worker install unavailable/);
  assert.equal(commands.length, 1);
  assert.equal(commands[0].at(-1), path.join('worker', 'requirements-native-source.txt'));
});

test('full setup checks the worker environment and installs Chromium and the desktop driver', t => {
  const {setup} = require('../dev/setup-worker');
  const calls = [];
  t.mock.method(fs, 'existsSync', () => true);
  t.mock.method(fs, 'mkdirSync', () => {});
  t.mock.method(childProcess, 'spawnSync', () => compatible);
  t.mock.method(childProcess, 'execFileSync', (_, args) => calls.push(args));
  setup([], {});
  const deps = calls.find(args => args.includes('-r'));
  assert.match(path.basename(deps.at(-1)), /^requirements(?:-linux-x86_64|-macos-arm64)?\.(?:lock|txt)$/);
  const verify = ['-I', '-B', path.join('scripts', 'ci', 'verify-worker-data.py')];
  assert.deepEqual(calls.filter(args => args.includes(verify.at(-1))), [verify]);
  assert.deepEqual(calls.slice(calls.indexOf(deps) + 1, -1), [
    ['-I', '-m', 'pip', 'check'],
    verify,
    ['-m', 'playwright', 'install', 'chromium'],
  ]);
  assert.deepEqual(calls.at(-1), [path.join('scripts', 'driver', 'install-cua-driver.js')]);
});
