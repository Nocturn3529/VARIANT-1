'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {spawnSync} = require('node:child_process');
const {launchPlan} = require('../dev/start-desktop');
const {scripts} = require('../../package.json');

const profile = path.resolve('copy of profile & project');
const plan = (...args) => launchPlan(args, {});
const reserved = [
  '--check', '--release', '--profile-dir', '--trial-profile', '--compare-profiles', '--compare_profiles', '-Compare-Profiles', '--Native', '--trail-profile', '--Trial-profile', '--trial_profile', '-trial-profile',
  '--profile_dir', '--check-profile', '--copy-profile', '--check-electron-profile',
  '--copy-electron-profile', '--check-development-profile', '--copy-development-profile',
  '--verify-upgrade', '--verify-artifacts', '--verify-model-key', '--verify-copy', '--verify-history',
  '--stage', '--archive-macos', '--managed-browser', '--desktop-driver',
  '--stage-installation', '--managed-browser-from', '--desktop-driver-from',
  '--check-installation', '--verify-installation', '--desktop-sha256',
];

assert.deepEqual(plan(), {kind: 'native', args: ['native']});
assert.throws(() => plan('.', '--debug'), /retired/);
for (const option of ['--electron', '--adapter', '--python', '--legacy', '--electron=yes', '-Electron']) {
  assert.throws(() => plan(option), /retired/);
  assert.throws(() => plan('--native', option), /retired/);
}
for (const [script, flag] of [['start', '--start'], ['dev', '--dev']]) {
  assert.equal(scripts[script], 'node scripts/dev/start-desktop.js ' + flag);
  assert.deepEqual(plan(flag), {kind: 'native', args: ['native']});
  for (const legacy of ['--electron', '--adapter', '--python', '--legacy']) {
    assert.throws(() => plan(flag, legacy), /retired/);
    assert.throws(() => launchPlan([flag], {['npm_config_' + legacy.slice(2)]: 'true'}), /retired/);
  }
  for (const mode of ['adapter', 'python', 'unknown', 'native-trial']) {
    assert.throws(() => launchPlan([flag], {VARIANT1_RUST_HOST_MODE: mode}), /Unset VARIANT1_RUST_HOST_MODE/);
  }
  assert.deepEqual(launchPlan([flag], {VARIANT1_RUST_HOST_MODE:'native'}), plan(flag));
  assert.deepEqual(launchPlan([flag, '--trial-profile', profile], {VARIANT1_RUST_HOST_MODE:'native-trial'}),
    plan(flag, '--trial-profile', profile));
  for (const arg of [
    '--user-data-dir=/tmp/example', '--profile-directory=Default', '--native-window-open', 'trial-profile.txt',
    '--stage-name=dev', '--stage-installation-log', '--managed-browser-from-disk',
    '--desktop-driver-from-log', '--worker', '--record', '--desktop-driver-log', 'verify-artifacts.txt',
  ]) {
    assert.throws(() => plan(flag, arg), /npm start/);
    assert.throws(() => plan(flag, '--electron', arg), /retired/);
  }
  for (const arg of reserved) {
    assert.throws(() => plan(flag, '--electron', arg, profile), /npm start --/);
    assert.throws(() => plan(flag, '--electron', '--extra', arg + '=' + profile), /npm start --/);
    const key = 'npm_config_' + arg.replace(/^-+/, '').replaceAll('-', '_');
    assert.throws(() => launchPlan([flag], {[key]: profile}), /npm start --/);
  }
  assert.deepEqual(plan(flag, '--native'), {kind: 'native', args: ['native']});
  for (const args of [['--check'], ['--release'], ['--compare-profiles'], ['--release', '--compare-profiles']]) {
    assert.deepEqual(plan(flag, ...args), {kind: 'native', args: ['native', ...args]});
    assert.deepEqual(plan(flag, '--native', ...args), {kind: 'native', args: ['native', ...args]});
  }
  for (const selector of ['--profile-dir', '--trial-profile']) {
    const args = ['--check', '--release', selector, profile];
    assert.deepEqual(plan(flag, ...args), {kind: 'native', args: ['native', ...args]});
    assert.deepEqual(plan(flag, '--native', ...args), {kind: 'native', args: ['native', ...args]});
  }
  for (const args of [
    ['--native', '--compare-profiles', '--check'], ['--native', '--compare-profiles', profile],
    ['--native', '--compare-profiles', '--compare-profiles'],
    ['--native', '--compare-profiles', '--profile-dir', profile],
    ['--native', '--trial-profile', profile, '--compare-profiles'],
    ['--native=yes'], ['--extra', '--native'], ['--native', '--electron'], ['--electron', '--native'],
    ['--electron', '--electron'], ['--electron=true'], ['--native', '--check', '--electron'],
    ['--check', '--compare-profiles'], ['--profile-dir', 'relative'], ['--trial-profile'],
    ['--release', '--release'], ['--profile-dir', profile, '--trial-profile', profile],
    ['--stage', profile, '--worker', profile], ['--VERIFY_ARTIFACTS'], ['--native', '--verify-artifacts'],
    ['--native', '--stage'], ['--native', '--profile-dir'], ['--native', '--profile-dir', 'relative'],
    ['--native', '--native'], ['--native', '--release', '--release'],
    ['--native', '--trial-profile', profile, '--profile-dir', profile],
  ]) {
    assert.throws(() => plan(flag, ...args), /npm start --/);
  }
  for (const key of ['npm_config_native', 'npm_config_electron', 'NPM_CONFIG_ELECTRON']) {
    assert.throws(() => launchPlan([flag], {[key]: 'true'}), /npm start --/);
  }
}

const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'desktop launcher ')));
try {
  const src = path.join(root, 'scripts', 'dev');
  const entry = path.join(src, 'start-desktop.js');
  fs.mkdirSync(src, {recursive: true});
  fs.copyFileSync(require.resolve('../dev/start-desktop'), entry);
  fs.writeFileSync(path.join(root, 'package.json'), '{}');
  fs.writeFileSync(path.join(src, 'build-deck.js'), 'console.error("building deck"); process.exit(42);');
  const run = (...args) => spawnSync(process.execPath, [entry, ...args], {
    cwd: os.tmpdir(), env: {PATH: root, SystemRoot: process.env.SystemRoot},
    encoding: 'utf8', timeout: 10000,
  });
  for (const args of [['--start'], ['--dev'], ['--start', '--native', '--check']]) {
    const missing = run(...args);
    assert.equal(missing.status, 1, missing.stderr);
    assert.match(missing.stderr, /Cargo is unavailable.*SETUP/);
    assert.doesNotMatch(missing.stderr, /building deck|Cannot find module|--electron/);
  }
  for (const option of [
    '--Native', '--check-electron-profile', '--copy-profile', '--trail-profile', '--compare-profiles',
    '--stage', '--verify-artifacts', '--stage-installation', '--managed-browser-from', '--desktop-driver-from',
  ]) {
    const rejected = run('--start', option, profile);
    assert.equal(rejected.status, 1, rejected.stderr);
    assert.match(rejected.stderr, /npm start --/);
    assert.doesNotMatch(rejected.stderr, /building deck|Cannot find module|Cargo is unavailable/);
    assert.ok(!rejected.stderr.includes(profile));
  }
  if (process.platform !== 'win32') {
    fs.writeFileSync(path.join(root, 'cargo'), '#!/bin/sh\nprintf "%s\\n" "$@"\nexit 19\n', {mode: 0o700});
    for (const flag of ['--start', '--dev']) {
      const ordinary = run(flag);
      assert.equal(ordinary.status, 19, ordinary.stderr);
      assert.equal(ordinary.stdout.trim(), 'native');
      assert.doesNotMatch(ordinary.stderr, /building deck|Cannot find module/);
    }
    const compare = run('--start', '--native', '--compare-profiles');
    assert.equal(compare.status, 19, compare.stderr);
    assert.deepEqual(compare.stdout.trim().split('\n'), ['native', '--compare-profiles']);
    assert.doesNotMatch(compare.stderr, /building deck|Cannot find module/);
    const failed = run('--dev', '--native', '--trial-profile', profile);
    assert.equal(failed.status, 19, failed.stderr);
    assert.deepEqual(failed.stdout.trim().split('\n'), ['native', '--trial-profile', profile]);
    assert.doesNotMatch(failed.stderr, /building deck|Cannot find module/);
    const rust = path.join(root, 'runtimes', 'rust');
    const bin = path.join(rust, 'cargo', 'bin');
    fs.mkdirSync(bin, {recursive: true});
    fs.mkdirSync(path.join(rust, 'rustup'));
    fs.writeFileSync(path.join(rust, 'rustup', 'settings.toml'), '');
    fs.writeFileSync(path.join(bin, 'cargo'), '#!/bin/sh\nprintf "%s\\n" "$CARGO_HOME" "$RUSTUP_HOME" "$@"\n', {mode: 0o700});
    assert.equal(run('--start').status, 19);
    fs.unlinkSync(path.join(root, 'cargo'));
    const local = run('--dev', '--check');
    assert.equal(local.status, 0, local.stderr);
    assert.deepEqual(local.stdout.trim().split('\n'), [
      path.join(rust, 'cargo'), path.join(rust, 'rustup'), 'native', '--check',
    ]);
  }
  for (const option of ['--electron', '--adapter', '--python', '.']) {
    const legacy = run('--start', option, profile);
    assert.equal(legacy.status, 1);
    assert.match(legacy.stderr, /retired/);
    assert.doesNotMatch(legacy.stderr, /building deck|Cannot find module|Cargo is unavailable/);
    assert.ok(!legacy.stderr.includes(profile));
  }
} finally {
  fs.rmSync(root, {recursive: true, force: true});
}
console.log('Native desktop launcher checks passed.');
