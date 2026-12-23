'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {test} = require('node:test');
const {browserEntries, stage} = require('../packaging/stage-native-playwright');

const windows = process.platform === 'win32';
const node = windows ? 'node.exe' : 'node';
const host = windows ? 'variant1-host.exe' : 'variant1-host';
const version = '1.61.1-beta-1782139630000';

function write(root, name, data = 'fixture') {
  const file = path.join(root, name);
  fs.mkdirSync(path.dirname(file), {recursive: true});
  fs.writeFileSync(file, data, {mode: 0o755});
  return file;
}

function setup(t, core = version) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'native payload '));
  t.after(() => fs.rmSync(root, {force: true, recursive: true, maxRetries: 3}));
  const appRoot = path.join(root, 'app');
  const driver = path.join(root, 'playwright/driver');
  const browsers = path.join(root, 'cache');
  write(appRoot, 'bin/' + host);
  write(appRoot, 'package.json', JSON.stringify({version: '1.0.0'}));
  const meta = path.join(root, 'playwright-1.61.0.dist-info');
  write(meta, 'METADATA', 'Name: playwright\nVersion: 1.61.0\n');
  const records = [];
  function add(file, data = 'fixture') {
    write(driver, file, data);
    const hash = crypto.createHash('sha256').update(data).digest('base64url');
    records.push('playwright/driver/' + file + ',sha256=' + hash + ',' + Buffer.byteLength(data));
  }
  add(node);
  for (const item of ['cli.js','lib/coreBundle.js','lib/utilsBundle.js','LICENSE','NOTICE','ThirdPartyNotices.txt'])
    add('package/' + item);
  add('package/package.json', JSON.stringify({name: 'playwright-core', version: core}));
  add('package/browsers.json', JSON.stringify({browsers: [
    {name: 'chromium', revision: '1228'}, {name: 'chromium-headless-shell', revision: '1228'},
    {name: 'ffmpeg', revision: '1011'}, {name: 'winldd', revision: '1007'},
  ]}));
  write(meta, 'RECORD', records.join('\r\n'));
  for (const [folder, executable] of browserEntries()) {
    write(browsers, folder + '/INSTALLATION_COMPLETE', '');
    write(browsers, folder + '/' + executable);
  }
  write(browsers, '.links/not-staged');
  write(browsers, 'unknown/private-data');
  return {appRoot, driver, browsers};
}

test('optional runtime survives a move, preserves executable files and excludes cache extras', t => {
  const args = setup(t);
  const staged = stage(args);
  assert.equal(staged.chromium, '1228');
  assert.throws(() => stage(args), /already staged/);
  const moved = args.appRoot + ' moved';
  fs.renameSync(args.appRoot, moved);
  const payload = path.join(moved, 'runtimes/playwright');
  fs.accessSync(path.join(payload, 'driver', node), fs.constants.X_OK);
  assert.deepEqual(fs.readdirSync(path.join(payload, 'browsers')).sort(), browserEntries().map(([folder]) => folder).sort());
  for (const [name, file] of browserEntries())
    fs.accessSync(path.join(payload, 'browsers', name, file), fs.constants.X_OK);
});

test('staged driver matches the whole wheel inventory and every hash', t => {
  const args = setup(t);
  fs.writeFileSync(path.join(args.driver, node), 'altered');
  assert.throws(() => stage(args), /digest/);
  fs.writeFileSync(path.join(args.driver, node), 'fixture');
  write(args.driver, 'extra');
  assert.throws(() => stage(args), /RECORD/);
  fs.unlinkSync(path.join(args.driver, 'extra'));
  fs.unlinkSync(path.join(args.driver, 'package/cli.js'));
  assert.throws(() => stage(args), /RECORD/);
  assert.deepEqual(fs.readdirSync(path.join(args.appRoot, 'runtimes')), []);
});

test('version and completion markers are mandatory even for internally consistent fixtures', t => {
  const other = setup(t, '0.0.0');
  assert.throws(() => stage(other), /Unexpected Playwright/);
  const args = setup(t);
  fs.unlinkSync(path.join(args.browsers, browserEntries()[1][0], 'INSTALLATION_COMPLETE'));
  assert.throws(() => stage(args), /ENOENT/);
  assert.deepEqual(fs.readdirSync(path.join(args.appRoot, 'runtimes')), []);
});

test('only browser-internal relative links can survive relocation', {skip: windows}, t => {
  const args = setup(t);
  const base = path.join(args.browsers, browserEntries()[0][0]);
  const file = path.join(base, 'framework');
  fs.symlinkSync('../unknown/private-data', file);
  assert.throws(() => stage(args), /External browser/);
  fs.unlinkSync(file);
  fs.symlinkSync(path.join(base, 'INSTALLATION_COMPLETE'), file);
  assert.throws(() => stage(args), /External browser/);
  fs.unlinkSync(file);
  fs.symlinkSync('INSTALLATION_COMPLETE', file);
  const result = stage(args);
  assert.equal(fs.readlinkSync(path.join(result.directory, 'browsers', path.basename(base), 'framework')), 'INSTALLATION_COMPLETE');
});

test('existing destinations and installation redirects are preserved', {skip: windows}, t => {
  const args = setup(t);
  fs.symlinkSync(args.browsers, path.join(args.appRoot, 'runtimes'));
  assert.throws(() => stage(args), /real directories/);
  assert.equal(fs.existsSync(path.join(args.browsers, 'playwright')), false);
  assert.throws(() => stage({...args, appRoot: '.'}), /absolute paths/);
});

test('platform table keeps revisions and legacy platform override separate', () => {
  assert.equal(browserEntries('darwin','arm64','21.6.0')[2][0], 'ffmpeg_mac12_arm64_special-1010');
  assert.equal(browserEntries('win32','x64')[3][1], 'PrintDeps.exe');
  assert.equal(browserEntries('linux','arm64')[1][1], 'chrome-linux/headless_shell');
  assert.throws(() => browserEntries('freebsd','x64'));
});
