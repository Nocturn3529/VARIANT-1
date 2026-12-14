'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const {createHash} = require('node:crypto');
const {deflateSync} = require('node:zlib');

function hash(data) {
  return createHash('sha1').update(data).digest();
}

function indexEntry(name, oid, mode) {
  const file = Buffer.from(name);
  const entry = Buffer.alloc(Math.ceil((63 + file.length) / 8) * 8);
  entry.writeUInt32BE(mode, 24);
  oid.copy(entry, 40);
  entry.writeUInt16BE(file.length, 60);
  file.copy(entry, 62);
  return entry;
}

async function signature(root) {
  const names = (await fs.readdir(root, {recursive: true})).sort();
  return Promise.all(names.map(async name => {
    const file = path.join(root, name);
    const stat = await fs.lstat(file, {bigint: true});
    assert.ok(!stat.isSymbolicLink());
    return [name, stat.ino, stat.mode, stat.mtimeNs, stat.ctimeNs, stat.isFile() && hash(await fs.readFile(file))];
  }));
}

module.exports = async function changesFixture(out) {
  const project = path.join(out, 'Review 東京');
  await fs.mkdir(project);
  const root = await fs.realpath(project);
  assert.ok(path.basename(path.resolve(root, '../../..')).startsWith('variant1-e2e-'));
  const git = path.join(root, '.git');
  const write = async (name, contents, mode = 0o600) => {
    const file = path.join(root, name);
    await fs.mkdir(path.dirname(file), {recursive: true});
    await fs.writeFile(file, contents, {flag: 'wx', mode});
  };
  const object = async (type, contents) => {
    const bytes = Buffer.from(contents);
    const data = Buffer.concat([Buffer.from(type + ' ' + bytes.length + '\0'), bytes]);
    const oid = hash(data);
    const hex = oid.toString('hex');
    await write('.git/objects/' + hex.slice(0, 2) + '/' + hex.slice(2), deflateSync(data));
    return oid;
  };

  const guide = 'Guide 東京.md';
  const committed = await object('blob', '# Field guide\n\nOriginal note.\n');
  const staged = await object('blob', '# Field guide\n\nReady for review.\n');
  const attributes = '*.md filter=fixture diff=fixture\n';
  const attrs = await object('blob', attributes);
  const submodule = Buffer.alloc(20, 7);
  const tree = await object('tree', Buffer.concat([
    Buffer.from('100644 .gitattributes\0'), attrs,
    Buffer.from('100644 ' + guide + '\0'), committed,
    Buffer.from('160000 vendor\0'), submodule,
  ]));
  const author = 'Fixture <fixture@example.invalid> 1600000000 +0000';
  const head = await object('commit', 'tree ' + tree.toString('hex') + '\nauthor ' + author +
    '\ncommitter ' + author + '\n\nField guide\n');
  const index = Buffer.concat([
    Buffer.from('DIRC\0\0\0\x02\0\0\0\x03'),
    indexEntry('.gitattributes', attrs, 0o100644),
    indexEntry(guide, staged, 0o100644),
    indexEntry('vendor', submodule, 0o160000),
  ]);
  await write('.git/index', Buffer.concat([index, hash(index)]));
  await write('.git/HEAD', 'ref: refs/heads/field-notes\n');
  await write('.git/packed-refs', head.toString('hex') + ' refs/heads/field-notes\n');
  await write('.git/info/exclude', 'ignored.md\n');
  await write('.gitattributes', attributes);
  await write(guide, '# Field guide\n\nUpdated with an example.\n');
  await write('ignored.md', 'Excluded\n');
  await write(':new.txt', 'Notebook • Δelta\n');
  const probe = path.join(git, 'hooks', 'check');
  const quoted = p => "'" + p.replaceAll("'", "'\\''") + "'";
  await write('.git/hooks/check', '#!/bin/sh\nprintf x >> ' + quoted(path.join(root, 'unexpected-helper')) + '\nexit 1\n', 0o700);
  const command = quoted(probe);
  const settings = '[core]\nfsmonitor = ' + command + '\n[diff]\nexternal = ' + command +
    '\n[diff "fixture"]\ntextconv = ' + command + '\n[filter "fixture"]\nclean = ' + command + '\nrequired = true\n';
  await write('.git/config', settings);
  await write('vendor/.git/config', settings);
  await write('vendor/.git/HEAD', submodule.toString('hex') + '\n');
  await fs.mkdir(path.join(root, 'vendor/.git/objects'));
  await fs.mkdir(path.join(root, 'vendor/.git/refs'));
  const before = await signature(root);
  return async () => assert.deepEqual(await signature(root), before, 'Review must not change the project or invoke Git helpers');
};
