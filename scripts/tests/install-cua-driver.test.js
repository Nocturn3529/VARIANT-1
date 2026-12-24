'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const child = require('node:child_process');
const {createHash} = require('node:crypto');
const sync = require('node:fs');
const https = require('node:https');
const {Readable} = require('node:stream');
const {ASSETS, assetFor, driverEntry, installCuaDriver, VERSION} = require('../driver/install-cua-driver');
const fs = require('node:fs/promises');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const {downloadPinnedAsset} = require('../driver/download-pinned-asset');

const {assetNames, assetsFor, versionAt} = require('../driver/cua-pins');
const {newestVersion, pinsFor, update} = require('../driver/bump-cua-driver');

async function fixture(t, handle) {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'variant1-cua-download-'));
  const server = http.createServer(handle);
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(async () => {
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
    const resolved = path.resolve(directory);
    assert.equal(path.dirname(resolved), path.resolve(os.tmpdir()));
    assert.ok(path.basename(resolved).startsWith('variant1-cua-download-'));
    await fs.rm(resolved, {recursive: true, force: true});
  });
  return {
    url: 'http://127.0.0.1:' + server.address().port,
    destination: path.join(directory, 'asset.zip'), directory,
    options: {get: http.get, baseDelayMs: 0, timeoutMs: 1000},
  };
}

test('pinned cua-driver covers the install platforms', () => {
  assert.match(VERSION, /^\d+\.\d+\.\d+$/);
  for (const key of ['win32-x64', 'win32-arm64', 'linux-x64', 'linux-arm64', 'darwin-x64', 'darwin-arm64']) {
    const asset = assetFor(...key.split('-'));
    assert.ok(asset, key);
    assert.equal(asset.sha256.length, 64);
  }
  assert.equal(assetFor('darwin', 'arm64').name, assetFor('darwin', 'x64').name);
  for (const asset of Object.values(ASSETS)) {
    assert.ok(asset.name.startsWith('cua-driver-rs-' + VERSION + '-'), asset.name);
  }
  assert.equal(assetFor('freebsd', 'x64'), null);
});

const unix = {skip: process.platform === 'win32'};

async function driverFixture(t, platform) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'cua-setup-'));
  t.after(() => fs.rm(root, {recursive: true, force: true}));
  const arch = 'x64';
  const directory = path.join(root, 'bin', 'cua-driver');
  const binary = path.join(directory, driverEntry(platform));
  const stamp = path.join(directory, 'VERSION');
  const payload = path.join(root, 'payload', driverEntry(platform));
  await fs.mkdir(path.dirname(payload), {recursive: true});
  await fs.writeFile(payload, 'pinned bytes', {mode: 0o755});
  const archive = path.join(root, 'fixture.tar');
  child.execFileSync('tar', ['-cf', archive, '-C', path.join(root, 'payload'), '.']);
  const bytes = await fs.readFile(archive);
  const asset = assetFor(platform, arch);
  const original = asset.sha256;
  asset.sha256 = createHash('sha256').update(bytes).digest('hex');
  t.after(() => { asset.sha256 = original; });

  const get = t.mock.method(https, 'get', (url, _options, respond) => {
    assert.ok(url.endsWith('/' + asset.name));
    const stream = Readable.from([bytes]);
    stream.statusCode = 200;
    queueMicrotask(() => respond(stream));
    return stream;
  });
  const install = () => installCuaDriver({platform, arch, root});
  return {root, directory, binary, stamp, install, get, asset};
}

for (const platform of ['linux', 'win32']) {
  test(platform + ' verifies bytes on reuse and repairs a damaged executable offline',
    platform === 'linux' ? unix : {}, async t => {
      const {binary, stamp, install, get} = await driverFixture(t, platform);
      assert.equal(await install(), binary);
      const original = await fs.stat(binary);
      await install();
      assert.equal((await fs.stat(binary)).ino, original.ino);
      await fs.writeFile(binary, 'broken bytes');
      assert.equal(await fs.readFile(stamp, 'utf8'), VERSION + '\n');
      await install();
      assert.equal(await fs.readFile(binary, 'utf8'), 'pinned bytes');
      await fs.writeFile(stamp, VERSION + ' '.repeat(80));
      await install();
      assert.equal(await fs.readFile(stamp, 'utf8'), VERSION + '\n');
      assert.equal(get.mock.callCount(), 1);
    });
}

test('Linux restores execute permission and replaces links without writing through them', unix, async t => {
  const {root, binary, stamp, install} = await driverFixture(t, 'linux');
  await install();
  await fs.chmod(binary, 0o644);
  await install();
  assert.equal((await fs.stat(binary)).mode & 0o7777, 0o755);
  const other = path.join(root, 'unrelated');
  await fs.writeFile(other, 'untouched');
  for (const file of [binary, stamp]) {
    await fs.unlink(file);
    await fs.symlink(other, file);
  }
  await install();
  assert.equal(await fs.readFile(other, 'utf8'), 'untouched');
  assert.ok((await fs.lstat(binary)).isFile());
  assert.ok((await fs.lstat(stamp)).isFile());
});

test('a stale cache can be replaced offline using the pinned release file', async t => {
  const {root, directory, binary, install, asset, get} = await driverFixture(t, 'win32');
  await install();
  const cache = path.join(root, 'bin', '.cua-driver-win32-x64.archive');
  await fs.copyFile(cache, path.join(directory, asset.name));
  await fs.writeFile(cache, 'bad cache');
  await fs.unlink(binary);
  await install();
  assert.equal(get.mock.callCount(), 1);
  assert.equal(createHash('sha256').update(await fs.readFile(cache)).digest('hex'), asset.sha256);
  assert.equal(await fs.readFile(binary, 'utf8'), 'pinned bytes');
});

test('a pin change and wrong download never replace the installed executable or stamp', async t => {
  const {binary, stamp, install, asset, get} = await driverFixture(t, 'win32');
  await install();
  await fs.writeFile(stamp, 'older\n');
  asset.sha256 = '0'.repeat(64);
  await assert.rejects(install(), /checksum mismatch/);
  assert.equal(get.mock.callCount(), 2);
  assert.equal(await fs.readFile(binary, 'utf8'), 'pinned bytes');
  assert.equal(await fs.readFile(stamp, 'utf8'), 'older\n');
});

test('a failed executable rename preserves the prior file, and a missed stamp can be repaired', async t => {
  const {binary, stamp, install, get} = await driverFixture(t, 'win32');
  await install();
  await fs.writeFile(binary, 'old bytes');
  await fs.writeFile(stamp, 'older\n');
  const rename = sync.renameSync;
  let fail = binary;
  t.mock.method(sync, 'renameSync', (from, to) => {
    if (to === fail) throw new Error('interrupted');
    rename(from, to);
  });
  await assert.rejects(install(), /interrupted/);
  assert.equal(await fs.readFile(binary, 'utf8'), 'old bytes');
  assert.equal(await fs.readFile(stamp, 'utf8'), 'older\n');
  fail = stamp;
  await assert.rejects(install(), /interrupted/);
  assert.equal(await fs.readFile(binary, 'utf8'), 'pinned bytes');
  assert.equal(await fs.readFile(stamp, 'utf8'), 'older\n');
  fail = null;
  await install();
  assert.equal(await fs.readFile(stamp, 'utf8'), VERSION + '\n');
  assert.equal(get.mock.callCount(), 1);
});

function fakeCodesign(t) {
  const exec = child.execFileSync;
  const checks = [];
  t.mock.method(child, 'execFileSync', (command, args, options) => {
    if (command !== '/usr/bin/codesign') return exec(command, args, options);
    assert.deepEqual(args.slice(0, -1), ['--verify', '--deep', '--strict']);
    checks.push(args.at(-1));
  });
  const show = t.mock.method(child, 'spawnSync', () => ({
    status: 0, stderr: 'Identifier=com.trycua.driver\nTeamIdentifier=YCK386LBJ7\n',
  }));
  return {checks, show};
}

test('macOS verifies both signatures on reuse, checks resources and rejects a wrong team', unix, async t => {
  const {binary, directory, install, stamp} = await driverFixture(t, 'darwin');
  const {checks, show} = fakeCodesign(t);
  const app = path.join(directory, 'CuaDriver.app');
  await install();
  checks.length = 0;
  await install();
  assert.equal(checks.length, 2);
  assert.equal(checks[1], app);
  const extra = path.join(app, 'Contents', 'unexpected');
  await fs.writeFile(extra, 'extra');
  await install();
  assert.ok(!sync.existsSync(extra));
  show.mock.mockImplementation(() => ({status: 0, stderr: 'Identifier=com.trycua.driver\nTeamIdentifier=WRONG'}));
  await fs.writeFile(stamp, 'older\n');
  await assert.rejects(install(), /not signed by trycua/);
  assert.equal(await fs.readFile(binary, 'utf8'), 'pinned bytes');
  assert.equal(await fs.readFile(stamp, 'utf8'), 'older\n');
});

test('macOS restores the previous app on failure between moves or before the stamp', unix, async t => {
  const {binary, directory, stamp, install, get} = await driverFixture(t, 'darwin');
  fakeCodesign(t);
  await install();
  await fs.writeFile(binary, 'older app');
  await fs.writeFile(stamp, 'older\n');
  const rename = sync.renameSync;
  const app = path.join(directory, 'CuaDriver.app');
  let fail;
  t.mock.method(sync, 'renameSync', (from, to) => {
    if (to === fail) {
      fail = null;
      throw new Error('interrupted');
    }
    rename(from, to);
  });
  for (const target of [app, stamp]) {
    fail = target;
    await assert.rejects(install(), /interrupted/);
    assert.equal(await fs.readFile(binary, 'utf8'), 'older app');
    assert.equal(await fs.readFile(stamp, 'utf8'), 'older\n');
  }
  await install();
  assert.equal(await fs.readFile(binary, 'utf8'), 'pinned bytes');
  assert.equal(await fs.readFile(stamp, 'utf8'), VERSION + '\n');
  assert.equal(get.mock.callCount(), 1);
});

test('macOS retains a failed rollback and can complete the next install offline', unix, async t => {
  const {binary, directory, install, get} = await driverFixture(t, 'darwin');
  fakeCodesign(t);
  await install();
  await fs.writeFile(binary, 'old bytes');
  const rename = sync.renameSync;
  let previous;
  const fault = t.mock.method(sync, 'renameSync', (from, to) => {
    if (from === path.join(directory, 'CuaDriver.app')) previous = to;
    if (to === path.join(directory, 'CuaDriver.app')) throw new Error('move failed');
    rename(from, to);
  });
  await assert.rejects(install(), /move failed/);
  assert.ok(!sync.existsSync(binary));
  assert.equal(await fs.readFile(path.join(previous, 'Contents/MacOS/cua-driver'), 'utf8'), 'old bytes');
  fault.mock.restore();
  await install();
  assert.equal(await fs.readFile(binary, 'utf8'), 'pinned bytes');
  assert.equal(get.mock.callCount(), 1);
});

function published(version) {
  const names = new Set(assetNames(version).map(([, name]) => name));
  return {
    tag_name: 'cua-driver-rs-v' + version, draft: false, prerelease: true,
    assets: [...names].map(name => ({name, state: 'uploaded', digest: 'sha256:' + 'a'.repeat(64)})),
  };
}

test('the updater selects numeric driver releases across pages, including published prereleases', () => {
  const rows = [
    {tag_name: 'cua-driver-rs-v0.9.8'},
    {tag_name: 'cua-driver-rs-v0.99.0', draft: true},
    {tag_name: 'cua-driver-rs-v0.11.0-rc.1'},
    {tag_name: 'cua-v5.0.0'},
  ];
  let page = 0;
  const latest = newestVersion(([endpoint]) => {
    assert.ok(endpoint.endsWith('page=' + ++page));
    return page === 1 ? rows.concat(Array(96).fill(rows[3])) : [published('0.10.2')];
  });
  assert.equal(latest, '0.10.2');
  assert.throws(() => newestVersion(() => rows.slice(1)), /no cua-driver-rs release/);
});

test('incomplete, ambiguous or unpublished assets cannot replace known pins', () => {
  for (const corrupt of [
    r => { r.draft = true; },
    r => { r.tag_name = 'cua-driver-rs-v0.0.1'; },
    r => r.assets.pop(),
    r => r.assets.push(r.assets[0]),
    r => { r.assets[2].state = 'starter'; },
    r => { r.assets[0].digest = 'sha256:123'; },
  ]) {
    const release = published('9.9.9');
    corrupt(release);
    assert.throws(() => pinsFor('9.9.9', release), /expected/);
  }
});

test('a bump writes a matching version and five archive digests once and never downgrades by schedule', async t => {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'variant1-pin-'));
  t.after(() => fs.rm(dir, {recursive: true, force: true}));
  await fs.writeFile(path.join(dir, 'cua-driver.version'), '0.9.1\r\n');
  const target = path.join(dir, 'cua-driver-sha256.json');
  await fs.writeFile(target, '{}\n');
  const api = ([endpoint]) => endpoint.includes('/tags/') ? published('0.10.0') : [published('0.10.0')];
  assert.throws(() => update(dir, '0.11.0', api), /expected/);
  assert.throws(() => update(dir, '0.10.0-beta', api), /not a release/);
  assert.equal(versionAt(dir), '0.9.1');
  assert.equal(await fs.readFile(target, 'utf8'), '{}\n');
  assert.deepEqual(update(dir, '', api), {changed: true, version: '0.10.0'});
  const pins = JSON.parse(await fs.readFile(target, 'utf8'));
  assert.equal(Object.keys(pins).length, 5);
  assert.equal(versionAt(dir), '0.10.0');
  assert.deepEqual(Object.keys(assetsFor(versionAt(dir), pins)), Object.keys(ASSETS));
  assert.throws(() => assetsFor('0.9.1', pins), /missing or invalid pin/);
  for (const v of ['0.9.1', '0.10.0']) {
    assert.deepEqual(update(dir, '', () => [published(v)]), {changed: false, version: '0.10.0'});
  }
  assert.deepEqual(update(dir, '0.9.1', () => published('0.9.1')), {changed: true, version: '0.9.1'});
  assert.equal(versionAt(dir), '0.9.1');
});

test('a transfer making progress can outlast the idle limit', async t => {
  const f = await fixture(t, (_req, res) => {
    const timer = setInterval(() => res.write('data'), 30);
    res.on('close', () => clearInterval(timer));
    setTimeout(() => res.end('end'), 400);
  });
  await downloadPinnedAsset(f.url, f.destination, {
    ...f.options, idleTimeoutMs: 250, attempts: 1,
  });
  assert.match(await fs.readFile(f.destination, 'utf8'), /^(data)+end$/);
});

test('an idle transfer drops its partial bytes before the overall deadline', async t => {
  const f = await fixture(t, (_req, res) => res.write('partial'));
  await assert.rejects(downloadPinnedAsset(f.url, f.destination, {
    ...f.options, idleTimeoutMs: 100, attempts: 1,
  }), /stalled/);
  assert.deepEqual(await fs.readdir(f.directory), []);
});

test('a timed-out partial download retries without publishing its bytes', async t => {
  let calls = 0;
  const f = await fixture(t, (_req, res) => {
    if (++calls === 1) { res.writeHead(200); res.write('partial'); return; }
    res.end('complete pinned archive');
  });
  await fs.writeFile(f.destination, 'old archive');
  const retries = [];
  await downloadPinnedAsset(f.url, f.destination, {
    ...f.options, timeoutMs: 75, onRetry: info => retries.push(info.error.code),
  });
  assert.equal(calls, 2);
  assert.deepEqual(retries, ['ETIMEDOUT']);
  assert.equal(await fs.readFile(f.destination, 'utf8'), 'complete pinned archive');
  assert.deepEqual(await fs.readdir(f.directory), ['asset.zip']);
});

test('relative redirects work and transient HTTP failure is bounded', async t => {
  let assetCalls = 0;
  const f = await fixture(t, (req, res) => {
    if (req.url === '/') { res.writeHead(302, {Location: '/asset'}); res.end(); return; }
    if (++assetCalls === 1) { res.writeHead(503, {'Retry-After': '0'}); res.end(); return; }
    res.end('verified bytes');
  });
  await downloadPinnedAsset(f.url, f.destination, f.options);
  assert.equal(assetCalls, 2);
  assert.equal(await fs.readFile(f.destination, 'utf8'), 'verified bytes');
});

test('permanent HTTP failure is not retried and leaves no partial file', async t => {
  let calls = 0;
  const f = await fixture(t, (_req, res) => { calls++; res.writeHead(404); res.end(); });
  await assert.rejects(downloadPinnedAsset(f.url, f.destination, f.options), /HTTP 404/);
  assert.equal(calls, 1);
  assert.deepEqual(await fs.readdir(f.directory), []);
});

test('redirect loops and excessive server waits fail instead of hanging setup', async t => {
  const loop = await fixture(t, (_req, res) => { res.writeHead(302, {Location: '/'}); res.end(); });
  await assert.rejects(downloadPinnedAsset(loop.url, loop.destination, {...loop.options, maxRedirects: 2}), /redirect limit/);
  const wait = await fixture(t, (_req, res) => { res.writeHead(429, {'Retry-After': '3600'}); res.end(); });
  await assert.rejects(downloadPinnedAsset(wait.url, wait.destination, wait.options), /HTTP 429/);
});

test('truncated responses exhaust a fixed attempt budget and clean staging', async t => {
  let calls = 0;
  const f = await fixture(t, (_req, res) => {
    calls++; res.writeHead(200, {'Content-Length': 100}); res.write('short');
    setImmediate(() => res.destroy());
  });
  await assert.rejects(downloadPinnedAsset(f.url, f.destination, {...f.options, attempts: 2}));
  assert.equal(calls, 2);
  assert.deepEqual(await fs.readdir(f.directory), []);
});
