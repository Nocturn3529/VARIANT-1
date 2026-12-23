'use strict';

const assert = require('node:assert/strict');
const {createHash} = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {test} = require('node:test');
const {stage} = require('../packaging/stage-native-desktop');
const {VERSION, driverEntry} = require('../driver/install-cua-driver');

function fixture(t, name = 'VARIANT-1 Native 東京.app', platform = process.platform) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'variant1-stage-'));
  t.after(() => fs.rmSync(dir, {recursive: true, force: true}));
  const runtime = path.join(dir, '_internal');
  fs.mkdirSync(path.join(runtime, 'lib'), {recursive: true});
  fs.writeFileSync(path.join(runtime, 'lib', 'sample'), 'framework');
  fs.writeFileSync(path.join(dir, 'private.txt'), 'must stay outside');
  const binary = (id) => {
    const file = path.join(dir, id);
    fs.writeFileSync(file, id, {mode: 0o755});
    return file;
  };
  const args = {desktop: binary('desktop'), host: binary('host'), worker: binary('worker'), out: path.join(dir, name)};
  const manifest = path.join(dir, 'variant1-worker.json');
  fs.writeFileSync(manifest, JSON.stringify({
    schema: 'variant1.worker-bundle.v1',
    version: require('../../package.json').version,
    platform,
    executable_sha256: createHash('sha256').update('worker').digest('hex'),
  }) + '\n');
  return {dir, runtime, args, manifest};
}

function driverFixture(t, platform) {
  const {dir, args} = fixture(t, undefined, platform);
  args.driver = path.join(dir, 'optional driver');
  const executable = path.join(args.driver, driverEntry(platform));
  fs.mkdirSync(path.dirname(executable), {recursive: true});
  fs.writeFileSync(executable, 'inert driver', {mode: 0o755});
  const stamp = path.join(args.driver, 'VERSION');
  fs.writeFileSync(stamp, VERSION + '\n');
  fs.writeFileSync(path.join(args.driver, 'private.log'), 'not part of the installation');
  return {args, executable, stamp, dir};
}

for (const platform of ['linux', 'win32']) {
  test('adds only the opted-in driver and its version on ' + platform, (t) => {
    const {args} = driverFixture(t, platform);
    const {root} = stage(args, platform);
    const output = path.join(root, 'bin', 'cua-driver');
    const binary = driverEntry(platform);
    assert.deepEqual(fs.readdirSync(output).sort(), ['VERSION', binary]);
    assert.equal(fs.readFileSync(path.join(output, 'VERSION'), 'utf8'), VERSION + '\n');
    assert.equal(fs.readFileSync(path.join(output, binary), 'utf8'), 'inert driver');
  });
}

test('refuses incomplete, mismatched and unsigned desktop driver inputs', (t) => {
  const {args, executable, stamp} = driverFixture(t, 'linux');
  assert.throws(() => stage({...args, driver: 'relative'}, 'linux'), /absolute --driver/);
  for (const version of ['other', '9'.repeat(65), '']) {
    fs.writeFileSync(stamp, version);
    assert.throws(() => stage(args, 'linux'), /Expected cua-driver/);
    assert.equal(fs.existsSync(args.out), false);
  }
  fs.writeFileSync(stamp, VERSION);
  fs.writeFileSync(executable, '');
  assert.throws(() => stage(args, 'linux'), /driver binary/);
  fs.unlinkSync(executable);
  assert.throws(() => stage(args, 'linux'), /ENOENT/);
  assert.equal(fs.existsSync(args.out), false);
  const mac = driverFixture(t, 'darwin');
  assert.throws(() => stage(mac.args, 'darwin'), /codesign|Use macOS/);
  assert.equal(fs.existsSync(mac.args.out), false);
});

test('refuses driver redirects before copying or verifying the app', {skip: process.platform === 'win32'}, (t) => {
  const {args, executable, stamp, dir} = driverFixture(t, 'linux');
  const original = path.join(dir, 'separate');
  fs.renameSync(stamp, original);
  fs.symlinkSync(original, stamp);
  assert.throws(() => stage(args, 'linux'), /Expected cua-driver/);
  fs.unlinkSync(stamp);
  fs.renameSync(original, stamp);
  fs.renameSync(executable, original);
  fs.symlinkSync(original, executable);
  assert.throws(() => stage(args, 'linux'), /driver binary/);
  const mac = driverFixture(t, 'darwin');
  const app = path.join(mac.args.driver, 'CuaDriver.app');
  const redirected = path.join(mac.dir, 'outside');
  fs.renameSync(app, redirected);
  fs.symlinkSync(redirected, app);
  assert.throws(() => stage(mac.args, 'darwin'), /driver binary/);
  assert.equal(fs.existsSync(mac.args.out), false);
  assert.equal(fs.readFileSync(original, 'utf8'), 'inert driver');
});

for (const platform of ['darwin', 'linux', 'win32']) {
  test('stages a relocatable native layout with only public defaults for ' + platform, (t) => {
    const mac = platform === 'darwin';
    const {dir, args, manifest} = fixture(t, mac ? 'Native 東京.app' : 'Native 東京', platform);
    const suffix = platform === 'win32' ? '.exe' : '';
    const built = stage(args, platform);
    const moved = path.join(dir, 'Moved');
    fs.renameSync(args.out, moved);
    const root = mac ? path.join(moved, 'Contents', 'Resources') : moved;
    const ui = mac ? path.join(moved, 'Contents', 'MacOS') : moved;
    assert.equal(fs.readFileSync(path.join(ui, 'variant1-desktop' + suffix), 'utf8'), 'desktop');
    if (mac) {
      const plist = fs.readFileSync(path.join(moved, 'Contents/Info.plist'), 'utf8');
      assert.match(plist, /<string>variant1-desktop<\/string>/);
      assert.match(plist, /<key>NSMicrophoneUsageDescription<\/key><string>[^<]*transcription provider\.<\/string>/);
    }
    assert.deepEqual(JSON.parse(fs.readFileSync(path.join(root, 'package.json'))), {version: built.version});
    assert.deepEqual(fs.readdirSync(path.join(root, 'config')).sort(), [
      'TOOLS.md',
      'llm_config.default.json',
      'messaging.default.json',
      'prompts',
      'searxng',
      'tools.default.json',
    ]);
    const bin = path.join(root, 'bin');
    assert.deepEqual(fs.readdirSync(bin).sort(), ['_internal', 'variant1-host' + suffix, 'variant1-worker' + suffix, 'variant1-worker.json']);
    assert.deepEqual(fs.readFileSync(path.join(bin, 'variant1-worker.json')), fs.readFileSync(manifest));
    assert.equal(fs.readFileSync(path.join(bin, 'variant1-host' + suffix), 'utf8'), 'host');
    assert.equal(fs.readFileSync(path.join(bin, 'variant1-worker' + suffix), 'utf8'), 'worker');
    assert.equal(fs.readFileSync(path.join(bin, '_internal/lib/sample'), 'utf8'), 'framework');
    assert.equal(fs.existsSync(path.join(root, 'backend')), false);
    assert.equal(fs.existsSync(path.join(root, 'worker')), false);
  });
}

test('rejects privileged desktop, host, worker and driver inputs without publishing a bundle',
    {skip: process.platform === 'win32'}, (t) => {
  const {args, executable} = driverFixture(t, 'linux');
  for (const input of [args.desktop, args.host, args.worker, executable]) {
    if (process.platform === 'darwin' && fs.statSync(input).gid !== process.getegid()) {
      fs.chownSync(input, process.geteuid(), process.getegid());
    }
    for (const mode of [0o4700, 0o2700]) {
      fs.chmodSync(input, mode);
      assert.equal(fs.statSync(input).mode & 0o7777, mode);
      assert.throws(() => stage(args, 'linux'), /set-user-ID or set-group-ID/);
      assert.equal(fs.existsSync(args.out), false);
    }
    fs.chmodSync(input, 0o700);
  }
  assert.equal(fs.existsSync(stage(args, 'linux').desktop), true);
});

test('requires the adjacent manifest and a matching worker executable', (t) => {
  const {args, manifest} = fixture(t);
  const valid = JSON.parse(fs.readFileSync(manifest));
  fs.unlinkSync(manifest);
  assert.throws(() => stage(args), {code: 'ENOENT'});
  assert.equal(fs.existsSync(args.out), false);
  for (const invalid of ['', 'x'.repeat(16385), '{', 'null',
    ...[{platform: 'other'}, {version: 'other'}, {schema: 'unknown'}, {executable_sha256: '0'.repeat(64)}]
      .map((change) => JSON.stringify({...valid, ...change})),
  ]) {
    fs.writeFileSync(manifest, invalid);
    assert.throws(() => stage(args));
    assert.equal(fs.existsSync(args.out), false);
  }
  fs.writeFileSync(manifest, JSON.stringify(valid));
  fs.writeFileSync(args.worker, 'different binary');
  assert.throws(() => stage(args), /does not match its manifest/);
  assert.equal(fs.existsSync(args.out), false);
});

test('rejects a redirected worker manifest', {skip: process.platform === 'win32'}, (t) => {
  const {args, manifest} = fixture(t);
  fs.renameSync(manifest, manifest + '.other');
  fs.symlinkSync(manifest + '.other', manifest);
  assert.throws(() => stage(args), /Invalid worker manifest/);
  assert.equal(fs.existsSync(args.out), false);
});

test('does not overwrite a destination or leave a partial bundle after an error', (t) => {
  const {args} = fixture(t);
  fs.mkdirSync(args.out);
  fs.writeFileSync(path.join(args.out, 'keep'), 'original');
  assert.throws(() => stage(args), {code: 'EEXIST'});
  assert.equal(fs.readFileSync(path.join(args.out, 'keep'), 'utf8'), 'original');
  args.out += '-new.app';
  fs.unlinkSync(args.host);
  assert.throws(() => stage(args), {code: 'ENOENT'});
  assert.equal(fs.existsSync(args.out), false);
});

test('retains relative library links and rejects links outside the runtime', {skip: process.platform === 'win32'}, (t) => {
  const {args, runtime, dir} = fixture(t);
  const link = path.join(runtime, 'library');
  for (const target of ['../private.txt', path.join(runtime, 'lib', 'sample'), 'lib/missing']) {
    fs.symlinkSync(target, link);
    assert.throws(() => stage(args));
    assert.equal(fs.existsSync(args.out), false);
    assert.equal(fs.readFileSync(path.join(dir, 'private.txt'), 'utf8'), 'must stay outside');
    fs.unlinkSync(link);
  }
  fs.symlinkSync('lib/sample', link);
  const {root} = stage(args);
  const staged = path.join(root, 'bin/_internal/library');
  assert.equal(fs.readlinkSync(staged), 'lib/sample');
  assert.equal(fs.readFileSync(staged, 'utf8'), 'framework');
});
