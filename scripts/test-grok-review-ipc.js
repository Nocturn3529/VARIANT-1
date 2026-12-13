'use strict';
// Exercise real registered IPC handlers with native side effects replaced.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const vm = require('node:vm');
const {execFile, execFileSync} = require('node:child_process');
const {createRequire} = require('node:module');
const root = path.resolve(__dirname, '..');
const file = path.join(root, 'electron-deck-ipc.js');
const localRequire = createRequire(file);
const {projectGitDiff,COMMAND_BYTES}=require('../electron-workbench-diff');
assert.equal(COMMAND_BYTES,2*1024*1024);
assert.equal(projectGitDiff('Binary files a/image and b/image differ\n').binary,true);
assert.equal(projectGitDiff('+Binary files a/image and b/image differ\n').binary,false);
const bounded=projectGitDiff('diff header\n'+'+sample\n'.repeat(50000));
assert.ok(bounded.truncated && bounded.diff.length<=256*1024);
assert.equal(bounded.originalBytesExact,true);
assert.equal(projectGitDiff('Partial output',true).originalBytesExact,false);
const handlers = new Map();
const opens = [], reveals = [], trashed = [];
const deck = {}, monitor = {}, overlay = {};
let picks = 0;
let saves=0,saveChoice={canceled:true},saveOptions;
let readInvocations = null;
function fixtureExecFile(executable, args, options, callback) {
  if (readInvocations) {
    assert.equal(executable, 'git');
    assert.ok(args.includes('core.fsmonitor=false'));
    assert.equal(options.env.GIT_PAGER, 'cat');
    assert.ok(args.includes('core.hooksPath=' + (process.platform === 'win32' ? 'NUL' : '/dev/null')));
    if (args.some(arg => ['show', 'diff-tree', 'diff'].includes(arg))) {
      assert.ok(args.includes('--no-ext-diff') && args.includes('--no-textconv'));
    }
    readInvocations.push(args);
  }
  return execFile(executable, args, options, callback);
}
const moduleResult = {exports: {}};
vm.runInNewContext(fs.readFileSync(file, 'utf8'), {
  module: moduleResult, exports: moduleResult.exports,
  require: id => id === 'electron' ? {
    ipcMain: {handle: (name, fn) => handlers.set(name, fn), on: () => {}},
    BrowserWindow: {fromWebContents: sender => sender},
    dialog: {showOpenDialog: async () => {picks++; return {canceled: true};},showSaveDialog:async(_owner,options)=>{saves++;saveOptions=options;return saveChoice;}},
    shell: {trashItem:async value=>trashed.push(value),openPath: async value => {opens.push(value); return '';}, showItemInFolder: value => reveals.push(value)},
  } : id === 'child_process' ? {execFile: fixtureExecFile} : localRequire(id),
  __dirname: root, process, Buffer, console, setTimeout, clearTimeout,
}, {filename: file});
moduleResult.exports.registerDeckIpc({app: {}, appRoot: root,
  getDeckWindow: () => deck, getMonitorWindow: () => monitor,
  isTrustedIpcSender: (event, expected) => !!expected && event.sender === expected,
  readSettings: () => ({language: 'en'}),
});

(async () => {
  const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'variant1-ipc-review-'));
  try {
    const chooseExport=handlers.get('context-export:choose-path');
    assert.ok(chooseExport);
    assert.equal((await chooseExport({sender:overlay},'jsonl')).error,'untrusted_sender');
    assert.equal((await chooseExport({sender:deck},'yaml')).error,'invalid_export_format');assert.equal(saves,0);
    assert.equal((await chooseExport({sender:deck},'jsonl')).cancelled,true);assert.equal(saveOptions.defaultPath,'session-context.jsonl');
    const exportPath=path.join(scratch,'context.jsonl');fs.writeFileSync(exportPath,'Fixture');saveChoice={canceled:false,filePath:exportPath};
    const selectedExport=await chooseExport({sender:deck},'jsonl');assert.equal(selectedExport.path,exportPath);assert.equal(selectedExport.overwrite,true);
    let resolveSave;saveChoice=new Promise(resolve=>{resolveSave=resolve;});const choosing=chooseExport({sender:deck},'markdown');
    assert.equal((await chooseExport({sender:deck},'markdown')).error,'save_dialog_busy');resolveSave({canceled:true});await choosing;
    for (const channel of ['branches','history','review-files','review-diff']) {
      const handler=handlers.get(`workbench:git:${channel}`);
      assert.ok(handler,`${channel} read is registered`);
      assert.equal((await handler({sender:overlay},scratch,{})).error,'untrusted_sender');
      assert.equal((await handler({sender:deck},'relative/path',{})).error,'invalid_path');
    }
    const repo = fs.mkdtempSync(path.join(scratch, 'git-'));
    const git = (...args) => execFileSync('git', ['-c', 'core.hooksPath=' + (process.platform === 'win32' ? 'NUL' : '/dev/null'), ...args], {
      cwd: repo, windowsHide: true, encoding: 'utf8', env: {...process.env, GIT_CONFIG_NOSYSTEM:'1', GIT_CONFIG_GLOBAL:process.platform === 'win32' ? 'NUL' : '/dev/null'},
    });
    const reviewFile = (file, scope = 'unstaged') =>
      handlers.get('workbench:git:review-diff')({sender:deck}, repo, file, {scope});
    const revision = async file => {
      const result = await reviewFile(file);
      assert.equal(result.ok, true, result.error);
      assert.match(result.discardRevision, /^[0-9a-f]{64}$/);
      return result.discardRevision;
    };
    const run = (action, file, discardRevision) =>
      handlers.get('workbench:git:run')({sender:deck}, action, repo, {file, discardRevision});
    const refuse = async (file, discardRevision) => {
      const result = await run('revert', file, discardRevision);
      assert.equal(result.ok, false);
      assert.equal(result.conflict, true, result.error);
      assert.equal(trashed.length, 0);
    };
    const mutate = async (action, file, discardRevision) => {
      const result = await run(action, file, discardRevision);
      assert.equal(result.ok, true, result.error);
    };
    git('init', '-q', '-b', 'release/1.2.3');
    const statusForRepo = () => handlers.get('workbench:git:status')({sender:deck}, repo);
    assert.equal((await statusForRepo()).branch, 'release/1.2.3', 'unborn branch');
    git('config', 'core.autocrlf', 'false');
    if (process.platform !== 'win32') {
      const plain = path.join(scratch, 'project');
      execFileSync('git', ['init', '-q', plain]);
      fs.writeFileSync(path.join(plain, 'note.md'), 'plain sibling');
      const originalRoot = process.env.VARIANT1_PROJECT_ROOT;
      try {
        for (const ending of ['\r', '\n']) {
          const exact = plain + ending;
          execFileSync('git', ['init', '-q', exact]);
          fs.writeFileSync(path.join(exact, 'note.md'), 'selected sibling');
          process.env.VARIANT1_PROJECT_ROOT = exact;
          assert.equal((await handlers.get('workbench:root')({sender:deck})).path, exact);
          const staged = await handlers.get('workbench:git:run')({sender:deck}, 'stage', exact, {file:'note.md'});
          assert.equal(staged.ok, true, staged.error);
          assert.equal(staged.root, fs.realpathSync(exact));
          assert.equal(execFileSync('git', ['show', ':note.md'], {cwd:exact, encoding:'utf8'}), 'selected sibling');
          assert.equal(execFileSync('git', ['ls-files'], {cwd:plain, encoding:'utf8'}), '');
        }
      } finally {
        if (originalRoot === undefined) delete process.env.VARIANT1_PROJECT_ROOT;
        else process.env.VARIANT1_PROJECT_ROOT = originalRoot;
      }
      const names = ['A:notes.md', 'guide\\intro.md', 'guide/intro.md'];
      fs.mkdirSync(path.join(repo, 'guide'));
      for (const name of names) fs.writeFileSync(path.join(repo, name), name);
      const review = await handlers.get('workbench:git:review-files')({sender:deck}, repo, {scope:'uncommitted'});
      assert.equal(review.ok, true, review.error);
      assert.deepEqual(Array.from(review.files, row => row.path).sort(), names.sort());
      for (const name of names) fs.unlinkSync(path.join(repo, name));
      if (process.platform === 'darwin') {
        const name = 'cafe\u0301.md';
        fs.writeFileSync(path.join(repo, name), 'change');
        const result = await handlers.get('workbench:git:status')({sender:deck}, repo);
        const row = result.files.find(file => file.path.normalize('NFC') === name.normalize('NFC'));
        assert.equal(row.directoryPath || row.path, name);
        fs.unlinkSync(path.join(repo, name));
      }
    }
    const oldPath = 'First name.txt', newPath = 'Renamed file.txt';
    fs.writeFileSync(path.join(repo, oldPath), 'first\n');
    git('add', '--', oldPath);
    await mutate('unstage', oldPath);
    assert.equal(git('ls-files'), '', 'an unborn branch can unstage an initial file');
    assert.equal(fs.readFileSync(path.join(repo, oldPath), 'utf8'), 'first\n');
    git('add', '--', oldPath);
    git('-c','user.name=Deck fixture','-c','user.email=fixture@example.test','-c','commit.gpgSign=false','commit','-qm','Initial');
    fs.writeFileSync(path.join(repo, oldPath), 'working copy\n');
    git('config', 'core.fsmonitor', 'true');
    readInvocations = [];
    try {
      const status = await handlers.get('workbench:git:status')({sender:deck}, repo);
      assert.equal(status.ok, true, status.error);
      assert.equal(status.branch, 'release/1.2.3');
      const file = status.files.find(row => row.path === oldPath);
      assert.deepEqual([file.status, file.added, file.removed], [' M', 1, 1]);
      const diff = await handlers.get('workbench:git:review-diff')({sender:deck}, repo, oldPath, {scope:'unstaged'});
      assert.equal(diff.ok, true, diff.error);
      assert.match(diff.diff, /\+working copy/);
      const history = await handlers.get('workbench:git:history')({sender:deck}, repo, {allBranches:true, limit:5});
      assert.equal(history.ok, true, history.error);
      assert.equal(history.commits.length, 1);
      const command = readInvocations.find(args => args.includes('status'));
      assert.equal(git(...command.slice(0, command.indexOf('status')), 'config', '--bool', '--get', 'core.fsmonitor').trim(), 'false');
      assert.equal(git('config', '--local', '--bool', '--get', 'core.fsmonitor').trim(), 'true');
    } finally {
      readInvocations = null;
      git('config', '--unset', 'core.fsmonitor');
    }
    const tracked = path.join(repo, oldPath);
    const reviewed = await revision(oldPath);
    const previous = fs.statSync(tracked);
    fs.writeFileSync(tracked, 'newer change\n');
    fs.utimesSync(tracked, previous.atime, previous.mtime);
    await refuse(oldPath, reviewed);
    assert.equal(fs.readFileSync(tracked, 'utf8'), 'newer change\n', 'a same-length edit made during confirmation survives');
    await refuse(oldPath);
    const changedIndex = await revision(oldPath);
    const indexSource = path.join(scratch, 'index-version');
    const stageWithoutWriting = text => {
      fs.writeFileSync(indexSource, text);
      const oid = git('hash-object', '-w', indexSource).trim();
      git('update-index', '--cacheinfo', '100644', oid, oldPath);
    };
    stageWithoutWriting('index only\n');
    await refuse(oldPath, changedIndex);
    assert.equal(fs.readFileSync(tracked, 'utf8'), 'newer change\n', 'a different index entry is never restored');
    assert.equal((await reviewFile(oldPath, 'staged')).discardRevision, undefined);
    assert.equal((await reviewFile(oldPath, 'uncommitted')).discardRevision, undefined, 'combined diff can hide part of the unstaged edit');
    const sameStatus = await revision(oldPath);
    stageWithoutWriting('another staged version\n');
    await refuse(oldPath, sameStatus);
    assert.equal(fs.readFileSync(tracked, 'utf8'), 'newer change\n', 'the index blob matters even with unchanged MM status');
    const beforeRemoval = await revision(oldPath);
    git('rm', '--cached', '--force', '--', oldPath);
    await refuse(oldPath, beforeRemoval);
    assert.equal(fs.readFileSync(tracked, 'utf8'), 'newer change\n', 'a formerly tracked file must not go to trash');
    git('restore', '--staged', '--', oldPath);
    const fresh = 'new.txt';
    fs.writeFileSync(path.join(repo, fresh), 'newer change\n');
    const secondRepo = fs.mkdtempSync(path.join(scratch, 'other-git-'));
    execFileSync('git', ['init', '-q', secondRepo]);
    fs.writeFileSync(path.join(secondRepo, fresh), 'newer change\n');
    const beforeStage = await revision(fresh);
    const foreign = await handlers.get('workbench:git:run')({sender:deck}, 'revert', secondRepo, {file:fresh, discardRevision:beforeStage});
    assert.equal(foreign.conflict, true, 'a discard receipt cannot be used in a different repository');
    assert.equal(trashed.length, 0);
    await refuse(oldPath, beforeStage);
    git('add', '--', fresh);
    await refuse(fresh, beforeStage);
    await mutate('unstage', fresh);
    if (process.platform !== 'win32') {
      const beforeLink = await revision(fresh);
      fs.unlinkSync(path.join(repo, fresh));
      fs.symlinkSync(tracked, path.join(repo, fresh));
      await refuse(fresh, beforeLink);
      fs.unlinkSync(path.join(repo, fresh));
      fs.writeFileSync(path.join(repo, fresh), 'newer change\n');
      const subdir = path.join(repo, 'subdir');
      fs.mkdirSync(subdir);
      fs.writeFileSync(path.join(subdir, fresh), 'reviewed');
      const beforeEscape = await revision('subdir/' + fresh);
      fs.unlinkSync(path.join(subdir, fresh));
      fs.rmdirSync(subdir);
      fs.symlinkSync(scratch, subdir);
      fs.writeFileSync(path.join(scratch, fresh), 'keep outside');
      await refuse('subdir/' + fresh, beforeEscape);
      fs.unlinkSync(subdir);
    }
    await mutate('revert', fresh, await revision(fresh));
    assert.equal(trashed.length, 1);
    const [trashedPath] = trashed;
    assert.ok(path.isAbsolute(trashedPath));
    assert.equal(path.basename(trashedPath), fresh);
    assert.equal(fs.realpathSync.native(path.dirname(trashedPath)), fs.realpathSync.native(repo));
    fs.unlinkSync(path.join(repo, fresh));
    fs.writeFileSync(path.join(repo, oldPath), 'staged version\n');
    git('add', '--', oldPath);
    fs.unlinkSync(path.join(repo, oldPath));
    await mutate('revert', oldPath, await revision(oldPath));
    assert.equal(fs.readFileSync(path.join(repo, oldPath), 'utf8'), 'staged version\n', 'discard restores a tracked deletion from the index');
    assert.equal(git('show', ':' + oldPath), 'staged version\n');
    assert.equal(git('diff','--cached','--name-only').trim(), oldPath);
    git('restore', '--staged', '--worktree', '--', oldPath);
    git('mv', '--', oldPath, newPath);
    await mutate('unstage', newPath);
    assert.equal(git('diff', '--cached', '--name-only'), '', 'unstaging a rename resets both sides');
    assert.equal(fs.existsSync(path.join(repo, oldPath)), false);
    assert.equal(fs.readFileSync(path.join(repo, newPath), 'utf8'), 'first\n');
    const executable = path.join(scratch, 'sample.cmd');
    fs.writeFileSync(executable, 'This fixture must never be executed.');
    for (const sender of [overlay, monitor]) {
      assert.equal(handlers.get('settings:get')({sender}), null);
      assert.equal(await handlers.get('dialog:pickFolder')({sender}), null);
      assert.equal((await handlers.get('localPath:open')({sender}, executable)).ok, false);
    }
    assert.equal(picks, 0);
    assert.equal(handlers.get('settings:get')({sender: deck}).language, 'en');
    await handlers.get('dialog:pickFolder')({sender: deck});
    assert.equal(picks, 1);
    assert.equal((await handlers.get('localPath:open')({sender: deck}, executable)).ok, true);
    assert.deepEqual(reveals, [executable]);
    assert.equal(opens.length, 0, 'file reveal must never launch its file association');
    assert.equal((await handlers.get('localPath:open')({sender: deck}, scratch)).ok, true);
    assert.deepEqual(opens, [scratch]);
    assert.equal((await handlers.get('localPath:open')({sender: deck}, path.join(scratch, 'missing'))).ok, false);
    console.log('Grok review IPC: file reveal, directory opening, missing path, and Deck-only settings/folder access passed');
  } finally {
    // This directory is created and owned by this fixture only.
    assert.equal(path.dirname(path.resolve(scratch)), path.resolve(os.tmpdir()));
    assert.ok(path.basename(scratch).startsWith('variant1-ipc-review-'));
    fs.rmSync(scratch, {recursive: true, force: true});
  }
})().catch(error => {console.error(error); process.exitCode = 1;});
