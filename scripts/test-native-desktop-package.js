'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {test} = require('node:test');
const {stage} = require('./stage-native-desktop');

function fixture(t, name = 'VARIANT-1 Native 東京.app') {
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
  return {dir, runtime, args};
}

for (const platform of ['darwin', 'linux', 'win32']) {
  test('stages a relocatable native layout with only public defaults for ' + platform, (t) => {
    const mac = platform === 'darwin';
    const {dir, args} = fixture(t, mac ? 'Native 東京.app' : 'Native 東京');
    const suffix = platform === 'win32' ? '.exe' : '';
    const built = stage(args, platform);
    const moved = path.join(dir, 'Moved');
    fs.renameSync(args.out, moved);
    const root = mac ? path.join(moved, 'Contents', 'Resources') : moved;
    const ui = mac ? path.join(moved, 'Contents', 'MacOS') : moved;
    assert.equal(fs.readFileSync(path.join(ui, 'variant1-desktop' + suffix), 'utf8'), 'desktop');
    if (mac) assert.match(fs.readFileSync(path.join(moved, 'Contents/Info.plist'), 'utf8'), /<string>variant1-desktop<\/string>/);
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
    assert.deepEqual(fs.readdirSync(bin).sort(), ['_internal', 'variant1-host' + suffix, 'variant1-worker' + suffix]);
    assert.equal(fs.readFileSync(path.join(bin, 'variant1-host' + suffix), 'utf8'), 'host');
    assert.equal(fs.readFileSync(path.join(bin, 'variant1-worker' + suffix), 'utf8'), 'worker');
    assert.equal(fs.readFileSync(path.join(bin, '_internal/lib/sample'), 'utf8'), 'framework');
    assert.equal(fs.existsSync(path.join(root, 'backend')), false);
  });
}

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
