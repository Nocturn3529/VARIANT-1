'use strict';

const {spawnSync} = require('node:child_process');
const path = require('node:path');
const {findPython} = require('../dev/setup-python');

const root = path.resolve(__dirname, '..', '..');
const [python, ...args] = findPython(root);
const result = spawnSync(python, [
  ...args, '-IB', path.join(__dirname, 'native-release.py'), 'build', ...process.argv.slice(2),
], {cwd: root, stdio: 'inherit'});
if (result.error) throw result.error;
process.exitCode = result.status ?? 1;
