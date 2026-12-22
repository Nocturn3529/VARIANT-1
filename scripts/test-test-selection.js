'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const root = path.resolve(__dirname, '..');
const calls = [];
vm.runInNewContext(fs.readFileSync(path.join(__dirname, 'test.js'), 'utf8'), {
  __dirname, process,
  require: id => id === 'node:child_process' ? {execFileSync: (_exe, args) => calls.push(path.basename(args[0]))} : require(id),
});
assert.deepEqual(calls, ['test-python.js', 'test-frontend.js']);
// Scope to the frontend-scripts job body only. Taking everything after the
// 'frontend-scripts:' key also swept in every later job, so a later job that
// legitimately runs a native smoke script tripped an
// assertion that only governs this job's delegation.
const ciText = fs.readFileSync(path.join(root, '.github/workflows/ci.yml'), 'utf8');
const [, afterFrontendScripts = ''] = ciText.split(/^ {2}frontend-scripts:$/m);
const frontendScriptsJob = afterFrontendScripts.split(/^ {2}[a-z0-9_-]+:$/m)[0];
assert.ok(frontendScriptsJob, 'frontend-scripts job not found in ci.yml');
assert.match(frontendScriptsJob, /run: npm run test:frontend/);
assert.doesNotMatch(frontendScriptsJob, /run: node scripts\/test-/);
assert.equal(require('../package.json').scripts['test:frontend'], 'node scripts/test-frontend.js');
assert.match(require('../package.json').scripts['test:deck:e2e'], /test-native-popouts-electron/);
console.log('M06: npm test and CI delegate to the maintained frontend runner; desktop tests stay selectable');

function ciJob(name) {
  const block = ciText.split(new RegExp('^  ' + name + ':$', 'm'))[1];
  assert.ok(block, 'Missing CI job ' + name);
  return block.split(/^ {2}[a-z0-9_-]+:$/m)[0];
}
assert.match(ciJob('backend-macos'), /node scripts\/test-python\.js tests /);
assert.match(ciJob('native'), /uses: \.\/\.github\/workflows\/native\.yml/);
const native = fs.readFileSync(path.join(root, '.github', 'workflows', 'native.yml'), 'utf8');
assert.match(native, /npm run setup:backend -- --native[\s\S]+npm start -- --check[\s\S]+npm run dev -- --check/);
assert.match(native, /cargo build --frozen --release -p variant1-host[\s\S]+VARIANT1_RUST_HOST="\$host" node \.\.\/scripts\/test-python\.js/);
assert.match(ciJob('release'), /needs: .*backend-macos/);
const packaging = fs.readFileSync(path.join(root, '.github/workflows/native-package.yml'), 'utf8');
assert.equal(require('../package.json').scripts.dist, 'node scripts/dist-native.js');
assert.match(packaging, /npm run dist -- --revision/);
assert.match(packaging, /qualify:[\s\S]+needs: build[\s\S]+download-artifact[\s\S]+native-release\.py qualify .*--manifest-sha256/);
assert.match(ciJob('release'), /native-release\.py collect[\s\S]+gh release create .*--draft/);
assert.doesNotMatch(packaging + ciJob('release'), /electron-builder|build:backend|dist:electron/);
for (const os of ['macos', 'linux', 'windows']) {
  assert.ok(native.includes((os === 'linux' ? 'ubuntu' : os) + '-latest'));
  const job = ciJob(os + '-package');
  assert.match(job, /uses: \.\/\.github\/workflows\/native-package\.yml/);
  assert.ok(job.includes('platform: ' + os));
  assert.ok(ciJob('release').includes(os + '-package'));
}
assert.equal(require('../package.json').scripts['test:frozen'],
  'npm run test:backend:frozen && npm run test:kernel:frozen');
