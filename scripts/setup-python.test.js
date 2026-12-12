'use strict';

const assert = require('node:assert/strict');
const childProcess = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const {findPython, supportedPython} = require('./setup-python');

const root = path.join(os.tmpdir(), 'variant-setup-test');
const managedPython = path.join(root, 'managed python', 'python3.13');
const nativeMachine = {x64: 'x86_64', arm64: 'aarch64'}[process.arch] || process.arch;
const compatible = {status: 0, stdout: `cpython 3.13 ${nativeMachine} 8\n`};
const unavailable = {status: null, error: new Error('ENOENT')};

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
