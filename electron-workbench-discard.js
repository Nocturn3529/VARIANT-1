'use strict';

const {createHash} = require('node:crypto');
const fs = require('node:fs/promises');
const path = require('node:path');
const {COMMAND_BYTES} = require('./electron-workbench-diff');

// The live review list is cached. Never use that list to decide whether to
// restore a path or send it to the trash. Porcelain v2 also gives us the exact
// mode and object ID that would be restored from the index.
async function discardSnapshot(readGit, root, {relative, absolute}) {
  const {stdout} = await readGit(['--no-pager', '--literal-pathspecs', 'status', '--porcelain=v2', '-z',
    '--branch', '--no-renames', '--untracked-files=all', '--', relative], {cwd:root});
  const records = stdout.split('\0').filter(Boolean);
  const files = records.filter(row => !row.startsWith('# '));
  if (files.length !== 1) return null;
  const [record] = files;
  const untracked = record === '? ' + relative;
  if (!untracked) {
    // Only a single ordinary changed path. Exclude conflicts, submodules,
    // intent-to-add entries, and a directory in place of a reviewed file.
    const fields = record.split(' ');
    if (fields[0] !== '1' || !/^[.AMT][MDT]$/.test(fields[1]) || fields[2] !== 'N...'
        || !['100644', '100755', '120000'].includes(fields[4]) || fields.slice(8).join(' ') !== relative) return null;
  }
  const realRoot = await fs.realpath(root);
  let parent = path.dirname(absolute);
  // A tracked deletion can include its parent directories. Check the closest
  // existing ancestor and refuse any redirection through a symlink or junction.
  while (parent !== root) {
    try {
      const realParent = await fs.realpath(parent);
      if (path.relative(realRoot, realParent) !== path.relative(root, parent)) return null;
      break;
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
      const next = path.dirname(parent);
      if (parent === next) return null;
      parent = next;
    }
  }
  const repository = await fs.stat(root, {bigint:true});
  const git = await fs.stat(path.join(root, '.git'), {bigint:true});
  const hash = createHash('sha256');
  hash.update(JSON.stringify([realRoot, String(repository.dev), String(repository.ino),
    String(git.dev), String(git.ino), relative, records]));
  const info = await fs.lstat(absolute, {bigint:true}).catch(error => {
    if (error.code === 'ENOENT') return null;
    throw error;
  });
  if (!info) {
    if (untracked || record[3] !== 'D') return null;
    hash.update('deleted');
  } else {
    hash.update([info.dev, info.ino, info.mode, info.size, info.mtimeNs, info.ctimeNs].join(':') + '\0');
    if (info.isSymbolicLink()) {
      hash.update(await fs.readlink(absolute, {encoding:'buffer'}));
    } else if (info.isFile()) {
      // Keep large-file review bounded even for a multi-gigabyte untracked
      // binary. We can display its metadata without offering a blind discard.
      if (info.size > COMMAND_BYTES) return null;
      const handle = await fs.open(absolute, 'r');
      try {
        const opened = await handle.stat({bigint:true});
        if (opened.dev !== info.dev || opened.ino !== info.ino) return null;
        for await (const bytes of handle.createReadStream({autoClose:false, end:COMMAND_BYTES})) hash.update(bytes);
      } finally {
        await handle.close();
      }
    } else return null;
    const after = await fs.lstat(absolute, {bigint:true});
    if (after.dev !== info.dev || after.ino !== info.ino || after.ctimeNs !== info.ctimeNs
        || after.size !== info.size || after.mtimeNs !== info.mtimeNs) return null;
  }
  return {revision:hash.digest('hex'), untracked, staged:!untracked && record[2] !== '.'};
}

module.exports = {discardSnapshot};
