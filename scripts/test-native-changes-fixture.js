'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const {createHash} = require('node:crypto');
const {deflateSync} = require('node:zlib');
const {execFileSync} = require('node:child_process');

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

async function windowsChanges(out, linked) {
  const root = path.join(out, 'Review 東京');
  const main = linked ? path.join(out, 'Parent repository') : root;
  const git = path.join(process.env.ProgramFiles || 'C:\\Program Files', 'Git', 'mingw64', 'bin', 'git.exe');
  const env = {
    SystemRoot: process.env.SystemRoot, PATH: path.dirname(git), TEMP: out, TMP: out, HOME: out,
    GIT_CONFIG_NOSYSTEM:'1', GIT_ATTR_NOSYSTEM:'1', GIT_OPTIONAL_LOCKS:'0', GIT_TERMINAL_PROMPT:'0',
    GIT_CONFIG_GLOBAL: path.join(out,'no-global-config'), GIT_ALLOW_PROTOCOL:'',
  };
  const run = (cwd, ...args) => execFileSync(git, [
    '-c', 'core.hooksPath=' + path.join(out, 'empty-hooks'), '-c', 'core.autocrlf=false',
    '-c', 'user.name=Review fixture', '-c', 'user.email=review@example.invalid', ...args,
  ], {cwd, env, encoding:'utf8', windowsHide:true, timeout:10000});
  await fs.mkdir(main);
  run(main, 'init', '--quiet', '--initial-branch', linked ? 'main' : 'field-notes');
  const name = 'Guide 東京.md';
  const crlf = 'First line\r\nSecond line\r\n';
  await fs.writeFile(path.join(main, '.gitattributes'), 'unchanged.txt text eol=crlf\n');
  await fs.writeFile(path.join(main, 'unchanged.txt'), crlf);
  await fs.writeFile(path.join(main, name), '# Field guide\n\nOriginal note.\n');
  run(main, 'add', '.');
  run(main, 'commit', '--quiet', '-m', 'Field guide');
  if (linked) run(main, 'worktree', 'add', '--quiet', '-b', 'field-notes', root);
  await fs.writeFile(path.join(root, name), '# Field guide\n\nReady for review.\n');
  run(root, 'add', '--', name);
  await fs.writeFile(path.join(root, name), '# Field guide\n\nUpdated with an example.\n');
  await fs.writeFile(path.join(root, 'new.txt'), 'Notebook • Δelta\n', {flag:'wx'});
  assert.equal(await fs.readFile(path.join(root, 'unchanged.txt'), 'utf8'), crlf);
  assert.equal(run(root, 'show', ':unchanged.txt'), crlf.replaceAll('\r\n', '\n'));
  const status = run(root, 'status', '--porcelain=v1', '-z').split('\0').filter(Boolean);
  assert.deepEqual(status, ['MM ' + name, '?? new.txt']);
  const diff = (...args) => run(root, 'diff', '--no-ext-diff', '--no-textconv', ...args, '--', name)
    .split(/\r?\n/).filter(line => /^[-+][^+-]/.test(line));
  const staged = diff('--cached'), working = diff();
  assert.deepEqual(staged, ['-Original note.', '+Ready for review.']);
  assert.deepEqual(working, ['-Ready for review.', '+Updated with an example.']);
  const index = path.resolve(root, run(root, 'rev-parse', '--git-path', 'index').trim());
  const indexHash = createHash('sha256').update(await fs.readFile(index)).digest('hex');
  const roots = linked ? [main, root] : [root];
  const inventory = () => Promise.all(roots.map(signature));
  const before = await inventory();
  const verify = async () => {
    assert.deepEqual(await inventory(), before, 'Review must preserve the repository, index and worktree');
  };
  verify.reference = {version:run(root, '--version').trim(), linked, status, staged, working, indexHash,
    crlf:'CRLF on disk, LF in the index, clean in Git and absent from the three review rows'};
  return verify;
}

module.exports = async function changesFixture(out, linked = false) {
  if (process.platform === 'win32') {
    const directory = await fs.realpath(out);
    assert.ok(path.basename(path.resolve(directory, '../..')).startsWith('variant1-e2e-'));
    return windowsChanges(directory, linked);
  }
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
