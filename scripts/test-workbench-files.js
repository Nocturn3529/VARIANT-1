'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const vm = require('node:vm');
const {createRequire} = require('node:module');
const root = path.resolve(__dirname, '..');
const file = path.join(root, 'electron-deck-ipc.js');
const localRequire = createRequire(file);
const handlers = new Map();
let onTempWrite;
const mockFs = {...fs, promises: {...fs.promises, open: async (...args) => {
  const handle = await fs.promises.open(...args);
  if (args[1] === 'wx' && onTempWrite) {
    const write = handle.writeFile.bind(handle), hook = onTempWrite;
    onTempWrite = null;
    handle.writeFile = bytes => hook(write, bytes);
  }
  return handle;
}}};
const loaded = {exports: {}};
vm.runInNewContext(fs.readFileSync(file, 'utf8'), {module: loaded, exports: loaded.exports,
  require: id => id === 'fs' ? mockFs : id === 'electron' ? {ipcMain: {handle: (name, callback) => handlers.set(name, callback), on: () => {}}} : localRequire(id),
  __dirname: root, process, Buffer, console, setTimeout, clearTimeout}, {filename: file});
const deck = {};
loaded.exports.registerDeckIpc({app: {}, appRoot: root, getDeckWindow: () => deck,
  getMonitorWindow: () => null, isTrustedIpcSender: () => true});
(async () => {
  const read = handlers.get('workbench:fs:readFile');
  const write = handlers.get('workbench:fs:writeFile');
  const dir = await fs.promises.mkdtemp(path.join(os.tmpdir(), 'variant-editor-'));
  const documents = path.join(dir, 'documents'), target = path.join(documents, 'source.txt');
  try {
    await fs.promises.mkdir(documents);
    for (const payload of [Buffer.from([80, 75, 0, 4]), Buffer.from([0xff, 0xfe, 65, 0]), Buffer.from([0xc3, 0x28])]) {
      await fs.promises.writeFile(target, payload);
      const receipt = await read({}, target);
      assert.equal(receipt.binary, true, 'bytes override even a text extension');
      assert.equal(receipt.editable, false);
      assert.equal((await write({}, target, '')).ok, false);
      assert.deepEqual(await fs.promises.readFile(target), payload);
    }
    await fs.promises.writeFile(target, '');
    assert.equal((await read({}, target)).editable, true);
    assert.equal((await write({}, target, 'plain UTF-8 ✓', (await read({}, target)).mtimeMs)).ok, true);
    assert.equal(await fs.promises.readFile(target, 'utf8'), 'plain UTF-8 ✓');
    for (const original of ['a\r\nb\r\n', 'a\nb\n', 'a\r\nb', 'a\rb\r', 'a\r\nb\nc\r\n']) {
      await fs.promises.writeFile(target, original);
      const snapshot = await read({}, target);
      assert.ok((await write({}, target, original.replace(/\r\n?/g, '\n').replace('b', 'B'), snapshot.mtimeMs, snapshot.revision)).ok);
      assert.equal(await fs.promises.readFile(target, 'utf8'), original.replace('b', 'B'));
    }
    const original = await read({}, target);
    onTempWrite = async write => {await write('incomplete'); throw new Error('injected write failure');};
    assert.equal((await write({}, target, 'replacement', original.mtimeMs, original.revision)).ok, false);
    assert.equal(await fs.promises.readFile(target, 'utf8'), original.text);
    assert.deepEqual(await fs.promises.readdir(documents), ['source.txt']);

    let entered, resume;
    const writing = new Promise(resolve => {entered = resolve;});
    const gate = new Promise(resolve => {resume = resolve;});
    onTempWrite = async (write, bytes) => {entered(); await gate; await write(bytes);};
    const shortcut = path.join(dir,'linked-documents');
    await fs.promises.symlink(documents, shortcut, process.platform === 'win32' ? 'junction' : 'dir');
    const first = write({}, target, 'first', original.mtimeMs, original.revision);
    await writing;
    const second = write({}, path.join(shortcut,'source.txt'), 'second', original.mtimeMs, original.revision);
    resume();
    assert.equal((await first).ok, true);assert.equal((await second).conflict, true);
    assert.equal(await fs.promises.readFile(target, 'utf8'), 'first');
    onTempWrite = async (write, bytes) => {await write(bytes); await fs.promises.writeFile(target, 'external edit');};
    assert.equal((await write({}, target, 'stale')).conflict, true);
    assert.equal(await fs.promises.readFile(target, 'utf8'), 'external edit');
    if (process.platform === 'win32') {
      const stream = target + ':editor-metadata';
      await fs.promises.writeFile(stream, 'retained metadata');
      const opened = await read({}, target);
      const saved = await write({}, target, 'ordinary save', opened.mtimeMs, opened.revision);
      assert.equal(saved.ok, true);
      const reopened = await read({}, target);
      assert.equal(reopened.mtimeMs, saved.mtimeMs);
      assert.equal(reopened.revision, saved.revision);
      assert.equal(await fs.promises.readFile(stream, 'utf8'), 'retained metadata');
      assert.equal((await write({}, target, 'forced save')).ok, true);
      assert.equal(await fs.promises.readFile(stream, 'utf8'), 'retained metadata');
    }
    if (process.platform === 'linux') {
      const {execFileSync} = require('node:child_process');
      const python = (code) => execFileSync('python3', ['-c', code, target], {encoding:'utf8'});
      python("import os, sys; os.setxattr(sys.argv[1], 'user.variant-test', b'editor metadata')");
      // Set a named-user POSIX ACL using Linux's stable little-endian xattr ABI.
      python("import os, struct, sys; entries = [(1,6,-1),(2,4,12345),(4,4,-1),(16,4,-1),(32,0,-1)]; os.setxattr(sys.argv[1], 'system.posix_acl_access', struct.pack('<I',2) + b''.join(struct.pack('<HHi',*e) for e in entries))");
      const attributes = () => python("import os, sys; print([(n, os.getxattr(sys.argv[1], n).hex()) for n in sorted(os.listxattr(sys.argv[1]))])");
      const before = attributes();
      assert.equal((await write({}, target, 'metadata retained')).ok, true);
      assert.equal(attributes(), before);
      await fs.promises.chmod(target, 0o4640);
      assert.match((await write({}, target, 'must not replace')).error, /preserve file metadata/);
      assert.equal(await fs.promises.readFile(target, 'utf8'), 'metadata retained');
      await fs.promises.chmod(target, 0o640);
    }
    if (process.platform === 'darwin') {
      const {execFileSync} = require('node:child_process');
      const attribute = 'com.apple.metadata:_kMDItemUserTags';
      const tag = '<plist version="1.0"><array><string>Editor test</string></array></plist>';
      execFileSync('/usr/bin/xattr', ['-w', attribute, tag, target]);
      execFileSync('/bin/chmod', ['+a', 'everyone allow readattr', target]);
      const acl = () => execFileSync('/bin/ls', ['-le', target], {encoding:'utf8'}).split('\n').slice(1).join('\n');
      const before = acl();
      assert.match(before, /everyone allow readattr/);
      assert.equal((await write({}, target, 'x')).ok, true);
      assert.equal(await fs.promises.readFile(target, 'utf8'), 'x');
      assert.equal(execFileSync('/usr/bin/xattr', ['-p', attribute, target], {encoding:'utf8'}).trimEnd(), tag);
      assert.equal(acl(), before);
    }
    const rename = handlers.get('workbench:fs:rename');
    const design = path.join(dir, 'Design.md');
    await fs.promises.writeFile(design, 'design');
    assert.equal((await rename({}, design, 'design.md')).ok, true);
    assert.ok((await fs.promises.readdir(dir)).includes('design.md'));
    const left = path.join(dir,'left.txt'), right = path.join(dir,'right.txt');
    await Promise.all([fs.promises.writeFile(left,'left'),fs.promises.writeFile(right,'right')]);
    const renames = await Promise.all([rename({},left,'winner.txt'),rename({},right,'winner.txt')]);
    assert.equal(renames.filter(result => result.ok).length, 1);
    assert.equal(renames.find(result => !result.ok).error, 'destination_exists');
    const winner = await fs.promises.readFile(path.join(dir,'winner.txt'),'utf8');
    const other = winner === 'left' ? 'right' : 'left';
    assert.equal(await fs.promises.readFile(path.join(dir,other+'.txt'),'utf8'), other);
    await fs.promises.mkdir(path.join(dir,'before'));
    await fs.promises.mkdir(path.join(dir,'occupied'));
    assert.equal((await rename({},path.join(dir,'before'),'occupied')).ok,false);
    assert.equal((await rename({},path.join(dir,'before'),'after')).ok,true);
    const alias = path.join(documents, 'hard-linked.txt');
    await fs.promises.link(target, alias);
    assert.equal((await rename({}, target, path.basename(alias))).error, 'destination_exists');
    const linked = await read({}, target);
    for (const expected of [[linked.mtimeMs, linked.revision], []]) {
      const result = await write({}, target, 'would split the link', ...expected);
      assert.equal(result.ok, false);
      assert.match(result.error, /hard links/i);
      assert.equal(await fs.promises.readFile(alias, 'utf8'), linked.text);
      assert.equal((await fs.promises.stat(target)).nlink, 2);
    }
    console.log('Workbench files: UTF-8, atomic failure, concurrent conflict, external edits and line endings passed');
  } finally {
    await fs.promises.rm(dir, {recursive: true, force: true});
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
