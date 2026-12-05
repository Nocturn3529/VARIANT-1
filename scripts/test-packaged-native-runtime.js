'use strict';

/**
 * Validate the native programs in a freshly unpacked installer: exactly the
 * pinned cua-driver, and no bundled llama.cpp (installed in the app instead).
 */
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const {spawnSync} = require('child_process');
const {VERSION, driverEntry} = require('./install-cua-driver');

const root = path.join(__dirname, '..');

function packagedBin() {
  const dist = path.join(root, 'dist');
  if (process.platform === 'win32') return path.join(dist, 'win-unpacked', 'resources', 'bin');
  if (process.platform === 'linux') return path.join(dist, 'linux-unpacked', 'resources', 'bin');
  for (const entry of fs.existsSync(dist) ? fs.readdirSync(dist) : []) {
    const app = path.join(dist, entry, 'VARIANT-1.app');
    if (entry.startsWith('mac') && fs.existsSync(app)) return path.join(app, 'Contents', 'Resources', 'bin');
  }
  return path.join(dist, 'mac', 'VARIANT-1.app', 'Contents', 'Resources', 'bin');
}

const runtime = packagedBin();
assert.ok(fs.existsSync(runtime), `missing packaged native runtime: ${runtime}`);
const entries = fs.readdirSync(runtime, {withFileTypes: true});
assert.deepStrictEqual(entries.map(entry => entry.name).sort(), ['cua-driver'],
  'only the desktop driver may ship in resources/bin; llama.cpp is installed in the app');

const name = driverEntry(process.platform);
const driverDir = path.join(runtime, 'cua-driver');
assert.deepStrictEqual(fs.readdirSync(driverDir).sort(), ['VERSION', name.split(path.sep)[0]].sort(),
  'desktop driver must exclude additional tools, caches, and private state');
if (process.platform === 'darwin') {
  // Packaging must not re-sign trycua's app: macOS grants belong to its identity.
  const contents = path.resolve(runtime, '../..');
  const signedTargets = [
    path.dirname(contents),
    path.join(contents, 'Resources/backend/Variant1Backend'),
    path.join(contents, 'Resources/backend/Variant1Kernel'),
  ];
  for (const target of signedTargets) {
    const signature = spawnSync('/usr/bin/codesign', ['--verify', '--deep', '--strict', target], {encoding: 'utf8'});
    assert.equal(signature.status, 0, `Invalid signature on ${target}: ${signature.stderr}`);
  }
  const minimum = spawnSync('/usr/libexec/PlistBuddy', ['-c', 'Print LSMinimumSystemVersion', path.join(contents, 'Info.plist')], {encoding:'utf8'});
  assert.equal(minimum.status, 0);
  const declared = minimum.stdout.trim();
  assert.equal(declared, require('../package.json').build.mac.minimumSystemVersion);
  const numpy = path.join(contents, 'Resources/backend/_internal/numpy/_core');
  const multiarray = fs.readdirSync(numpy).find(name => name.startsWith('_multiarray_umath.') && name.endsWith('.so'));
  assert.ok(multiarray, 'packaged NumPy core is missing');
  const version = value => value.split('.').reduce((total, part, i) => total + Number(part) * 100 ** (2-i), 0);
  for (const executable of [path.join(numpy, multiarray), path.join(driverDir, driverEntry('darwin'))]) {
    const load = spawnSync('/usr/bin/vtool', ['-show-build', executable], {encoding:'utf8'});
    assert.equal(load.status, 0, load.stderr);
    const targets = [...load.stdout.matchAll(/\bminos\s+(\d+(?:\.\d+)*)/g)];
    assert.ok(targets.length && targets.every(match => version(match[1]) <= version(declared)), executable + ' exceeds macOS ' + declared);
  }
  const shown = spawnSync('codesign', ['-dv', path.join(driverDir, 'CuaDriver.app')], {encoding: 'utf8'});
  assert.match(String(shown.stderr || ''), /^Identifier=com\.trycua\.driver$/m, 'CuaDriver.app lost its identity');
  assert.match(String(shown.stderr || ''), /^TeamIdentifier=(4YEC26S9KF|YCK386LBJ7)$/m, 'CuaDriver.app lost trycua\'s signature');
  const intact = spawnSync('codesign', ['--verify', '--deep', '--strict', path.join(driverDir, 'CuaDriver.app')], {encoding: 'utf8'});
  assert.strictEqual(intact.status, 0, `CuaDriver.app signature is broken: ${intact.stderr}`);
}
assert.strictEqual(fs.readFileSync(path.join(driverDir, 'VERSION'), 'utf8').trim(), VERSION);

const result = spawnSync(path.join(driverDir, name), ['--version'], {
  cwd: driverDir, encoding: 'utf8', windowsHide: true, timeout: 30000,
  env: {...process.env, DO_NOT_TRACK: '1', CUA_DRIVER_RS_TELEMETRY_ENABLED: '0'},
});
assert.strictEqual(result.status, 0, `packaged cua-driver --version failed: ${result.error || result.stderr}`);
assert.match(String(result.stdout || ''), new RegExp(`\\b${VERSION.replace(/\./g, '\\.')}\\b`),
  'packaged cua-driver reports a different version than its pin');

const bytes = fs.statSync(path.join(driverDir, name)).size;
console.log(`packaged native runtime: cua-driver ${VERSION} (${(bytes / 1024 / 1024).toFixed(2)} MiB); no bundled llama.cpp`);
