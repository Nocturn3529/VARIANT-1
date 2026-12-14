'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {parseArgs} = require('node:util');

const WHEEL = '1.61.0';
const CORE = '1.61.1-beta-1782139630000';
const CHROMIUM = '1228';

function requireEntry(ok, message) {
  if (!ok) throw new Error(message);
}

function directory(file) {
  requireEntry(file && path.isAbsolute(file) && fs.lstatSync(file).isDirectory(),
    'Supply absolute paths to real directories');
  return fs.realpathSync(file);
}

function inside(base, file) {
  const rel = path.relative(base, file);
  return rel !== '..' && !rel.startsWith('..' + path.sep) && !path.isAbsolute(rel);
}

function regular(file, executable = false) {
  const entry = fs.lstatSync(file);
  requireEntry(entry.isFile() && entry.nlink === 1, 'Expected a private regular file');
  if (executable) {
    requireEntry(entry.size > 0, 'Empty executable');
    fs.accessSync(file, fs.constants.X_OK);
  }
  return entry;
}

function contents(file) {
  requireEntry(regular(file).size <= 2 * 1024 * 1024, 'Unexpected package metadata size');
  return fs.readFileSync(file, 'utf8');
}

function checksum(file) {
  const hash = crypto.createHash('sha256');
  const buffer = Buffer.allocUnsafe(256 * 1024);
  const fd = fs.openSync(file, fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW || 0));
  try {
    for (;;) {
      const count = fs.readSync(fd, buffer);
      if (count === 0) return hash.digest('base64url');
      hash.update(buffer.subarray(0, count));
    }
  } finally {
    fs.closeSync(fd);
  }
}

function driverRecord(driver) {
  requireEntry(path.basename(driver) === 'driver' && path.basename(path.dirname(driver)) === 'playwright',
    'Use the driver in the pinned Python Playwright wheel');
  const meta = directory(path.join(path.dirname(path.dirname(driver)), 'playwright-' + WHEEL + '.dist-info'));
  const headers = contents(path.join(meta, 'METADATA')).split(/\r?\n\r?\n/)[0].split(/\r?\n/);
  requireEntry(headers.includes('Name: playwright') && headers.includes('Version: ' + WHEEL),
    'Playwright wheel does not match the pinned version');
  const entries = new Map();
  for (const row of contents(path.join(meta, 'RECORD')).split(/\r?\n/)) {
    if (!row.startsWith('playwright/driver/')) continue;
    const match = /^playwright\/driver\/([^,]+),sha256=([\w-]{43}),(\d+)$/.exec(row);
    requireEntry(match && !entries.has(match[1]), 'Invalid driver RECORD');
    entries.set(match[1], {hash: match[2], size: Number(match[3])});
  }
  return entries;
}

function browserEntries(platform = process.platform, arch = process.arch, release = os.release()) {
  const windows = platform === 'win32';
  const mac = platform === 'darwin';
  const oldMac = mac && release.startsWith('21.');
  requireEntry(['arm64', 'x64'].includes(arch) && ['linux','win32','darwin'].includes(platform),
    'Unsupported Playwright platform');
  let chrome;
  let shell;
  if (mac) {
    chrome = 'chrome-mac-' + arch + '/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing';
    shell = 'chrome-headless-shell-mac-' + arch + '/chrome-headless-shell';
  } else if (windows) {
    chrome = 'chrome-win64/chrome.exe';
    shell = 'chrome-headless-shell-win64/chrome-headless-shell.exe';
  } else if (arch === 'arm64') {
    chrome = 'chrome-linux/chrome';
    shell = 'chrome-linux/headless_shell';
  } else {
    chrome = 'chrome-linux64/chrome';
    shell = 'chrome-headless-shell-linux64/chrome-headless-shell';
  }
  const ffmpeg = oldMac ? 'ffmpeg_mac12' + (arch === 'arm64' ? '_arm64' : '') + '_special-1010' : 'ffmpeg-1011';
  const entries = [
    ['chromium-' + CHROMIUM, chrome],
    ['chromium_headless_shell-' + CHROMIUM, shell],
    [ffmpeg, mac ? 'ffmpeg-mac' : windows ? 'ffmpeg-win64.exe' : 'ffmpeg-linux'],
  ];
  if (windows) entries.push(['winldd-1007', 'PrintDeps.exe']);
  return entries;
}

function validate(driver, browsers) {
  const pkg = path.join(driver, 'package');
  directory(pkg);
  const meta = JSON.parse(contents(path.join(pkg, 'package.json')));
  requireEntry(meta.name === 'playwright-core' && meta.version === CORE, 'Unexpected Playwright driver');
  regular(path.join(driver, process.platform === 'win32' ? 'node.exe' : 'node'), true);
  for (const file of ['cli.js', 'lib/coreBundle.js', 'lib/utilsBundle.js', 'LICENSE', 'NOTICE', 'ThirdPartyNotices.txt']) {
    requireEntry(regular(path.join(pkg, file)).size > 0, 'Missing driver file');
  }
  const records = JSON.parse(contents(path.join(pkg, 'browsers.json'))).browsers;
  for (const [name, revision] of [['chromium', CHROMIUM], ['chromium-headless-shell', CHROMIUM],
    ['ffmpeg', '1011'], ['winldd', '1007']]) {
    const matches = records.filter(row => row.name === name);
    requireEntry(matches.length === 1 && matches[0].revision === revision &&
      (name === 'ffmpeg' || !matches[0].revisionOverrides), 'Browser revisions do not match');
  }
  for (const [folder, name] of browserEntries()) {
    const root = directory(path.join(browsers, folder));
    regular(path.join(root, 'INSTALLATION_COMPLETE'));
    const file = path.join(root, name);
    requireEntry(fs.realpathSync(file) === file, 'Unsafe browser binary path');
    regular(file, true);
  }
}

function copyTree(input, output, record) {
  const links = [];
  function copy(source, target) {
    fs.mkdirSync(target, {mode: 0o700});
    for (const name of fs.readdirSync(source)) {
      const file = path.join(source, name);
      const dest = path.join(target, name);
      const info = fs.lstatSync(file);
      if (info.isDirectory()) {
        copy(file, dest);
      } else if (info.isFile()) {
        const entry = regular(file);
        const rel = path.relative(input, file).split(path.sep).join('/');
        const expected = record && record.get(rel);
        if (record) requireEntry(expected && expected.size === entry.size, 'Driver does not match wheel RECORD');
        fs.copyFileSync(file, dest, fs.constants.COPYFILE_EXCL);
        fs.chmodSync(dest, entry.mode & 0o777);
        requireEntry(checksum(dest) === (expected ? expected.hash : checksum(file)), 'Staged file digest mismatch');
        if (record) record.delete(rel);
      } else if (!record && info.isSymbolicLink()) {
        const link = fs.readlinkSync(file);
        requireEntry(!path.isAbsolute(link) && inside(input, path.resolve(source, link)) &&
          inside(input, fs.realpathSync(file)), 'External browser symlink');
        links.push([link, dest]);
      } else {
        throw new Error('Unexpected Playwright tree entry');
      }
    }
  }
  copy(input, output);
  for (const [link, dest] of links) fs.symlinkSync(link, dest);
  for (const [, dest] of links) requireEntry(inside(output, fs.realpathSync(dest)), 'Staged link escapes its runtime');
  if (record) requireEntry(record.size === 0, 'Missing driver RECORD entries');
}

function stage({appRoot, driver, browsers}) {
  const root = directory(appRoot);
  const bin = directory(path.join(root, 'bin'));
  regular(path.join(bin, process.platform === 'win32' ? 'variant1-host.exe' : 'variant1-host'), true);
  const meta = JSON.parse(contents(path.join(root, 'package.json')));
  requireEntry(Object.keys(meta).length === 1 && typeof meta.version === 'string',
    'Choose the staged native app root');
  const source = directory(driver);
  const cache = directory(browsers);
  requireEntry(![source, cache].some(dir => inside(root, dir) || inside(dir, root)), 'Overlapping payload directories');
  const record = driverRecord(source);
  const parent = path.join(root, 'runtimes');
  if (!fs.existsSync(parent)) fs.mkdirSync(parent, {mode: 0o700});
  directory(parent);
  const destination = path.join(parent, 'playwright');
  requireEntry(!fs.lstatSync(destination, {throwIfNoEntry: false}), 'Playwright already staged');
  const temp = fs.mkdtempSync(path.join(parent, '.playwright-'));
  try {
    const stagedDriver = path.join(temp, 'driver');
    const stagedBrowsers = path.join(temp, 'browsers');
    copyTree(source, stagedDriver, record);
    fs.mkdirSync(stagedBrowsers, {mode: 0o700});
    for (const [folder] of browserEntries()) {
      copyTree(directory(path.join(cache, folder)), path.join(stagedBrowsers, folder));
    }
    validate(stagedDriver, stagedBrowsers);
    requireEntry(!fs.lstatSync(destination, {throwIfNoEntry: false}), 'Playwright already staged');
    fs.renameSync(temp, destination);
  } finally {
    fs.rmSync(temp, {recursive: true, force: true, maxRetries: 3});
  }
  return {directory: destination, driver: CORE, chromium: CHROMIUM, platform: process.platform, arch: process.arch};
}

if (require.main === module) {
  const {values} = parseArgs({options: {
    'app-root': {type: 'string'}, driver: {type: 'string'}, browsers: {type: 'string'},
  }});
  console.log(JSON.stringify(stage({appRoot: values['app-root'], driver: values.driver, browsers: values.browsers})));
}

module.exports = {stage, browserEntries};
