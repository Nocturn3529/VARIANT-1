'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {spawnSync} = require('node:child_process');
const {launchPlan} = require('./start-desktop');
const {scripts} = require('../package.json');

const profile = path.resolve('copy of profile & project');
const plan = (...args) => launchPlan(args, {});

assert.deepEqual(plan('.', '--debug'), {kind: 'electron', build: false, args: ['.', '--debug']});
for (const [script, flag] of [['start', '--start'], ['dev', '--dev']]) {
  assert.equal(scripts[script], 'node scripts/start-desktop.js ' + flag);
  const flags = flag === '--dev' ? ['--enable-logging'] : [];
  assert.deepEqual(plan(flag, '--extra'), {kind: 'electron', build: true, args: ['.', ...flags, '--extra']});
  assert.deepEqual(plan(flag, '--native'), {kind: 'native', args: ['native']});
  for (const selector of ['--profile-dir', '--trial-profile']) {
    const args = ['--check', '--release', selector, profile];
    assert.deepEqual(plan(flag, '--native', ...args), {kind: 'native', args: ['native', ...args]});
  }
  for (const args of [
    ['--native=yes'], ['--extra', '--native'], ['--check'], ['--trial-profile', profile],
    ['--native', '--stage'], ['--native', '--profile-dir'], ['--native', '--profile-dir', 'relative'],
    ['--native', '--native'], ['--native', '--release', '--release'],
    ['--native', '--trial-profile', profile, '--profile-dir', profile],
  ]) {
    assert.throws(() => plan(flag, ...args), /npm start -- --native/);
  }
  assert.throws(() => launchPlan([flag], {npm_config_native: 'true'}), /npm start -- --native/);
}

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'desktop launcher '));
try {
  const src = path.join(root, 'scripts');
  const entry = path.join(src, 'start-desktop.js');
  fs.mkdirSync(src);
  fs.copyFileSync(require.resolve('./start-desktop'), entry);
  fs.writeFileSync(path.join(root, 'package.json'), '{}');
  fs.writeFileSync(path.join(src, 'build-deck.js'), 'console.error("building deck"); process.exit(42);');
  const run = (...args) => spawnSync(process.execPath, [entry, ...args], {
    cwd: os.tmpdir(), env: {PATH: root, SystemRoot: process.env.SystemRoot},
    encoding: 'utf8', timeout: 10000,
  });
  const missing = run('--start', '--native', '--check');
  assert.equal(missing.status, 1, missing.stderr);
  assert.match(missing.stderr, /Cargo is unavailable/);
  assert.doesNotMatch(missing.stderr, /building deck|Cannot find module/);
  if (process.platform !== 'win32') {
    fs.writeFileSync(path.join(root, 'cargo'), '#!/bin/sh\nprintf "%s\\n" "$@"\nexit 19\n', {mode: 0o700});
    const failed = run('--dev', '--native', '--trial-profile', profile);
    assert.equal(failed.status, 19, failed.stderr);
    assert.deepEqual(failed.stdout.trim().split('\n'), ['native', '--trial-profile', profile]);
    assert.doesNotMatch(failed.stderr, /building deck|Cannot find module/);
  }
  const legacy = run('--start');
  assert.notEqual(legacy.status, 0);
  assert.match(legacy.stderr, /building deck/);
  assert.doesNotMatch(legacy.stderr, /Cannot find module/);
} finally {
  fs.rmSync(root, {recursive: true, force: true});
}
console.log('Desktop launch selection passed.');
